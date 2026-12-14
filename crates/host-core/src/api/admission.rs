//! The admission policy behind `POST /api/pair` (issue #99): one call decides a
//! Pairing, and the network handler only reads the wire and maps the typed
//! outcome onto the contract's responses.
//!
//! [`admit`] carries every branch today's handler took — the §2 protocol gate
//! (issue #91), the password or the Pairing Token with its failed-credential
//! rate limit (issue #57), holding the request for Approval (issue #78), the
//! Companion App's store identity (issue #92) and the Device Token minted
//! exactly once for a new Companion App Device (issue #92) — and answers a
//! typed [`Admission`] instead of a state a caller must interpret. Nothing a
//! Device observes changes: the same responses, the same cookie, the same
//! single-use Pairing Token, the same refusal when the store cannot be written
//! (issue #92's persist-first rule).
//!
//! The module owns no state of its own: it locks the [`SharedRegistry`] the
//! caller holds and the [`SharedCompanionDevices`] the caller passes, so the
//! caller keeps control of lock scope — in particular [`poll_pair`], which must
//! hold its registry guard across mint, persist and mark (issue #98).

use super::mint_id;
use super::registry::{self, ClientKind, Device};
use super::SharedCompanionDevices;
use crate::companion_devices::{self, CompanionDeviceStore};
use crate::PROTOCOL_VERSION;

/// The registry shared by the network and control faces under a lock (the
/// type alias `super::SharedRegistry`, named here for the parameter type).
type SharedRegistry = super::SharedRegistry;

/// Everything the one admission call needs from the wire: the facts the
/// handler read and derived. One `now_ms` reading drives the rate-limit check,
/// the record and the Pairing Token spend, so they cannot disagree.
pub(crate) struct AdmissionRequest {
    pub(crate) kind: ClientKind,
    pub(crate) protocol_version: Option<u32>,
    pub(crate) password: Option<String>,
    pub(crate) pair_token: Option<String>,
    pub(crate) device_name: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) user_agent: String,
    pub(crate) remote_addr: String,
    pub(crate) remote_ip: String,
    pub(crate) source_addr: String,
    pub(crate) now_ms: u64,
}

/// The typed outcome of an admission: every refusal is a variant, so the
/// handler maps codes but never carries policy.
pub(crate) enum Admission {
    /// Admitted at once. `device_token` is `Some` only for a new Companion App
    /// Device under Approval-off (issue #92); `None` for a Web Client and for
    /// every password or Pairing Token admission.
    Admitted {
        device: Device,
        session_token: String,
        device_token: Option<String>,
    },
    /// Held for Approval (issue #78); the id is the poll secret.
    Held { pairing_request_id: String },
    /// Blocked by the failed-credential rate limit (issue #57).
    RateLimited { retry_after_seconds: u64 },
    /// A wrong or missing password (issue #56).
    InvalidCredential,
    /// A used, expired, regenerated or unknown Pairing Token (issue #58).
    InvalidPairToken,
    /// A Companion App request without its `protocol_version` (issue #91).
    MissingProtocolVersion,
    /// A Companion App request carrying a version other than the Host's
    /// (issue #91, docs/host-api.md §2).
    IncompatibleProtocol { sent: u32 },
    /// A Companion Device store write failed (issue #92): nothing was admitted.
    StoreError,
}

