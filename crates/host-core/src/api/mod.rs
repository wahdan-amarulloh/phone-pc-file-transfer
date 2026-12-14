//! The Host's network face: the JSON API routes of `docs/host-api.md` §1–§4
//! and the JSON error envelope of §1.
//!
//! The router is stateless per request; everything mutable lives in the shared
//! registry ([`SharedRegistry`]) the control face also holds, so the network
//! face and the window agree on the Approval toggle, the Devices, the Sessions
//! and the held Pairing requests.

pub(crate) mod registry;

mod cookies;
mod user_agent;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{OriginalUri, Path, RawQuery, State};
use axum::http::header;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use futures_core::Stream;
use serde::Deserialize;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncSeekExt};

use crate::companion_devices;
use crate::path_safety::{self, PathError};
use crate::{
    machine_name, ConnectedDevice, DeviceActionError, HttpRouter, PairingActionError,
    PeerAddressSource, PendingPairingRequest, TransferRecord, PROTOCOL_VERSION,
};
use registry::ClientKind;

/// The registry shared by the network and control faces under a lock.
pub(crate) type SharedRegistry = Arc<Mutex<registry::Registry>>;

/// The persisted Companion Device store shared by the network and control
/// faces under a lock (issue #92).
pub(crate) type SharedCompanionDevices = companion_devices::SharedCompanionDevices;

/// The network face's per-request state: the shared registry, the persisted
/// Companion Device store, and the peer-address source that keys the
/// failed-credential rate limiter (issue #57). All are cheap `Arc` clones, so
/// axum can clone the state per request.
#[derive(Clone)]
pub(crate) struct NetworkState {
    registry: SharedRegistry,
    companion_devices: SharedCompanionDevices,
    peer_address: Arc<dyn PeerAddressSource + Send + Sync>,
}

/// Creates the empty registry a Host holds from construction to drop.
pub(crate) fn new_registry() -> SharedRegistry {
    Arc::new(Mutex::new(registry::Registry::new()))
}

/// Whether a new Device needs Approval when no password is set (issue #77).
pub(crate) fn approval_required(state: &SharedRegistry) -> bool {
    registry::lock(state).approval_required()
}

/// Sets the Approval toggle on the shared registry. In-memory only.
pub(crate) fn set_approval_required(state: &SharedRegistry, required: bool) {
    registry::lock(state).set_approval_required(required);
}

/// Sets the Host's password hash on the shared registry (issue #56): the
/// control face persists it and then points the network face at it, so a
/// running Host gates new joins immediately. `None` clears it.
pub(crate) fn set_password_hash(state: &SharedRegistry, hash: Option<String>) {
    registry::lock(state).set_password_hash(hash);
}

/// Whether a password is currently set (issue #56).
pub(crate) fn password_set(state: &SharedRegistry) -> bool {
    registry::lock(state).password_hash().is_some()
}

/// Sets the Pairing Token validity in milliseconds (issue #58). The default is
/// 2 minutes (docs/host-api.md §3); a seam-1 test shortens it to observe
/// `invalid_pair_token` without waiting out the real 2 minutes.
pub(crate) fn set_pairing_token_expiry_ms(state: &SharedRegistry, ms: u64) {
    registry::lock(state).set_pairing_token_expiry_ms(ms);
}

/// Mints a fresh Pairing Token (issue #58), replacing the current one, and
/// returns its value and expiry.
pub(crate) fn mint_pairing_token(state: &SharedRegistry) -> (String, u64) {
    registry::lock(state).mint_pairing_token(now_ms())
}

/// The live Pairing Token (issue #58), if any: value and expiry for the QR.
pub(crate) fn pairing_token(state: &SharedRegistry) -> Option<(String, u64)> {
    registry::lock(state).pairing_token(now_ms())
}

/// Discards the Pairing Token (issue #58): on `clear_password` and on Stop.
pub(crate) fn clear_pairing_token(state: &SharedRegistry) {
    registry::lock(state).clear_pairing_token();
}

/// Sets the pending-Pairing expiry in milliseconds (issue #78). The default is
/// 5 minutes; a seam-1 test shortens it to observe `expired`.
pub(crate) fn set_pairing_expiry_ms(state: &SharedRegistry, ms: u64) {
    registry::lock(state).set_pairing_expiry_ms(ms);
}

/// Sets the failed-credential rate limit (issue #57): `max_failures` within
/// `window_ms` trigger a `block_ms` block. Defaults from docs/host-api.md §3;
/// the control face shortens them so a seam-1 test observes the block quickly.
pub(crate) fn set_rate_limit(
    state: &SharedRegistry,
    max_failures: u32,
    window_ms: u64,
    block_ms: u64,
) {
    registry::lock(state).set_rate_limit(max_failures, window_ms, block_ms);
}

/// The pending Pairing requests in arrival order (issue #78), excluding any
/// whose expiry has passed.
pub(crate) fn pending_pairing_requests(state: &SharedRegistry) -> Vec<PendingPairingRequest> {
    registry::lock(state).pending_pairing_requests(now_ms())
}

/// Approves a pending Pairing request (issue #78): creates the Device and its
/// Session, so the next poll sets the cookie — and mints that Device Token
/// (issue #93). A Companion App request is admitted through the Companion
/// Device store, reusing a known Device's record by its reported identity
/// (issue #93, §4.2). No token is minted here; the approved poll mints it.
///
/// Lock order: the Run State lock is always taken before the Companion App
/// Device store, never the reverse. Three sites nest them — `pair`,
/// `poll_pair` and this Approval path — and all obey that order.
/// `Host::assemble` and `Host::start` obey it too by copying the store
/// records out and releasing that guard before taking the Run State.
pub(crate) fn approve_pairing_request(
    state: &SharedRegistry,
    companion_devices: &SharedCompanionDevices,
    pairing_request_id: &str,
) -> Result<(), PairingActionError> {
    registry::lock(state).approve_pairing_request(
        &mut companion_devices::lock(companion_devices),
        pairing_request_id,
        now_ms(),
    )
}

/// Denies a pending Pairing request (issue #78): the client's poll returns
/// denied and no cookie is ever set.
pub(crate) fn deny_pairing_request(
    state: &SharedRegistry,
    pairing_request_id: &str,
) -> Result<(), PairingActionError> {
    registry::lock(state).deny_pairing_request(pairing_request_id, now_ms())
}

/// Ends every Session and drops every Device record (issue #77's Stop rule).
pub(crate) fn clear_run(state: &SharedRegistry) {
    registry::lock(state).clear_run();
}

/// Replaces the live Shared Folder list the network face reads (issue #89).
/// The control face calls this after a successful settings save, so the
/// network face and the settings store never drift.
pub(crate) fn set_shared_folders(state: &SharedRegistry, folders: Vec<PathBuf>) {
    registry::lock(state).set_shared_folders(folders);
}

/// The connected Devices (issue #79): those with a live Session, in a stable
/// order, each with its display name, kind and remote address.
pub(crate) fn connected_devices(state: &SharedRegistry) -> Vec<ConnectedDevice> {
    registry::lock(state).connected_devices()
}

/// The current Transfer rows (issue #88), in creation order: one
/// `host_to_device` row per `GET` download, for the control face to observe.
pub(crate) fn transfers(state: &SharedRegistry) -> Vec<TransferRecord> {
    registry::lock(state).transfer_records()
}

/// Renames a Device by id (issue #79): an unknown or revoked id is an error.
/// A Companion Device's persisted store record is renamed with it (issue #95,
/// §4.2's rename rule), keeping the reported `identity` and `token_hash`
/// untouched; a save failure is `DeviceActionError::StoreSave`.
///
/// Disk-first, mirroring the Pairing path: the store is persisted BEFORE the
/// registry is mutated, so a failed save leaves both the registry and the
/// store file exactly as they were — the Device and its name unchanged, and
/// the token still admitting. Nothing is half-applied.
pub(crate) fn rename_device(
    state: &SharedRegistry,
    companion_devices: &SharedCompanionDevices,
    device_id: &str,
    display_name: &str,
) -> Result<(), DeviceActionError> {
    // Read-only existence check: `NotFound` for an unknown or already-revoked
    // id, exactly as #79 pinned it — no registry mutation yet.
    if registry::lock(state).device(device_id).is_none() {
        return Err(DeviceActionError::NotFound);
    }
    // Persist first (the store is the rename's durable half, issue #95): the
    // registry holds only the run's records. A Companion Device record is
    // renamed on disk too; a Web Client Device has no store record (the spec
    // persists known Companion App Devices only), so no record renamed is the
    // normal path. A failed save leaves the store file untouched and the
    // registry un-mutated below.
    companion_devices::lock(companion_devices)
        .rename(device_id, display_name)
        .map_err(|error| {
            eprintln!("saving the Companion Device store failed: {error}");
            DeviceActionError::StoreSave
        })?;
    // The save succeeded: only now does the registry change.
    registry::lock(state).rename_device(device_id, display_name)
}

/// Revokes a Device by id (issue #79): ends its Session and drops the record.
/// A Companion Device's persisted store entry — the record carrying its token
/// hash — is deleted and the store saved atomically (issue #95, docs/host-api.md
/// §3 "Revocation"), so the Device Token stops admitting on the next Start as
/// well; a save failure is `DeviceActionError::StoreSave`.
///
/// Disk-first, mirroring the Pairing path: the store is persisted BEFORE the
/// registry is mutated, so a failed save leaves the registry and the store
/// exactly as they were — the Device stays, the Session lives on, and the
/// token still admits. Re-seeding on Start can never resurrect a "revoked"
/// Device because a revoke is only reported after its deletion was saved.
pub(crate) fn revoke_device(
    state: &SharedRegistry,
    companion_devices: &SharedCompanionDevices,
    device_id: &str,
) -> Result<(), DeviceActionError> {
    // Read-only existence check: `NotFound` for an unknown or already-revoked
    // id, exactly as #79 pinned it — no registry mutation yet.
    if registry::lock(state).device(device_id).is_none() {
        return Err(DeviceActionError::NotFound);
    }
    // Persist first (issue #94: only deleting the persisted record kills the
    // token for good). `false` here is a Web Client Device or a Companion
    // Device never persisted — nothing to delete, which is success. A genuine
    // save failure answers `StoreSave` with the registry un-mutated below.
    companion_devices::lock(companion_devices)
        .remove(device_id)
        .map_err(|error| {
            eprintln!("saving the Companion Device store failed: {error}");
            DeviceActionError::StoreSave
        })?;
    // The save succeeded (or there was nothing to delete): only now does the
    // registry change — the Session ends and the Device record drops.
    registry::lock(state).revoke_device(device_id)
}

/// The Web Client page served at `GET /` (issue #47).
///
/// It is one self-contained `web-client/index.html` — plain HTML and a little
/// JavaScript, inline CSS, no build step and no external assets (ADR 0004) —
/// embedded in the binary so the Host never reads its own page from disk.
const WEB_CLIENT_PAGE: &str = include_str!("../../../../web-client/index.html");

/// Builds the network face's router over `state`, the Companion Device store,
/// and the peer-address source that keys the rate limiter (issue #57).
pub(crate) fn router(
    registry: SharedRegistry,
    companion_devices: SharedCompanionDevices,
    peer_address: Arc<dyn PeerAddressSource + Send + Sync>,
) -> HttpRouter {
    let state = NetworkState {
        registry,
        companion_devices,
        peer_address,
    };
    axum::Router::<NetworkState>::new()
        .route("/", get(web_client_page))
        .route("/api/host", get(host_info))
        .route("/api/pair", post(pair))
        .route("/api/pair/{pairing_request_id}", get(poll_pair))
        .route(
            "/api/session",
            get(session).post(post_session).delete(delete_session),
        )
        .route("/api/roots", get(roots))
        .route("/api/list/{root_id}", get(list))
        .route("/api/files/{root_id}", get(files))
        .route("/api/files/{root_id}/{*path}", get(files))
        .with_state(state)
}

/// Serves the embedded Web Client page (see [`WEB_CLIENT_PAGE`]).
async fn web_client_page() -> Response {
    response(
        StatusCode::OK,
        header::CONTENT_TYPE,
        "text/html; charset=utf-8",
        || Body::from(WEB_CLIENT_PAGE),
    )
}

/// The Host info of `GET /api/host` (docs/host-api.md §4.1).
#[derive(Serialize)]
struct HostInfo {
    host_name: String,
    protocol_version: u32,
    password_required: bool,
    approval_required: bool,
}

/// Serves `GET /api/host`: public, `Cache-Control: no-store`.
async fn host_info(State(state): State<NetworkState>) -> Response {
    let (password_required, approval_required) = {
        let registry = registry::lock(&state.registry);
        (
            registry.password_hash().is_some(),
            registry.approval_required(),
        )
    };
    let info = HostInfo {
        host_name: machine_name(),
        protocol_version: PROTOCOL_VERSION,
        password_required,
        approval_required,
    };
    json(StatusCode::OK, &info)
}

/// The JSON body of `POST /api/pair` (docs/host-api.md §4.2).
///
/// Only the fields this slice reads are declared; the contract says the Host
/// ignores unknown fields, and `serde` does by default.
#[derive(Deserialize)]
struct PairRequest {
    client: String,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    model: Option<String>,
    /// The optional Host password (issue #56); `None` while no password is set.
    #[serde(default)]
    password: Option<String>,
    /// The single-use Pairing Token from the QR code (issue #58), the
    /// alternative to the password when one is set. Ignored while no password
    /// is set.
    #[serde(default)]
    pair_token: Option<String>,
    /// The Companion App's protocol version (issue #91, docs/host-api.md §2):
    /// required when `client` is `"companion"`, ignored for a Web Client.
    #[serde(default)]
    protocol_version: Option<u32>,
}

/// The immediate-success pair result of §4.2. `device_token` is the Companion
/// App's (issue #92) and is present only for a newly paired Companion Device —
/// never for a Web Client and never on re-pairing — so it is omitted, not
/// null, whenever there is none (docs/host-api.md §4.2).
#[derive(Serialize)]
struct PairApproved {
    status: &'static str,
    device: registry::Device,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_token: Option<String>,
}

/// The held pair result of §4.2. The pairing request is stored in the registry
/// (issue #78), so the id is pollable until resolved or expired.
#[derive(Serialize)]
struct PairPending {
    status: &'static str,
    pairing_request_id: String,
    poll_after_ms: u32,
}

/// The status-only pair poll result of §4.3: `pending`, `denied` or `expired`.
#[derive(Serialize)]
struct PairPollStatus {
    status: &'static str,
}