/// Decides a Pairing (issue #99): the §2 protocol gate, the password or the
/// Pairing Token with the shared failed-credential bucket, the hold for
/// Approval, the Companion App store identity and the one-time Device Token.
///
/// The §2 gate runs before any credential check or Pairing state, so a wrong
/// version never counts as a failed credential (issue #91, docs/host-api.md
/// §2, §3).
///
/// The lock discipline mirrors the handler this moved out of: the registry
/// guard is dropped before the memory-hard password verify runs off the async
/// worker, and no guard is held across an `.await`. Store writes stay
/// registry-before-store and out of any `.await` (issue #92's persist-first
/// rule), so a failed write leaves the registry untouched and admits nothing.
pub(crate) async fn admit(
    registry: &SharedRegistry,
    companion_devices: &SharedCompanionDevices,
    mut request: AdmissionRequest,
) -> Admission {
    let now_ms = request.now_ms;

    // The §2 protocol-version gate for a `companion` request (issue #91):
    // `protocol_version` is required and must match `PROTOCOL_VERSION` exactly
    // (the rule for v1 is an exact match; v1 fails closed). The Web Client
    // sends no version and is never gated.
    if request.kind == ClientKind::Companion {
        match request.protocol_version {
            None => return Admission::MissingProtocolVersion,
            Some(version) if version == PROTOCOL_VERSION => {}
            Some(sent) => return Admission::IncompatibleProtocol { sent },
        }
    }

    // The password gate: while a password is set it decides admission, with no
    // Approval step. The hash is copied out and the lock released before the
    // memory-hard check runs off the async worker, so a slow hash never stalls
    // the runtime.
    let stored_hash = registry::lock(registry).password_hash();
    if let Some(hash) = stored_hash {
        // The rate limit is checked *before* any credential is verified, so a
        // blocked Device learns nothing about whether its guess was right
        // (issue #57, docs/host-api.md §3). A Pairing Token counts in the same
        // bucket as a password (issue #58).
        let blocked = {
            let registry = registry::lock(registry);
            registry.check_rate_limited(&request.source_addr, now_ms)
        };
        if let Some(retry_after_seconds) = blocked {
            return Admission::RateLimited {
                retry_after_seconds,
            };
        }

        // A `pair_token` is the alternative to the password (issue #58). An
        // empty value is treated as absent, so a client may send `null` or "".
        let presented_token = request.pair_token.as_deref().map(str::trim);
        if let Some(pair_token) = presented_token.filter(|token| !token.is_empty()) {
            // Spend the token: only the current, unexpired value admits, and it
            // is removed here so it admits exactly once.
            let spent = {
                let mut registry = registry::lock(registry);
                registry.spend_pairing_token(pair_token, now_ms)
            };
            if !spent {
                // A used, expired, regenerated or unknown token counts as a
                // failed credential (issue #58, in #57's bucket).
                registry::lock(registry).record_failed_credential(&request.source_addr, now_ms);
                return Admission::InvalidPairToken;
            }
            // A success resets the counter (issue #57).
            registry::lock(registry).reset_rate_limit(&request.source_addr);

            return admit_or_repair(registry, &request);
        }

        if !verify_off_worker(hash, request.password.take()).await {
            registry::lock(registry).record_failed_credential(&request.source_addr, now_ms);
            return Admission::InvalidCredential;
        }
        // A success resets the counter (issue #57).
        registry::lock(registry).reset_rate_limit(&request.source_addr);

        return admit_or_repair(registry, &request);
    }

    // No password: the Approval path involves no credential check, so a
    // pending/approved/denied/expired Pairing request never counts against the
    // rate limit (issue #57).
    let mut registry = registry::lock(registry);
    if registry.approval_required() {
        // The request is now stored and pollable (issue #78); no Device or
        // Session exists until the Host user approves.
        let pairing_request_id = registry.hold_pairing_request(
            super::pairing::NewRequest {
                browser: user_agent_browser_family(&request).to_string(),
                remote_addr: request.remote_addr.clone(),
                remote_ip: request.remote_ip.clone(),
                display_name: derive_display_name(request.kind, &request),
                kind: request.kind,
                // The identity the request will admit (issue #93): a Companion
                // App request carries its reported identity so the approval
                // reuses a known Device's record as §4.2 does; a Web Client
                // request needs none.
                identity: if request.kind == ClientKind::Companion {
                    companion_identity(&request)
                } else {
                    String::new()
                },
            },
            now_ms,
        );
        return Admission::Held { pairing_request_id };
    }

    // A Companion App under Approval-off is admitted at once and, on first
    // Pairing, minted a Device Token (issue #92, docs/host-api.md §4.2): the
    // token is returned exactly once, only its hash is stored, and the store
    // save must succeed BEFORE the token leaves the Host — a failed write
    // answers the typed [`Admission::StoreError`] and admits nothing.
    if request.kind == ClientKind::Companion {
        let identity = companion_identity(&request);
        let known = companion_devices::lock(companion_devices).find(&identity);
        return match known {
            // Known Device: re-pairing. Same `device_id`, no token (§4.2); the
            // Host user's rename, if any, is kept.
            Some(record) => {
                let display_name = kept_display_name(&registry, &record);
                let (device, _session, session_token) = registry.admit_companion(
                    &record.device_id,
                    display_name,
                    user_agent_browser_family(&request).to_string(),
                    request.remote_ip.clone(),
                );
                Admission::Admitted {
                    device,
                    session_token,
                    device_token: None,
                }
            }
            None => {
                // Mint the Device id here, then the shared mint-and-persist:
                // the store write lands before anything is admitted or handed
                // out, so a failed write leaves no Device behind (issue #92).
                let device_id = mint_id("dev_", 6);
                let display_name = derive_display_name(request.kind, &request);
                let device_token = match mint_and_persist(
                    &mut companion_devices::lock(companion_devices),
                    &device_id,
                    &identity,
                    &display_name,
                ) {
                    Ok(device_token) => device_token,
                    Err(_error) => {
                        return Admission::StoreError;
                    }
                };
                let (device, _session, session_token) = registry.admit_companion(
                    &device_id,
                    display_name,
                    user_agent_browser_family(&request).to_string(),
                    request.remote_ip.clone(),
                );
                Admission::Admitted {
                    device,
                    session_token,
                    device_token: Some(device_token),
                }
            }
        };
    }

    let (device, _session, session_token) = registry.admit_or_repair(
        user_agent_browser_family(&request).to_string(),
        request.remote_ip.clone(),
        derive_display_name(request.kind, &request),
        request.kind,
    );
    Admission::Admitted {
        device,
        session_token,
        device_token: None,
    }
}