/// Serves `POST /api/pair`.
///
/// A malformed body or an unknown `client` is 400 `invalid_request`. While a
/// password is set, only the correct password admits — at once, with a Session
/// cookie and **no** Approval step (docs/host-api.md §3, the Approval table) —
/// and a wrong or missing password is 401 `invalid_credential` (issue #56).
/// With no password, the route behaves exactly as #46 left it: a valid pair is
/// held (202 pending shape, the request stored and pollable, issue #78) while
/// Approval is on, and admitted at once (200 plus a Session cookie) while
/// Approval is off.
async fn pair(
    State(state): State<NetworkState>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_else(|_| axum::body::Bytes::new());
    let request: PairRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return invalid_request("The body must be a JSON pair request."),
    };
    let kind = match ClientKind::try_from(request.client.as_str()) {
        Ok(kind) => kind,
        Err(_) => return invalid_request("The client must be \"web\" or \"companion\"."),
    };
    // The §2 gate runs before any credential check or Pairing state, so a
    // wrong version never counts as a failed credential (issue #91).
    if let Err(response) = gate_protocol_version(kind, request.protocol_version) {
        return response;
    }

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let remote_ip = remote.ip().to_string();
    let source_addr = state.peer_address.peer_address(remote, user_agent);
    let display_name = derive_display_name(kind, &request, user_agent, &remote_ip);

    // The password gate: while a password is set it decides admission, with no
    // Approval step. The hash is copied out and the lock released before the
    // memory-hard check runs off the async worker, so a slow hash never stalls
    // the runtime.
    let stored_hash = registry::lock(&state.registry).password_hash();
    if let Some(hash) = stored_hash {
        // The rate limit is checked *before* any credential is verified, so a
        // blocked Device learns nothing about whether its guess was right
        // (issue #57, docs/host-api.md §3). A Pairing Token counts in the same
        // bucket as a password (issue #58).
        let blocked = {
            let registry = registry::lock(&state.registry);
            registry.check_rate_limited(&source_addr, now_ms())
        };
        if let Some(retry_after_seconds) = blocked {
            return rate_limited(retry_after_seconds);
        }

        // A `pair_token` is the alternative to the password (issue #58). An
        // empty value is treated as absent, so a client may send `null` or `""`.
        let presented_token = request.pair_token.as_deref().map(str::trim);
        let presented_password = request.password;

        if let Some(pair_token) = presented_token.filter(|token| !token.is_empty()) {
            // Spend the token: only the current, unexpired value admits, and it
            // is removed here so it admits exactly once.
            let spent = {
                let mut registry = registry::lock(&state.registry);
                registry.spend_pairing_token(pair_token, now_ms())
            };
            if !spent {
                // A used, expired, regenerated or unknown token counts as a
                // failed credential (issue #58, in #57's bucket).
                registry::lock(&state.registry).record_failed_credential(&source_addr, now_ms());
                return invalid_pair_token();
            }
            // A success resets the counter (issue #57).
            registry::lock(&state.registry).reset_rate_limit(&source_addr);

            let browser = user_agent::browser_family(user_agent).to_string();
            let mut registry = registry::lock(&state.registry);
            let (admitted, _session, token) =
                registry.admit_or_repair(browser, remote_ip, display_name, kind);
            drop(registry);
            return json_with_cookie(
                StatusCode::OK,
                &PairApproved {
                    status: "approved",
                    device: admitted,
                    device_token: None,
                },
                cookies::session_cookie(&token),
            );
        }

        if !verify_off_worker(hash, presented_password).await {
            registry::lock(&state.registry).record_failed_credential(&source_addr, now_ms());
            return invalid_credential("The password is wrong or missing.");
        }
        // A success resets the counter (issue #57).
        registry::lock(&state.registry).reset_rate_limit(&source_addr);

        let browser = user_agent::browser_family(user_agent).to_string();
        let mut registry = registry::lock(&state.registry);
        let (admitted, _session, token) =
            registry.admit_or_repair(browser, remote_ip, display_name, kind);
        drop(registry);
        return json_with_cookie(
            StatusCode::OK,
            &PairApproved {
                status: "approved",
                device: admitted,
                device_token: None,
            },
            cookies::session_cookie(&token),
        );
    }

    // No password: the Approval path involves no credential check, so a
    // pending/approved/denied/expired Pairing request never counts against the
    // rate limit (issue #57).
    let mut registry = registry::lock(&state.registry);
    if registry.approval_required() {
        // The request is now stored and pollable (issue #78); no Device or
        // Session exists until the Host user approves.
        let pairing_request_id = mint_id("pair_", 8);
        registry.add_pairing_request(registry::PairingRequest {
            browser: user_agent::browser_family(user_agent).to_string(),
            remote_addr: remote.to_string(),
            remote_ip: remote_ip.clone(),
            display_name,
            kind,
            // The identity the request will admit (issue #93): a Companion
            // App request carries its reported identity so the approval
            // reuses a known Device's record as §4.2 does; a Web Client
            // request needs none.
            identity: if kind == ClientKind::Companion {
                companion_identity(&request, user_agent, &remote_ip)
            } else {
                String::new()
            },
            asked_ms: now_ms(),
            pairing_request_id: pairing_request_id.clone(),
            state: registry::PairingState::Pending,
            device: None,
            session_token: None,
            cookie_delivered: false,
            token_delivered: false,
        });
        drop(registry);
        return json(
            StatusCode::ACCEPTED,
            &PairPending {
                status: "pending_approval",
                pairing_request_id,
                poll_after_ms: 2000,
            },
        );
    }

    // A Companion App under Approval-off is admitted at once and, on first
    // Pairing, minted a Device Token (issue #92, docs/host-api.md §4.2): the
    // token is returned exactly once, only its hash is stored, and the store
    // save must succeed BEFORE the token leaves the Host — a failed write
    // answers 500 `server_error` and admits nothing.
    if kind == ClientKind::Companion {
        let identity = companion_identity(&request, user_agent, &remote_ip);
        let known = companion_devices::lock(&state.companion_devices).find(&identity);
        let (device, device_token, session_token) = match known {
            // Known Device: re-pairing. Same `device_id`, no token (§4.2); the
            // Host user's rename, if any, is kept.
            Some(record) => {
                let display_name = kept_display_name(&registry, &record);
                let (device, _session, token) = registry.admit_companion(
                    &record.device_id,
                    display_name,
                    user_agent::browser_family(user_agent).to_string(),
                    remote_ip,
                );
                (device, None, token)
            }
            None => {
                let device_token = mint_id("dt_", 32);
                let record = companion_devices::CompanionDeviceRecord {
                    device_id: mint_id("dev_", 6),
                    identity,
                    display_name,
                    token_hash: companion_devices::token_hash(&device_token),
                };
                // Persist first (issue #92): a failed write must not hand the
                // app a token the Host will forget after Start.
                let admitted =
                    companion_devices::lock(&state.companion_devices).admit(record.clone());
                if let Err(error) = admitted {
                    drop(registry);
                    eprintln!("saving the Companion Device store failed: {error}");
                    return server_error("Pairing could not be recorded; try again.");
                }
                let (device, _session, token) = registry.admit_companion(
                    &record.device_id,
                    record.display_name,
                    user_agent::browser_family(user_agent).to_string(),
                    remote_ip,
                );
                (device, Some(device_token), token)
            }
        };
        drop(registry);
        let body = PairApproved {
            status: "approved",
            device,
            device_token,
        };
        return json_with_cookie(
            StatusCode::OK,
            &body,
            cookies::session_cookie(&session_token),
        );
    }

    let browser = user_agent::browser_family(user_agent).to_string();
    let (admitted, _session, token) =
        registry.admit_or_repair(browser, remote_ip, display_name, kind);
    drop(registry);

    json_with_cookie(
        StatusCode::OK,
        &PairApproved {
            status: "approved",
            device: admitted,
            device_token: None,
        },
        cookies::session_cookie(&token),
    )
}

/// Serves `GET /api/pair/{pairing_request_id}` (docs/host-api.md §4.3, issue
/// #78): the poll for a held Pairing request. No Session is needed; the
/// request id is a secret.
///
/// Returns `pending`, `approved` (with the Device object, and `Set-Cookie`
/// minting the Session on the first approved poll only — a second poll
/// re-mints no cookie), `denied`, or `expired` (no cookie ever). An unknown id
/// is 404 `not_found` in the error envelope.
///
/// The Device Token (issue #93, docs/host-api.md §4.3): the first approved
/// poll of a Companion App request mints it (64-b's minting and hashing),
/// persists only its hash — the save must succeed before the token leaves the
/// Host, so a failed write answers 500 `server_error` and no token or cookie
/// exists anywhere — and delivers it exactly once, alongside the cookie. A
/// second poll answers the same status and Device with no token and no
/// cookie: a lost token means pairing again. A denied or expired request
/// never reaches here with a token, and a Web Client request is never minted
/// one. A known Companion Device's poll reuses its record and carries no
/// token (§4.2's re-pair rule).
async fn poll_pair(
    State(state): State<NetworkState>,
    Path(pairing_request_id): Path<String>,
) -> Response {
    let now = now_ms();
    let mut registry = registry::lock(&state.registry);

    let Some(request) = registry.pairing_request(&pairing_request_id, now) else {
        return not_found("The pairing request id is unknown.");
    };
    match request.state {
        registry::PairingState::Pending => {
            drop(registry);
            json(StatusCode::OK, &PairPollStatus { status: "pending" })
        }
        registry::PairingState::Approved => {
            let device = request
                .device
                .clone()
                .expect("an approved request carries its Device");
            let is_companion = device.kind == ClientKind::Companion;
            let minted = request.token_delivered;
            if request.cookie_delivered {
                drop(registry);
                return json(
                    StatusCode::OK,
                    &PairApproved {
                        status: "approved",
                        device,
                        device_token: None,
                    },
                );
            }
            let token = request
                .session_token
                .clone()
                .expect("an approved request carries its Session token");

            // The first approved poll of a Companion App request mints the
            // Device Token and persists its hash BEFORE anything is answered
            // (issue #93): a failed save means no token was minted, no hash
            // was stored, and the app pairs again — the Host never persists a
            // token the app was never shown, and never shows one it would
            // forget. A known Companion Device's identity is already in the
            // store, so its poll mints no token (§4.2's re-pair rule); a new
            // Device's identity is not, so its poll mints exactly one and
            // records it keyed by the Device created at the approval.
            let device_token = if is_companion && !minted {
                let identity = request.identity.clone();
                let known = companion_devices::lock(&state.companion_devices).find(&identity);
                match known {
                    // Known Device: no token on the approved poll.
                    Some(_) => None,
                    None => {
                        let device_token = mint_id("dt_", 32);
                        let record = companion_devices::CompanionDeviceRecord {
                            device_id: device.device_id.clone(),
                            identity,
                            display_name: device.display_name.clone(),
                            token_hash: companion_devices::token_hash(&device_token),
                        };
                        // Persist before returning (issue #92's rule, on the
                        // poll path): a failed write hands out nothing.
                        let persisted =
                            companion_devices::lock(&state.companion_devices).admit(record);
                        if let Err(error) = persisted {
                            drop(registry);
                            eprintln!("saving the Companion Device store failed: {error}");
                            return server_error("Pairing could not be recorded; try again.");
                        }
                        Some(device_token)
                    }
                }
            } else {
                None
            };

            registry.mark_delivered(&pairing_request_id, device_token.is_some());
            drop(registry);
            json_with_cookie(
                StatusCode::OK,
                &PairApproved {
                    status: "approved",
                    device,
                    device_token,
                },
                cookies::session_cookie(&token),
            )
        }
        registry::PairingState::Denied => {
            drop(registry);
            json(StatusCode::OK, &PairPollStatus { status: "denied" })
        }
        registry::PairingState::Expired => {
            drop(registry);
            json(StatusCode::OK, &PairPollStatus { status: "expired" })
        }
    }
}

/// The display name for the Device-to-be: the Companion App's reported name,
/// or the browser family and remote address for a Web Client
/// (docs/host-api.md §3, "Pairing").
fn derive_display_name(
    kind: ClientKind,
    request: &PairRequest,
    user_agent: &str,
    remote_ip: &str,
) -> String {
    match kind {
        ClientKind::Companion => request
            .device_name
            .as_deref()
            .or(request.model.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| user_agent::display_name(user_agent, remote_ip)),
        ClientKind::Web => user_agent::display_name(user_agent, remote_ip),
    }
}

/// A Companion App's reported identity (issue #92): `device_name`, else
/// `model`, trimmed. Re-pairing matches on this, so a later rename of the
/// mutable `display_name` never stops the Host recognising the Device. When
/// neither is reported the identity falls back to today's User-Agent naming,
/// the same string the Device's `display_name` then starts from.
fn companion_identity(request: &PairRequest, user_agent: &str, remote_ip: &str) -> String {
    request
        .device_name
        .as_deref()
        .or(request.model.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| user_agent::display_name(user_agent, remote_ip))
}

/// The display name a known Companion Device keeps on re-pairing (issue #92):
/// the Host user's rename wins, and only a Device never renamed falls back to
/// its original display name.
fn kept_display_name(
    registry: &registry::Registry,
    record: &companion_devices::CompanionDeviceRecord,
) -> String {
    registry
        .device(&record.device_id)
        .map(|device| device.display_name.clone())
        .unwrap_or_else(|| record.display_name.clone())
}

/// The §2 protocol-version gate for a `companion` request (issue #91):
/// `protocol_version` is required and must match `PROTOCOL_VERSION` exactly
/// (the rule for v1 is an exact match; v1 fails closed). A missing version is
/// 400 `invalid_request`; any other value is 426 `incompatible_protocol` with
/// the exact §2 body. The Web Client sends no version and is never gated.
///
/// Runs before any credential check, so a wrong version never counts as a
/// failed credential (docs/host-api.md §2, §3).
fn gate_protocol_version(kind: ClientKind, protocol_version: Option<u32>) -> Result<(), Response> {
    if kind != ClientKind::Companion {
        return Ok(());
    }
    match protocol_version {
        None => Err(invalid_request(
            "The Companion App must send its protocol_version.",
        )),
        Some(version) if version == PROTOCOL_VERSION => Ok(()),
        Some(sent) => Err(incompatible_protocol(sent)),
    }
}

/// A 426 `incompatible_protocol` error in the contract's error envelope
/// (issue #91, docs/host-api.md §2): the Companion App's protocol version is
/// not supported. The body is the exact §2 fixture, the message interpolating
/// the version the app sent, and both §2 fields present.
fn incompatible_protocol(sent: u32) -> Response {
    let body = serde_json::to_vec(&ErrorEnvelope {
        error: ApiError {
            code: INCOMPATIBLE_PROTOCOL,
            message: format!(
                "This Host uses protocol {PROTOCOL_VERSION}; the Companion App sent {sent}. \
                 Update the Host or the app."
            ),
            retry_after_seconds: None,
            host_protocol_version: Some(PROTOCOL_VERSION),
            supported_protocol_versions: Some(vec![PROTOCOL_VERSION]),
        },
    })
    .expect("an API response serializes");
    Response::builder()
        .status(StatusCode::UPGRADE_REQUIRED)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("a static header set builds")
}

/// The Session object of `GET /api/session` (docs/host-api.md §4.5).
#[derive(Serialize)]
struct SessionView {
    session_id: String,
    device: registry::Device,
    kind: ClientKind,
    host_protocol_version: u32,
}

/// Serves `GET /api/session`: the Session named by the live cookie, or 401.
async fn session(State(state): State<NetworkState>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    let registry = registry::lock(&state.registry);
    let Some(session) = registry.session(&token) else {
        return session_required();
    };
    let Some(device) = registry.device(&session.device_id) else {
        return session_required();
    };
    let view = SessionView {
        session_id: session.session_id.clone(),
        device: device.clone(),
        kind: session.kind,
        host_protocol_version: PROTOCOL_VERSION,
    };
    json(StatusCode::OK, &view)
}

/// Serves `DELETE /api/session`: ends the Session and clears the cookie, or 401.
async fn delete_session(State(state): State<NetworkState>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    let ended = registry::lock(&state.registry).end_session(&token);
    if !ended {
        return session_required();
    }
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::SET_COOKIE, cookies::clear_cookie())
        .body(Body::empty())
        .expect("a static header set builds")
}

/// One root in the `GET /api/roots` response (docs/host-api.md §5.1): the
/// opaque, stable `root_id` and the folder's own name.
#[derive(Serialize)]
struct RootView {
    root_id: String,
    name: String,
}

/// The `GET /api/roots` response body.
#[derive(Serialize)]
struct RootsView {
    roots: Vec<RootView>,
}

/// Serves `GET /api/roots` (docs/host-api.md §5.1, issue #89): the live Shared
/// Folder list the control face keeps current, each with its stable opaque
/// `root_id` and its own name, in the order the folders were added.
///
/// A live Session is required, using the same cookie and registry Session
/// lookup as the other authenticated routes; without one the route answers 401
/// `session_required`. The response carries `Cache-Control: no-store` like the
/// other JSON routes.
async fn roots(State(state): State<NetworkState>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    let registry = registry::lock(&state.registry);
    if registry.session(&token).is_none() {
        return session_required();
    }
    let roots = registry
        .shared_folders()
        .iter()
        .map(|path| RootView {
            root_id: root_id(path),
            name: root_name(path),
        })
        .collect();
    drop(registry);
    json(StatusCode::OK, &RootsView { roots })
}