/// Admits through the password or Pairing Token branch: every admission there
/// goes through `admit_or_repair`, which mints no Device Token (issue #92) —
/// a Companion App pairing with a password keeps that shape.
fn admit_or_repair(registry: &SharedRegistry, request: &AdmissionRequest) -> Admission {
    let browser = user_agent_browser_family(request).to_string();
    let mut registry = registry::lock(registry);
    let (device, _session, session_token) = registry.admit_or_repair(
        browser,
        request.remote_ip.clone(),
        derive_display_name(request.kind, request),
        request.kind,
    );
    Admission::Admitted {
        device,
        session_token,
        device_token: None,
    }
}

/// Mints a Device Token and persists its record BEFORE the token can leave the
/// Host (issue #92): builds the `CompanionDeviceRecord` with the token's hash,
/// admits it into the store — the atomic save must succeed before anything is
/// handed out — and returns the plaintext token, which exists only in the one
/// response. A failed write returns the error and leaves the store and the
/// registry untouched.
///
/// A pure function over the store it is handed: the caller holds the locks and
/// decides the lock order — on the approved poll that is the registry guard
/// held from [`super::poll_pair`]'s outcome read through the persist and the
/// delivered mark (issue #98), with the Device store locked inside it,
/// registry-before-store.
pub(crate) fn mint_and_persist(
    store: &mut CompanionDeviceStore,
    device_id: &str,
    identity: &str,
    display_name: &str,
) -> std::io::Result<String> {
    let device_token = mint_id("dt_", 32);
    let record = companion_devices::CompanionDeviceRecord {
        device_id: device_id.to_string(),
        identity: identity.to_string(),
        display_name: display_name.to_string(),
        token_hash: companion_devices::token_hash(&device_token),
    };
    store.admit(record)?;
    Ok(device_token)
}

/// The display name for the Device-to-be: the Companion App's reported name,
/// or the browser family and remote address for a Web Client
/// (docs/host-api.md §3, "Pairing"). Lives in `super` next to the rest of the
/// display-name helpers and is called from here.
fn derive_display_name(kind: ClientKind, request: &AdmissionRequest) -> String {
    super::derive_display_name_parts(
        kind,
        request.device_name.as_deref(),
        request.model.as_deref(),
        &request.user_agent,
        &request.remote_ip,
    )
}

/// A Companion App's reported identity (issue #92): `device_name`, else
/// `model`, trimmed. Re-pairing matches on this, so a later rename of the
/// mutable `display_name` never stops the Host recognising the Device.
fn companion_identity(request: &AdmissionRequest) -> String {
    super::companion_identity_parts(
        request.device_name.as_deref(),
        request.model.as_deref(),
        &request.user_agent,
        &request.remote_ip,
    )
}

/// The display name a known Companion Device keeps on re-pairing (issue #92):
/// the Host user's rename wins, and only a Device never renamed falls back to
/// its original display name. Read through the registry guard the caller
/// already holds.
fn kept_display_name(
    registry: &registry::Registry,
    record: &companion_devices::CompanionDeviceRecord,
) -> String {
    registry
        .device(&record.device_id)
        .map(|device| device.display_name.clone())
        .unwrap_or_else(|| record.display_name.clone())
}

/// The browser family behind the request's User-Agent, for the Device name.
fn user_agent_browser_family(request: &AdmissionRequest) -> &'static str {
    super::user_agent::browser_family(&request.user_agent)
}

/// Whether `presented` matches the stored argon2id `hash` (issue #56).
///
/// The memory-hard check runs on the blocking pool (`spawn_blocking`), off the
/// async worker, so a slow hash never stalls the runtime. A missing password
/// fails without hashing; a panicking or cancelled worker fails closed.
async fn verify_off_worker(hash: String, presented: Option<String>) -> bool {
    let Some(presented) = presented else {
        return false;
    };
    tokio::task::spawn_blocking(move || crate::password::verify(&hash, &presented))
        .await
        .unwrap_or(false)
}