/// One entry in the `GET /api/list/{root_id}` response (docs/host-api.md §5.2).
#[derive(Serialize)]
struct ListEntry {
    name: String,
    /// `"file"` or `"folder"`.
    kind: &'static str,
    /// The file's byte size; `null` for a folder.
    size: Option<u64>,
    /// The file's modified time in milliseconds since the Unix epoch.
    modified_ms: u64,
}

/// The `GET /api/list/{root_id}` response body.
#[derive(Serialize)]
struct ListView {
    /// The requested path, decoded and `/`-joined; empty at the root.
    path: String,
    entries: Vec<ListEntry>,
}

/// Serves `GET /api/list/{root_id}?path=` (docs/host-api.md §5.2, issue #90):
/// one level of a Shared Folder, folders first then case-insensitive name.
///
/// A live Session is required, using the same cookie and registry Session
/// lookup as the other authenticated routes. The path is decoded and validated
/// by the shared path-safety module (#87, #62 and the Receive Folder routes
/// reuse it): bad encoding or segments are 400 `invalid_path`, an escaping link
/// or unreadable folder is 403 `outside_root`, and an unknown root or missing
/// folder is 404 `not_found`. The response carries `Cache-Control: no-store`.
async fn list(
    State(state): State<NetworkState>,
    Path(requested_root_id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };

    // Resolve the root and release the registry lock before touching the disk,
    // so a slow filesystem never stalls the control face.
    let root = {
        let registry = registry::lock(&state.registry);
        if registry.session(&token).is_none() {
            return session_required();
        }
        registry
            .shared_folders()
            .into_iter()
            .find(|path| root_id(path) == requested_root_id)
    };
    let Some(root) = root else {
        return not_found("The Shared Folder id is unknown.");
    };

    // The route controls query decoding itself (via `RawQuery` and the shared
    // module), so malformed percent-encoding is the contract's 400
    // `invalid_path`, never a generic extractor rejection.
    let raw_path = path_query_param(query.as_deref());
    let resolved = match path_safety::resolve_under(&root, raw_path) {
        Ok(resolved) => resolved,
        Err(PathError::InvalidPath) => return invalid_path(),
        Err(PathError::OutsideRoot) => return outside_root(),
        Err(PathError::NotFound) => return not_found("The folder was not found."),
    };

    let entries = match read_entries(&resolved.path, &root) {
        Ok(entries) => entries,
        // A path that is not a folder is a missing folder from this route's
        // point of view; any other read error may be a link out of the root.
        Err(ReadEntriesError::NotAFolder) => return not_found("The folder was not found."),
        Err(ReadEntriesError::Unreadable) => return outside_root(),
    };

    json(
        StatusCode::OK,
        &ListView {
            path: resolved.normalized,
            entries,
        },
    )
}

/// The raw (still percent-encoded) value of the `path` query parameter, or `""`
/// when absent. The route owns this so it can hand the value to the path-safety
/// module rather than letting an extractor decode (and reject) it first.
fn path_query_param(query: Option<&str>) -> &str {
    let Some(query) = query else {
        return "";
    };
    for pair in query.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (key, value),
            None => (pair, ""),
        };
        if key == "path" {
            return value;
        }
    }
    ""
}

/// Why reading a directory failed, split by the contract's response.
enum ReadEntriesError {
    /// The path exists but is not a folder (404 `not_found`).
    NotAFolder,
    /// The folder could not be read (403 `outside_root`): it may be a link out
    /// of the root, or an unreadable folder.
    Unreadable,
}

/// Lists one level of `dir`, folders first then case-insensitive name, with the
/// entry's size and modified time.
///
/// `root` is the canonical Shared Folder, so an entry that is a link resolving
/// outside is never followed or listed. A broken link or an entry that vanishes
/// mid-listing is skipped; a failure to read the folder itself is reported.
fn read_entries(
    dir: &std::path::Path,
    root: &std::path::Path,
) -> Result<Vec<ListEntry>, ReadEntriesError> {
    let read_dir = std::fs::read_dir(dir).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            ReadEntriesError::NotAFolder
        }
        _ => ReadEntriesError::Unreadable,
    })?;

    let mut entries = Vec::new();
    for entry in read_dir {
        let Ok(entry) = entry else {
            return Err(ReadEntriesError::Unreadable);
        };
        let path = entry.path();

        // Resolve every entry before reading its metadata, so the Host never
        // follows a link out of the root (docs/host-api.md §1). An entry that
        // resolves outside, a broken link, or an entry that vanishes mid-listing
        // is simply not listed.
        let Ok(canonical) = dunce::canonicalize(&path) else {
            continue;
        };
        if !canonical.starts_with(root) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&canonical) else {
            continue;
        };

        let name = entry.file_name().to_string_lossy().into_owned();
        let modified_ms = modified_ms(&metadata);
        let (kind, size) = if metadata.is_dir() {
            ("folder", None)
        } else {
            ("file", Some(metadata.len()))
        };
        entries.push(ListEntry {
            name,
            kind,
            size,
            modified_ms,
        });
    }

    entries.sort_by(|a, b| {
        let rank = |entry: &ListEntry| usize::from(entry.kind != "folder");
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

/// The parsed byte range of a `Range` request (docs/host-api.md §5.3).
enum ByteRange {
    /// Serve the whole file with 200: no range, an invalid range, a suffix
    /// range, or a multi-range request (which the contract answers whole).
    Whole,
    /// Serve `start..=end` with 206.
    Partial { start: u64, end: u64 },
    /// The range starts at or beyond EOF (416).
    Unsatisfiable,
}

/// Parses the single `Range` value the contract supports: `bytes=N-` or
/// `bytes=N-M`. Anything else is ignored and the whole file is served, as
/// HTTP permits; a multi-range request is answered whole by the contract.
fn parse_byte_range(range: &str, size: u64) -> ByteRange {
    let Some(spec) = range.trim().strip_prefix("bytes=") else {
        return ByteRange::Whole;
    };
    // One range only: a multi-range request is answered with the whole file.
    if spec.contains(',') {
        return ByteRange::Whole;
    }
    let Some((start, end)) = spec.split_once('-') else {
        return ByteRange::Whole;
    };
    // A suffix range (`-N`) is not part of the contract; ignore it.
    let Ok(start) = start.trim().parse::<u64>() else {
        return ByteRange::Whole;
    };
    // A range starting at or beyond the end is unsatisfiable. This also covers
    // an empty file, where every start is at or beyond the end.
    if start >= size {
        return ByteRange::Unsatisfiable;
    }
    let end = if end.trim().is_empty() {
        size - 1
    } else {
        match end.trim().parse::<u64>() {
            // An end past EOF is clamped to the last byte, as HTTP allows.
            Ok(end) => end.min(size - 1),
            Err(_) => return ByteRange::Whole,
        }
    };
    if start > end {
        return ByteRange::Unsatisfiable;
    }
    ByteRange::Partial { start, end }
}

/// Serves `GET`/`HEAD /api/files/{root_id}/{path}` (docs/host-api.md §5.3,
/// issue #87): the bytes of one file with byte-range resume.
///
/// A `GET` starts a `host_to_device` Transfer row for the download (issue
/// #88): it is `running` with `bytes` at the requested range start, counted up
/// as the Host writes the response, `done` when the last byte is written,
/// `paused` when the connection drops mid-response, and `failed` when the
/// source changes underneath. `HEAD` starts none. A live Session is required.
/// The path is decoded and validated by the shared path-safety module (#90):
/// bad encoding or segments are 400 `invalid_path`, an escaping link is 403
/// `outside_root`, and an unknown root, missing file or folder is 404
/// `not_found`. The body streams from disk, so a large file is never read
/// whole into memory.
async fn files(
    State(state): State<NetworkState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };

    // The route owns path decoding (via the shared module), so malformed
    // percent-encoding is the contract's 400 `invalid_path`, not a generic
    // extractor rejection. `OriginalUri` preserves the raw, encoded path.
    let raw_path = uri
        .path()
        .strip_prefix("/api/files/")
        .and_then(|rest| rest.split_once('/').map(|(_, path)| path))
        .unwrap_or("");

    let (root, device_id) = {
        let registry = registry::lock(&state.registry);
        // The Session's Device owns the Transfer row this `GET` creates (issue
        // #88); the id is cloned so the row outlives the lock.
        let Some(device_id) = registry
            .session(&token)
            .map(|session| session.device_id.clone())
        else {
            return session_required();
        };
        let requested_root_id = uri
            .path()
            .strip_prefix("/api/files/")
            .and_then(|rest| rest.split('/').next())
            .unwrap_or("");
        let root = registry
            .shared_folders()
            .into_iter()
            .find(|path| root_id(path) == requested_root_id);
        (root, device_id)
    };
    let Some(root) = root else {
        return not_found("The Shared Folder id is unknown.");
    };

    let resolved = match path_safety::resolve_under(&root, raw_path) {
        Ok(resolved) => resolved,
        Err(PathError::InvalidPath) => return invalid_path(),
        Err(PathError::OutsideRoot) => return outside_root(),
        Err(PathError::NotFound) => return not_found("The file was not found."),
    };

    // A folder is not a file: this route serves files only.
    let metadata = match std::fs::metadata(&resolved.path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::NotFound => not_found("The file was not found."),
                _ => outside_root(),
            }
        }
    };
    if !metadata.is_file() {
        return not_found("The file was not found.");
    }

    let size = metadata.len();
    let modified = metadata.modified().ok();
    let modified_ms = modified_ms(&metadata);
    let etag = format!("\"{size}-{modified_ms}\"");

    // `If-Range` with the current ETag lets the resume continue; a changed
    // source (or any other If-Range value) falls back to the whole file, so
    // versions are never mixed.
    let if_range_matches = headers
        .get(header::IF_RANGE)
        .and_then(|value| value.to_str().ok())
        .is_none_or(|value| value.trim() == etag);
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let outcome = match range {
        Some(range) if if_range_matches => parse_byte_range(range, size),
        _ => ByteRange::Whole,
    };
    // A `Range` request for the same file and Session continues its paused
    // Transfer row from the requested offset (issue #88, docs/host-api.md
    // §5.3); every other request — a plain `GET`, an `If-Range` mismatch, an
    // unsatisfiable range — starts a fresh row.
    let resume = matches!(outcome, ByteRange::Partial { .. });

    let (status, content_range, content_length, start) = match outcome {
        ByteRange::Whole => (StatusCode::OK, None, size, 0),
        ByteRange::Partial { start, end } => (
            StatusCode::PARTIAL_CONTENT,
            Some(format!("bytes {start}-{end}/{size}")),
            end - start + 1,
            start,
        ),
        ByteRange::Unsatisfiable => return range_not_satisfiable(size),
    };

    let name = resolved
        .segments
        .last()
        .map(String::as_str)
        .unwrap_or("download");
    let content_type = mime_guess::from_path(&resolved.path)
        .first_or_octet_stream()
        .to_string();

    let mut builder = Response::builder()
        .status(status)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, etag)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_DISPOSITION, content_disposition(name))
        .header(header::CONTENT_LENGTH, content_length.to_string())
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(last_modified) = modified {
        builder = builder.header(
            header::LAST_MODIFIED,
            httpdate::fmt_http_date(last_modified),
        );
    }
    if let Some(content_range) = content_range {
        builder = builder.header(header::CONTENT_RANGE, content_range);
    }

    // `HEAD` answers the same headers with no body and starts nothing. A
    // zero-length range has nothing to stream either.
    if method == Method::HEAD || content_length == 0 {
        return builder
            .body(Body::empty())
            .expect("a static file header set builds");
    }

    let mut file = match tokio::fs::File::open(&resolved.path).await {
        Ok(file) => file,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::NotFound => not_found("The file was not found."),
                _ => outside_root(),
            }
        }
    };
    if start > 0 {
        if let Err(error) = file.seek(std::io::SeekFrom::Start(start)).await {
            return match error.kind() {
                std::io::ErrorKind::NotFound => not_found("The file was not found."),
                _ => outside_root(),
            };
        }
    }

    // A `GET` starts or continues a `host_to_device` Transfer row for this
    // download (issue #88): it is `running` with `bytes` at the requested range
    // start, and the streaming body counts it up as the Host writes. A
    // `Range` request continues the paused row when one matches this file and
    // Session. `HEAD` never reaches here, and a zero-length body started no row.
    let transfer_id = registry::lock(&state.registry).start_transfer(&registry::TransferStart {
        device_id: &device_id,
        root: &root,
        path: &resolved.normalized,
        name,
        size,
        modified_ms,
        start,
        resume,
    });
    let body = Body::from_stream(TransferBody {
        file,
        source: resolved.path.clone(),
        registry: state.registry.clone(),
        transfer_id,
        remaining: content_length,
        source_size: size,
        source_modified_ms: modified_ms,
        buf: Vec::new(),
    });
    builder.body(body).expect("a static file header set builds")
}

/// The largest chunk a Transfer body reads per poll (issue #88).
const TRANSFER_CHUNK_SIZE: usize = 64 * 1024;

/// A file download's response body, counting the bytes into its Transfer row as
/// the Host writes them (issue #88).
///
/// The row is `running` from creation and `done` when the last promised byte is
/// written. The read buffer is reused across polls and the promised
/// `Content-Length` bounds every read, so a large file streams from disk and is
/// never read whole into memory. Every poll also re-checks the source against
/// the size and modified time it was created with: a change mid-response fails
/// the Transfer with `source_changed` and aborts the response (docs/host-api.md
/// §5.3).
struct TransferBody {
    file: tokio::fs::File,
    /// The canonical source path, re-stat'ed every poll.
    source: PathBuf,
    registry: SharedRegistry,
    transfer_id: String,
    /// Bytes still to write in this response.
    remaining: u64,
    /// The source's size when the response was built.
    source_size: u64,
    /// The source's modified time (epoch ms) when the response was built.
    source_modified_ms: u64,
    /// The reused read buffer, resized to the current chunk each poll.
    buf: Vec<u8>,
}

impl Stream for TransferBody {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // `TransferBody` is Unpin, so the file can be pinned again on demand.
        let this = &mut *self;
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        // Every write is an opportunity to notice the source changed: the
        // re-check fails the Transfer with `source_changed` and aborts the
        // response when the size or modified time no longer matches (issue
        // #88, docs/host-api.md §5.3).
        match std::fs::metadata(&this.source) {
            Ok(metadata)
                if metadata.len() == this.source_size
                    && modified_ms(&metadata) == this.source_modified_ms => {}
            Ok(_) => {
                registry::lock(&this.registry).fail_transfer(&this.transfer_id, "source_changed");
                return Poll::Ready(Some(Err(source_changed())));
            }
            Err(error) => {
                // The source vanished or became unreadable mid-response.
                registry::lock(&this.registry).fail_transfer(&this.transfer_id, "source_changed");
                return Poll::Ready(Some(Err(error)));
            }
        }
        let want = (TRANSFER_CHUNK_SIZE as u64).min(this.remaining) as usize;
        this.buf.resize(want, 0);
        let mut read_buf = tokio::io::ReadBuf::new(&mut this.buf[..want]);
        match AsyncRead::poll_read(Pin::new(&mut this.file), cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                let written = read_buf.filled().len();
                if written == 0 {
                    // The source ended before the promised bytes: it changed
                    // mid-response, between the re-check above and this read.
                    registry::lock(&this.registry)
                        .fail_transfer(&this.transfer_id, "source_changed");
                    return Poll::Ready(Some(Err(source_changed())));
                }
                this.remaining -= written as u64;
                let done = this.remaining == 0;
                registry::lock(&this.registry).advance_transfer(
                    &this.transfer_id,
                    written as u64,
                    done,
                );
                Poll::Ready(Some(Ok(Bytes::from(std::mem::take(&mut this.buf)))))
            }
            Poll::Ready(Err(error)) => {
                // A read error means the source is no longer what the response
                // promised: fail the row with the closest contract reason
                // (docs/host-api.md §8.1) and surface the error.
                registry::lock(&this.registry).fail_transfer(&this.transfer_id, "source_changed");
                Poll::Ready(Some(Err(error)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The error a mid-response source change surfaces (issue #88): the response
/// promised bytes the source no longer has.
fn source_changed() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "the source changed mid-response",
    )
}

impl Drop for TransferBody {
    fn drop(&mut self) {
        // The connection ended before the last promised byte: pause the row so
        // it frees its slot and the next `Range` request for the same file and
        // Session can continue it (issue #88). A body that was fully written is
        // already `done`, a failed row keeps its reason, and a row cleared by a
        // Stop is gone — all no-ops here.
        registry::lock(&self.registry).pause_transfer(&self.transfer_id, "device_offline");
    }
}

/// The `Content-Disposition` value for a download (docs/host-api.md §5.3): the
/// real UTF-8 name in RFC 5987 `filename*` plus an ASCII fallback, so a
/// browser's download manager saves the real name.
fn content_disposition(name: &str) -> String {
    format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback(name),
        rfc5987_encode(name)
    )
}

/// An ASCII-only fallback filename: printable ASCII survives except the quote
/// and backslash a quoted-string cannot carry, and anything else becomes `_`.
fn ascii_fallback(name: &str) -> String {
    let mut fallback: String = name
        .chars()
        .map(|ch| {
            if ch == ' ' || (ch.is_ascii_graphic() && ch != '"' && ch != '\\') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if fallback.is_empty() {
        fallback.push_str("download");
    }
    fallback
}

/// Percent-encodes `name` for RFC 5987's `filename*`: every byte outside the
/// `attr-char` set becomes `%XX`, so a space is `%20` and a UTF-8 name is its
/// percent-encoded bytes.
fn rfc5987_encode(name: &str) -> String {
    const ATTR_CHAR: &[u8] = b"!#$&+-.^_`|~";
    let mut encoded = String::new();
    for &byte in name.as_bytes() {
        if byte.is_ascii_alphanumeric() || ATTR_CHAR.contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The opaque, URL-safe id for a Shared Folder (issue #89): `root_` plus the
/// first 128 bits of the SHA-256 of its canonical path, hex-encoded.
///
/// Hashing the canonical path makes the id deterministic — the same folder gets
/// the same id across a Stop → Start cycle, a Host restart, or a fresh Host over
/// the same app-data — while the one-way digest never leaks the path. The width
/// keeps collisions negligible. Clients must not parse it (docs/host-api.md §1).
fn root_id(canonical_path: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(canonical_path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();

    let mut id = String::with_capacity("root_".len() + 32);
    id.push_str("root_");
    for byte in &digest[..16] {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// A Shared Folder's own name: its final path component (issue #89). A path
/// with no final component (a filesystem root) falls back to its display form.
fn root_name(canonical_path: &std::path::Path) -> String {
    canonical_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| canonical_path.display().to_string())
}

/// The JSON body of `POST /api/session` (docs/host-api.md §4.4).
///
/// Only the fields this slice reads are declared; an unknown field is simply
/// ignored (docs/host-api.md §1).
#[derive(Deserialize)]
struct SessionRequest {
    client: String,
    /// The Host password (issue #56). Optional in the body: absent is a
    /// missing credential, not a malformed request.
    #[serde(default)]
    password: Option<String>,
    /// The Companion App's Device Token (issue #94, docs/host-api.md §4.4):
    /// the long-lived reconnect credential the app stored at its first
    /// Pairing. Empty is treated as absent, so a client may send `null` or
    /// `""`.
    #[serde(default)]
    device_token: Option<String>,
    /// The Companion App's protocol version (issue #91, docs/host-api.md §2):
    /// required when `client` is `"companion"`, ignored for a Web Client.
    #[serde(default)]
    protocol_version: Option<u32>,
}

/// Serves `POST /api/session` (docs/host-api.md §4.4, issues #56 and #94).
///
/// The Companion App branch: a presented Device Token whose hash is known
/// answers 200 with the Session object and `Set-Cookie` — no Pairing, no
/// Approval (the token *is* the credential); an unknown or revoked token is
/// 401 `invalid_credential`, never a server error. A companion request with
/// no token, and the Web Client branch, keep #56's password behavior: a
/// matching password returns 200 with the Session object and `Set-Cookie`;
/// a wrong or missing password is 401 `invalid_credential` — a missing
/// credential is not a 400 — and with no password set there is no credential
/// to sign in with, so every attempt is 401 `invalid_credential` too. A
/// malformed body or an unknown `client` is 400 `invalid_request`.
async fn post_session(
    State(state): State<NetworkState>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_else(|_| axum::body::Bytes::new());
    let request: SessionRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return invalid_request("The body must be a JSON session request."),
    };
    let kind = match ClientKind::try_from(request.client.as_str()) {
        Ok(kind) => kind,
        Err(_) => return invalid_request("The client must be \"web\" or \"companion\"."),
    };
    // The §2 gate runs before any credential check — including the rate
    // limit — so a wrong version never counts as a failed credential
    // (issue #91, docs/host-api.md §2 and §3).
    if let Err(response) = gate_protocol_version(kind, request.protocol_version) {
        return response;
    }

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let source_addr = state.peer_address.peer_address(remote, user_agent);

    // The rate limit is checked before the credential is verified, so a blocked
    // Device learns nothing: the correct password during the block is still
    // 429 (issue #57, docs/host-api.md §3).
    let blocked = {
        let registry = registry::lock(&state.registry);
        registry.check_rate_limited(&source_addr, now_ms())
    };
    if let Some(retry_after_seconds) = blocked {
        return rate_limited(retry_after_seconds);
    }

    // The Device Token path (issue #94, docs/host-api.md §4.4): a Companion
    // App reconnects by presenting the token it stored at its first Pairing.
    // Only its SHA-256 is ever stored, so the check is one fast digest away —
    // no slow hashing, and an unknown or revoked token is 401
    // `invalid_credential`, never a server error. A presented token bypasses
    // the password branch entirely; no token keeps today's behavior below.
    if kind == ClientKind::Companion {
        let presented_token = request.device_token.as_deref().map(str::trim);
        if let Some(presented) = presented_token.filter(|token| !token.is_empty()) {
            let hash = companion_devices::token_hash(presented);
            let known = companion_devices::lock(&state.companion_devices).find_by_token_hash(&hash);
            let Some(record) = known else {
                // An unknown or revoked token counts as a failed credential
                // exactly like a wrong password (docs/host-api.md §3); no new
                // rate-limit policy is added here.
                registry::lock(&state.registry).record_failed_credential(&source_addr, now_ms());
                return invalid_credential("The Device Token is unknown or was revoked.");
            };
            // A success resets the counter (issue #57).
            registry::lock(&state.registry).reset_rate_limit(&source_addr);

            // The store record is the source of truth: the same `device_id`
            // and the Host user's rename, if any, are kept. No Pairing and no
            // Approval is involved — the token *is* the credential.
            let mut registry = registry::lock(&state.registry);
            let display_name = kept_display_name(&registry, &record);
            let (device, session, token) = registry.admit_companion(
                &record.device_id,
                display_name,
                user_agent::browser_family(user_agent).to_string(),
                remote.ip().to_string(),
            );
            drop(registry);
            let view = SessionView {
                session_id: session.session_id,
                device,
                kind,
                host_protocol_version: PROTOCOL_VERSION,
            };
            return json_with_cookie(StatusCode::OK, &view, cookies::session_cookie(&token));
        }
    }

    let stored_hash = registry::lock(&state.registry).password_hash();
    let Some(hash) = stored_hash else {
        // No password is set: there is no credential to check, so this is not
        // a failed credential attempt and does not count against the limit.
        return invalid_credential("No password is set; pair to join instead.");
    };
    if !verify_off_worker(hash, request.password).await {
        registry::lock(&state.registry).record_failed_credential(&source_addr, now_ms());
        return invalid_credential("The password is wrong or missing.");
    }
    // A success resets the counter (issue #57).
    registry::lock(&state.registry).reset_rate_limit(&source_addr);

    let remote_ip = remote.ip().to_string();
    let display_name = user_agent::display_name(user_agent, &remote_ip);
    let browser = user_agent::browser_family(user_agent).to_string();

    let mut registry = registry::lock(&state.registry);
    let (device, session, token) = registry.admit_or_repair(browser, remote_ip, display_name, kind);
    drop(registry);

    let view = SessionView {
        session_id: session.session_id,
        device,
        kind,
        host_protocol_version: PROTOCOL_VERSION,
    };
    json_with_cookie(StatusCode::OK, &view, cookies::session_cookie(&token))
}

/// The stable error codes this slice's routes use (docs/host-api.md §1).
const INVALID_REQUEST: &str = "invalid_request";
const INVALID_PATH: &str = "invalid_path";
const INVALID_CREDENTIAL: &str = "invalid_credential";
const INVALID_PAIR_TOKEN: &str = "invalid_pair_token";
const SESSION_REQUIRED: &str = "session_required";
const OUTSIDE_ROOT: &str = "outside_root";
const NOT_FOUND: &str = "not_found";
const RANGE_NOT_SATISFIABLE: &str = "range_not_satisfiable";
const RATE_LIMITED: &str = "rate_limited";
const INCOMPATIBLE_PROTOCOL: &str = "incompatible_protocol";
const SERVER_ERROR: &str = "server_error";

/// A 400 `invalid_request` error in the contract's error envelope.
fn invalid_request(message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, INVALID_REQUEST, message)
}

/// A 500 `server_error` error in the contract's error envelope (issue #92):
/// an unexpected failure on the Host's side, here a Companion Device store
/// save that failed, so no token is handed out before the Host can remember it.
fn server_error(message: &str) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, SERVER_ERROR, message)
}

/// A 400 `invalid_path` error in the contract's error envelope (issue #90):
/// bad percent-encoding, or an empty, `.`, `..`, backslash or control-character
/// segment.
fn invalid_path() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        INVALID_PATH,
        "That path is not valid.",
    )
}

/// A 403 `outside_root` error in the contract's error envelope (issue #90): the
/// path resolves outside the Shared Folder, including through a link, or the
/// folder cannot be read.
fn outside_root() -> Response {
    error(
        StatusCode::FORBIDDEN,
        OUTSIDE_ROOT,
        "That path is outside the Shared Folder.",
    )
}

/// A 401 `session_required` error in the contract's error envelope.
fn session_required() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        SESSION_REQUIRED,
        "A live Session is required.",
    )
}

/// A 401 `invalid_credential` error in the contract's error envelope (issue
/// #56): a wrong or missing password.
fn invalid_credential(message: &str) -> Response {
    error(StatusCode::UNAUTHORIZED, INVALID_CREDENTIAL, message)
}

/// A 401 `invalid_pair_token` error in the contract's error envelope (issue
/// #58): a used, expired, regenerated or unknown Pairing Token. The client's
/// cue to ask for a new QR and fall back to the password.
fn invalid_pair_token() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        INVALID_PAIR_TOKEN,
        "The Pairing Token is expired, used, or unknown; ask for a new QR code.",
    )
}

/// A 429 `rate_limited` error in the contract's error envelope (issue #57),
/// carrying `retry_after_seconds` in the body and the matching `Retry-After`
/// header (docs/host-api.md §3).
fn rate_limited(retry_after_seconds: u64) -> Response {
    let body = serde_json::to_vec(&ErrorEnvelope {
        error: ApiError {
            code: RATE_LIMITED,
            message: format!("Too many failed attempts. Wait {retry_after_seconds} seconds."),
            retry_after_seconds: Some(retry_after_seconds),
            host_protocol_version: None,
            supported_protocol_versions: None,
        },
    })
    .expect("an API response serializes");
    Response::builder()
        .status(StatusCode::TOO_MANY_REQUESTS)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::RETRY_AFTER, retry_after_seconds.to_string())
        .body(Body::from(body))
        .expect("a static header set builds")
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

/// A 416 `range_not_satisfiable` error in the contract's error envelope (issue
/// #87), carrying `Content-Range: bytes */size` so the client learns the file's
/// real length (docs/host-api.md §5.3).
fn range_not_satisfiable(size: u64) -> Response {
    let body = serde_json::to_vec(&ErrorEnvelope {
        error: ApiError {
            code: RANGE_NOT_SATISFIABLE,
            message: "The requested byte range starts beyond the end of the file.".to_string(),
            retry_after_seconds: None,
            host_protocol_version: None,
            supported_protocol_versions: None,
        },
    })
    .expect("an API response serializes");
    Response::builder()
        .status(StatusCode::RANGE_NOT_SATISFIABLE)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_RANGE, format!("bytes */{size}"))
        .body(Body::from(body))
        .expect("a static header set builds")
}

/// A 404 `not_found` error in the contract's error envelope.
fn not_found(message: &str) -> Response {
    error(StatusCode::NOT_FOUND, NOT_FOUND, message)
}

/// The contract's error envelope (docs/host-api.md §1).
#[derive(Serialize)]
struct ErrorEnvelope {
    error: ApiError,
}

#[derive(Serialize)]
struct ApiError {
    code: &'static str,
    message: String,
    /// Present only on `rate_limited` (issue #57): the seconds to wait, matching
    /// the `Retry-After` header.
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_seconds: Option<u64>,
    /// Present only on `incompatible_protocol` (issue #91, docs/host-api.md
    /// §2): the Host's protocol version.
    #[serde(skip_serializing_if = "Option::is_none")]
    host_protocol_version: Option<u32>,
    /// Present only on `incompatible_protocol` (issue #91, docs/host-api.md
    /// §2): the versions this Host supports (one, today).
    #[serde(skip_serializing_if = "Option::is_none")]
    supported_protocol_versions: Option<Vec<u32>>,
}

/// Builds an error response in the envelope, with `Cache-Control: no-store`.
fn error(status: StatusCode, code: &'static str, message: &str) -> Response {
    json(
        status,
        &ErrorEnvelope {
            error: ApiError {
                code,
                message: message.to_string(),
                retry_after_seconds: None,
                host_protocol_version: None,
                supported_protocol_versions: None,
            },
        },
    )
}

/// Mints an opaque, URL-safe id: `prefix` plus `bytes` CSPRNG bytes as hex.
///
/// Ids are opaque and clients may not parse them (docs/host-api.md §1); the
/// `dev_`, `ses_` and `pair_` prefixes are for readers only.
fn mint_id(prefix: &str, bytes: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut random = vec![0u8; bytes];
    getrandom::fill(&mut random).expect("the OS CSPRNG is available");
    let mut id = String::with_capacity(prefix.len() + bytes * 2);
    id.push_str(prefix);
    for byte in random {
        id.push(HEX[(byte >> 4) as usize] as char);
        id.push(HEX[(byte & 0x0f) as usize] as char);
    }
    id
}

/// The modified time of `metadata` in milliseconds since the Unix epoch — the
/// ETag's second half (docs/host-api.md §5.3) and the Transfer row's resume
/// identity (issue #88). An unreportable modified time reads as `0`.
fn modified_ms(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// The current time in milliseconds since the Unix epoch, for `asked_ms` and
/// the lazy expiry checks (issue #78).
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the system clock is after the Unix epoch")
        .as_millis() as u64
}

/// A JSON response with the contract's content type and `no-store`.
fn json<T: Serialize + ?Sized>(status: StatusCode, value: &T) -> Response {
    let body = serde_json::to_vec(value).expect("an API response serializes");
    response(
        status,
        header::CONTENT_TYPE,
        "application/json; charset=utf-8",
        move || Body::from(body),
    )
}

/// A JSON response that also carries a `Set-Cookie` header.
fn json_with_cookie<T: Serialize + ?Sized>(
    status: StatusCode,
    value: &T,
    cookie: String,
) -> Response {
    let body = serde_json::to_vec(value).expect("an API response serializes");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::SET_COOKIE, cookie)
        .body(Body::from(body))
        .expect("a static header set builds")
}

/// Builds a response with a single content-type-ish header plus `no-store`.
fn response(
    status: StatusCode,
    name: header::HeaderName,
    value: &str,
    build_body: impl FnOnce() -> Body,
) -> Response {
    Response::builder()
        .status(status)
        .header(name, value)
        .header(header::CACHE_CONTROL, "no-store")
        .body(build_body())
        .expect("a fully static response header set builds")
}
