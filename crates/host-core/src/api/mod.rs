//! The Host's network face: the JSON API routes of `docs/host-api.md` §1–§4
//! and the JSON error envelope of §1.
//!
//! The router is stateless per request; everything mutable lives in the shared
//! registry ([`SharedRegistry`]) the control face also holds, so the network
//! face and the window agree on the Approval toggle, the Devices, the Sessions
//! and the held Pairing requests.

pub(crate) mod admission;
pub(crate) mod feed;
pub(crate) mod pairing;
pub(crate) mod receive;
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
use crate::settings::Settings;
use crate::{
    machine_name, ConnectedDevice, DeviceActionError, HttpRouter, PairingActionError,
    PeerAddressSource, PendingPairingRequest, TransferActionError, TransferRecord,
    PROTOCOL_VERSION,
};
use registry::ClientKind;

use self::admission::mint_and_persist;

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
    /// Serializes Receive Folder opens (issue #113): a resume scan and a fresh
    /// create must never both mint a Partial for one identity, so the open path
    /// holds this across its disk work. It is per run; a restart has no
    /// concurrent opens to lose.
    receive_lock: Arc<Mutex<()>>,
    /// The Progress Feed hub shared with the streaming download bodies (issue
    /// #117): the routes register one subscriber per Session and the bodies
    /// publish byte ticks and state changes.
    feed: feed::SharedFeed,
}

/// Creates the empty registry a Host holds from construction to drop.
pub(crate) fn new_registry() -> SharedRegistry {
    Arc::new(Mutex::new(registry::Registry::new()))
}

/// Creates the Progress Feed hub a Host holds from construction to drop (issue
/// #117).
pub(crate) fn new_feed() -> feed::SharedFeed {
    feed::new_feed()
}

/// Sets the feed's test-only coalescing and keepalive timings (issue #117). The
/// defaults are the contract's 250 ms / 15 s; the control face shortens them so
/// a seam-1 test observes byte ticks and keepalives quickly.
pub(crate) fn set_feed_timings(feed: &feed::SharedFeed, progress_ms: u64, keepalive_ms: u64) {
    feed.set_timings(progress_ms, keepalive_ms);
}

/// Whether a new Device needs Approval when no password is set (issue #77).
pub(crate) fn approval_required(state: &SharedRegistry) -> bool {
    registry::lock(state).approval_required()
}

/// Sets the Approval toggle on the shared registry. In-memory only.
pub(crate) fn set_approval_required(state: &SharedRegistry, required: bool) {
    registry::lock(state).set_approval_required(required);
}

/// The committed Settings the Run State owns (issue #100): cloned so the
/// control face mutates a candidate snapshot and commits it back.
pub(crate) fn settings(state: &SharedRegistry) -> Settings {
    registry::lock(state).settings()
}

/// Hands the Run State the Settings the control face just saved (issue #100).
/// Called only after a successful save, so a failed write never reaches here.
pub(crate) fn set_settings(state: &SharedRegistry, next: Settings) {
    registry::lock(state).set_settings(next);
}

/// The Run State's Receive Folder (issue #113): the explicitly chosen one, or,
/// while no choice is stored, `<first Shared Folder>\Received` — the one copy
/// of the rule, shared with `Host::receive_folder` on the control face.
pub(crate) fn receive_folder(state: &SharedRegistry) -> Option<PathBuf> {
    let settings = settings(state);
    if let Some(explicit) = &settings.receive_folder {
        return Some(explicit.clone());
    }
    settings
        .shared_folders
        .first()
        .map(|first| first.join(crate::settings::RECEIVE_SUBFOLDER))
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
/// The newly admitted Session replaces the Device's old one (§3, "Session
/// lifetime"), so any open stream of that Device — never the new Session's —
/// receives `session.ended` reason `replaced` and ends (issue #118).
///
/// Lock order: the Run State lock is always taken before the Companion App
/// Device store, never the reverse. Three sites nest them — `pair`,
/// `poll_pair` and this Approval path — and all obey that order.
/// `Host::assemble` and `Host::start` obey it too by copying the store
/// records out and releasing that guard before taking the Run State.
pub(crate) fn approve_pairing_request(
    state: &SharedRegistry,
    companion_devices: &SharedCompanionDevices,
    feed: &feed::SharedFeed,
    pairing_request_id: &str,
) -> Result<(), PairingActionError> {
    let (device_id, session_token) = registry::lock(state).approve_pairing_request(
        &mut companion_devices::lock(companion_devices),
        pairing_request_id,
        now_ms(),
    )?;
    feed.device_sessions_ended(&device_id, Some(&session_token), feed::REASON_REPLACED);
    Ok(())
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
///
/// The caller (`Host::stop`) then signals the Progress Feed with
/// `host_stopped`, so each open stream receives `session.ended` and closes
/// (issue #118).
pub(crate) fn clear_run(state: &SharedRegistry) {
    registry::lock(state).clear_run();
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

/// Cancels a running `host_to_device` Transfer from the control face (issue
/// #119): the registry moves the row to `cancelled` with reason
/// `cancelled_by_user`, and the streaming body — which re-checks its row and
/// counts its bytes under the same lock — stops at its next poll without
/// counting more. See [`crate::Host::cancel_transfer`] for the error cases.
///
/// The row's one final `transfer` event is published under the registry lock,
/// the same lock the streaming body publishes byte ticks under, so no `progress`
/// tick can follow the cancel (docs/host-api.md §8.3, issue #119). No tick is
/// published for the cancel itself: the row's byte count did not move, and the
/// contract asks for the final `transfer` event only.
pub(crate) fn cancel_transfer(
    state: &SharedRegistry,
    feed: &feed::SharedFeed,
    transfer_id: &str,
) -> Result<(), TransferActionError> {
    let mut registry = registry::lock(state);
    let record = registry.cancel_transfer(transfer_id)?;
    feed.transfer(&record);
    feed.finish(&record.transfer_id);
    Ok(())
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
/// On success the Device's open Progress Feed stream receives `session.ended`
/// with reason `revoked` and ends (issue #118, §3 "Revocation").
///
/// Disk-first, mirroring the Pairing path: the store is persisted BEFORE the
/// registry is mutated, so a failed save leaves the registry and the store
/// exactly as they were — the Device stays, the Session lives on, and the
/// token still admits. Re-seeding on Start can never resurrect a "revoked"
/// Device because a revoke is only reported after its deletion was saved.
pub(crate) fn revoke_device(
    state: &SharedRegistry,
    companion_devices: &SharedCompanionDevices,
    feed: &feed::SharedFeed,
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
    registry::lock(state).revoke_device(device_id)?;
    // The Session is gone: tell its open stream why it ended (issue #118).
    feed.device_sessions_ended(device_id, None, feed::REASON_REVOKED);
    Ok(())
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
    feed: feed::SharedFeed,
) -> HttpRouter {
    let state = NetworkState {
        registry,
        companion_devices,
        peer_address,
        receive_lock: Arc::new(Mutex::new(())),
        feed,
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
        .route("/api/transfers", get(transfers_listing))
        .route("/api/events", get(events))
        .route("/api/list/{root_id}", get(list))
        .route("/api/files/{root_id}", get(files))
        .route("/api/files/{root_id}/{*path}", get(files))
        .route("/api/receive", post(open_receive))
        .route("/api/receive/resume", get(receive_resume))
        .route(
            "/api/receive/{transfer_id}",
            get(receive_state).put(put_receive).delete(delete_receive),
        )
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

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let remote_ip = remote.ip().to_string();
    let source_addr = state.peer_address.peer_address(remote, user_agent);

    // One admission call decides the Pairing (issue #99): the §2 protocol
    // gate, the password or the Pairing Token with its failed-credential rate
    // limit, the hold for Approval, the Companion App store identity and the
    // one-time Device Token. The handler only reads the wire and maps the
    // typed outcome onto the contract's responses; one `now_ms` reading drives
    // the rate-limit check, the record and the token spend inside the call.
    let admission = admission::admit(
        &state.registry,
        &state.companion_devices,
        admission::AdmissionRequest {
            kind,
            protocol_version: request.protocol_version,
            password: request.password,
            pair_token: request.pair_token,
            device_name: request.device_name,
            model: request.model,
            user_agent: user_agent.to_string(),
            remote_addr: remote.to_string(),
            remote_ip,
            source_addr,
            now_ms: now_ms(),
        },
    )
    .await;
    match admission {
        admission::Admission::Admitted {
            device,
            session_token,
            device_token,
        } => {
            // One Session per Device (§3, "Session lifetime"): the new Session
            // replaces any old one, whose open stream — never the new
            // Session's — receives `session.ended` reason `replaced` and ends
            // (issue #118).
            state.feed.device_sessions_ended(
                &device.device_id,
                Some(&session_token),
                feed::REASON_REPLACED,
            );
            json_with_cookie(
                StatusCode::OK,
                &PairApproved {
                    status: "approved",
                    device,
                    device_token,
                },
                cookies::session_cookie(&session_token),
            )
        }
        admission::Admission::Held { pairing_request_id } => json(
            StatusCode::ACCEPTED,
            &PairPending {
                status: "pending_approval",
                pairing_request_id,
                poll_after_ms: 2000,
            },
        ),
        admission::Admission::RateLimited {
            retry_after_seconds,
        } => rate_limited(retry_after_seconds),
        admission::Admission::InvalidCredential => {
            invalid_credential("The password is wrong or missing.")
        }
        admission::Admission::InvalidPairToken => invalid_pair_token(),
        admission::Admission::MissingProtocolVersion => {
            invalid_request("The Companion App must send its protocol_version.")
        }
        admission::Admission::IncompatibleProtocol { sent } => incompatible_protocol(sent),
        admission::Admission::StoreError => {
            server_error("Pairing could not be recorded; try again.")
        }
    }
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

    match registry.poll_pairing_request(&pairing_request_id, now) {
        pairing::PollOutcome::Unknown => not_found("The pairing request id is unknown."),
        pairing::PollOutcome::Pending => {
            json(StatusCode::OK, &PairPollStatus { status: "pending" })
        }
        pairing::PollOutcome::Denied => json(StatusCode::OK, &PairPollStatus { status: "denied" }),
        pairing::PollOutcome::Expired => {
            json(StatusCode::OK, &PairPollStatus { status: "expired" })
        }
        pairing::PollOutcome::Approved(approved) => {
            let pairing::Approved {
                device,
                session_token: token,
                identity,
                cookie_pending,
                device_token_pending,
            } = approved;
            let is_companion = device.kind == ClientKind::Companion;
            if !cookie_pending {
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

            // The first approved poll of a Companion App request mints the
            // Device Token and persists its hash BEFORE anything is answered
            // (issue #93): a failed save means no token was minted, no hash
            // was stored, and the app pairs again — the Host never persists a
            // token the app was never shown, and never shows one it would
            // forget. A known Companion Device's identity is already in the
            // store, so its poll mints no token (§4.2's re-pair rule); a new
            // Device's identity is not, so its poll mints exactly one and
            // records it keyed by the Device created at the approval.
            //
            // The registry guard is held across the mint, the store persist
            // and the delivered mark (issue #98): dropping it between the poll
            // and the mark would let a second poll see the token as
            // undelivered and mint a second one. The mark happens only after
            // the persist succeeds. (The mint and the persist themselves are
            // the shared `mint_and_persist` over the locked store, issue #99;
            // the guard discipline is why the store is locked here, inside the
            // already-held registry guard — registry-before-store, and no
            // guard ever held across an `.await`.)
            //
            // Unlike the immediate path (issue #99's criterion 4 taken
            // literally), the Device and its Session were already created at
            // the approval: a failed store write here answers 500
            // `server_error` while that Device and its undelivered Session
            // token exist in the registry. Nothing is handed out — the poll
            // carries no cookie and no token, `mark_delivered` never runs, and
            // the next poll mints again — so the Device is never answered with
            // a credential, which is the rule this slice keeps.
            let device_token = if is_companion && device_token_pending {
                let known = companion_devices::lock(&state.companion_devices).find(&identity);
                match known {
                    // Known Device: no token on the approved poll.
                    Some(_) => None,
                    None => {
                        // Persist before returning (issue #92's rule, on the
                        // poll path): a failed write hands out nothing.
                        let persisted = mint_and_persist(
                            &mut companion_devices::lock(&state.companion_devices),
                            &device.device_id,
                            &identity,
                            &device.display_name,
                        );
                        match persisted {
                            Ok(device_token) => Some(device_token),
                            Err(error) => {
                                eprintln!("saving the Companion Device store failed: {error}");
                                return server_error("Pairing could not be recorded; try again.");
                            }
                        }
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
    }
}

/// The display name for the Device-to-be: the Companion App's reported name,
/// or the browser family and remote address for a Web Client
/// (docs/host-api.md §3, "Pairing"). Takes the wire's fields as their parts so
/// the admission module (issue #99) can share it without seeing `PairRequest`.
fn derive_display_name_parts(
    kind: ClientKind,
    device_name: Option<&str>,
    model: Option<&str>,
    user_agent: &str,
    remote_ip: &str,
) -> String {
    match kind {
        ClientKind::Companion => device_name
            .or(model)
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
/// the same string the Device's `display_name` then starts from. Takes the
/// wire's fields as their parts so the admission module (issue #99) can share
/// it without seeing `PairRequest`.
fn companion_identity_parts(
    device_name: Option<&str>,
    model: Option<&str>,
    user_agent: &str,
    remote_ip: &str,
) -> String {
    device_name
        .or(model)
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

/// How a request of `kind` falls short of the §2 protocol-version rule
/// (issue #91): a Companion App must send `protocol_version` and it must equal
/// `PROTOCOL_VERSION` exactly (the rule for v1 is an exact match; v1 fails
/// closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolProblem {
    /// The Companion App sent no `protocol_version`.
    Missing,
    /// The Companion App sent a version other than the Host's.
    Incompatible { sent: u32 },
}

/// The one §2 protocol-version comparison (issue #91): `None` when the request
/// may proceed, otherwise how it fell short. A Web Client sends no version and
/// is never gated.
///
/// The single copy of the rule, called by both routes that enforce it — the
/// session route's [`gate_protocol_version`] and the admission policy behind
/// `POST /api/pair` (issue #99) — so the two can never drift.
fn protocol_problem(kind: ClientKind, protocol_version: Option<u32>) -> Option<ProtocolProblem> {
    if kind != ClientKind::Companion {
        return None;
    }
    match protocol_version {
        None => Some(ProtocolProblem::Missing),
        Some(sent) if sent == PROTOCOL_VERSION => None,
        Some(sent) => Some(ProtocolProblem::Incompatible { sent }),
    }
}

/// The §2 protocol-version gate for a `companion` request (issue #91): a
/// missing version is 400 `invalid_request`; any other value is 426
/// `incompatible_protocol` with the exact §2 body. The rule itself lives in
/// [`protocol_problem`]; this only maps it to the contract's responses.
///
/// Runs before any credential check, so a wrong version never counts as a
/// failed credential (docs/host-api.md §2, §3). Both this route and
/// `POST /api/pair` enforce the rule through [`protocol_problem`], the single
/// copy; neither keeps its own.
fn gate_protocol_version(kind: ClientKind, protocol_version: Option<u32>) -> Result<(), Response> {
    match protocol_problem(kind, protocol_version) {
        None => Ok(()),
        Some(ProtocolProblem::Missing) => Err(invalid_request(
            "The Companion App must send its protocol_version.",
        )),
        Some(ProtocolProblem::Incompatible { sent }) => Err(incompatible_protocol(sent)),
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
            bytes: None,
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
///
/// The ended Session's open Progress Feed stream receives `session.ended` with
/// reason `left` and then closes (issue #118, docs/host-api.md §4.6).
async fn delete_session(State(state): State<NetworkState>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    let ended = registry::lock(&state.registry).end_session(&token);
    if !ended {
        return session_required();
    }
    state.feed.session_ended(&token, feed::REASON_LEFT);
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::SET_COOKIE, cookies::clear_cookie())
        .body(Body::empty())
        .expect("a static header set builds")
}

/// One item in the `GET /api/transfers` response (docs/host-api.md §8.1):
/// exactly the §8.1 Transfer object, with no `final_folder` (that field belongs
/// to the receive responses, not this route). Built from [`TransferRecord`].
#[derive(Serialize)]
pub(crate) struct TransferView {
    transfer_id: String,
    direction: &'static str,
    name: String,
    final_name: String,
    size: u64,
    bytes: u64,
    state: &'static str,
    reason: Option<&'static str>,
    device_id: String,
    folder_transfer_id: Option<String>,
    created_ms: u64,
}

impl TransferView {
    fn from_record(record: TransferRecord) -> Self {
        Self {
            transfer_id: record.transfer_id,
            direction: record.direction,
            name: record.name,
            final_name: record.final_name,
            size: record.size,
            bytes: record.bytes,
            state: record.state,
            reason: record.reason,
            device_id: record.device_id,
            folder_transfer_id: record.folder_transfer_id,
            created_ms: record.created_ms,
        }
    }
}

/// The `GET /api/transfers` response body (docs/host-api.md §8.2).
#[derive(Serialize)]
struct TransfersView {
    transfers: Vec<TransferView>,
}

/// Whether a Transfer row has left the listing and the feed (docs/host-api.md
/// §8.1): `done` and `cancelled` are terminal and leave as soon as their final
/// event has been sent, while every other state stays visible.
fn has_left_the_listing(state: &str) -> bool {
    matches!(state, "done" | "cancelled")
}

/// Serves `GET /api/transfers` (docs/host-api.md §8.2, issue #116): the live
/// Session's current Transfers, in creation order. A live Session is required,
/// using the same cookie and registry Session lookup as the other
/// authenticated routes; without one the route answers 401 `session_required`.
///
/// Only Transfers whose `device_id` is the Session's Device are visible. `done`
/// and `cancelled` are terminal and leave the listing (§8.1), so they are pruned
/// here while the registry keeps the row for the control face; `failed` stays
/// listed. The response carries `Cache-Control: no-store`.
async fn transfers_listing(State(state): State<NetworkState>, headers: HeaderMap) -> Response {
    let Some(device_id) = live_device_id(&state.registry, &headers) else {
        return session_required();
    };
    let transfers = registry::lock(&state.registry)
        .transfer_records()
        .into_iter()
        .filter(|record| record.device_id == device_id && !has_left_the_listing(record.state))
        .map(TransferView::from_record)
        .collect();
    json(StatusCode::OK, &TransfersView { transfers })
}

/// Serves `GET /api/events` (docs/host-api.md §4, §8.3; issue #117): the
/// Progress Feed for the Web Client.
///
/// A live Session is required; without one the route answers 401
/// `session_required` in the JSON error envelope. With one, the route answers
/// 200 `text/event-stream`, `Cache-Control: no-store`, and a stream that opens
/// with `retry: 3000` and exactly one `snapshot` event carrying the Session's
/// current non-terminal Transfers (the same visibility rule as `GET
/// /api/transfers`) and an empty `offers` array. Deltas follow: `transfer` on
/// every state change and coalesced `progress` byte ticks, with a `: keepalive`
/// comment on idle. Registering for the Session replaces any previous stream
/// (issue #117); there is no `Last-Event-ID` replay, so the snapshot is the
/// recovery path. When the Session ends, the stream receives one
/// `session.ended` with the reason and then closes (issue #118).
async fn events(State(state): State<NetworkState>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    // Resolve the Session's Device and register the stream before taking the
    // snapshot: an event published while the snapshot is built is queued behind
    // it, never lost. The registry guard is released before registering, so a
    // slow subscriber never stalls the control face.
    let device_id = {
        let registry = registry::lock(&state.registry);
        let Some(session) = registry.session(&token) else {
            return session_required();
        };
        session.device_id.clone()
    };
    let (receiver, keepalive, live) = state.feed.register(&token, &device_id);
    let snapshot: Vec<TransferView> = {
        let registry = registry::lock(&state.registry);
        registry
            .transfer_records()
            .into_iter()
            .filter(|record| record.device_id == device_id && !has_left_the_listing(record.state))
            .map(TransferView::from_record)
            .collect()
    };
    let body = axum::body::Body::from_stream(feed::stream(receiver, keepalive, &snapshot, live));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .expect("a static event-stream header set builds")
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
    // The check runs on the canonical path, so a link that aliases the store
    // under another name is refused as well (issue #113).
    if receive::is_inside_partials(&root, &resolved.path) {
        // The Host's own Partial store is never a client document (issue #113).
        return not_found("The folder was not found.");
    }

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

/// The parsed identity of a `GET /api/receive/resume` query
/// (docs/host-api.md §6.2), owned so it outlives the query string and can be
/// borrowed field-by-field into a [`receive::Identity`].
struct ResumeQuery {
    name: String,
    size: u64,
    modified_ms: u64,
    source_path: Option<String>,
    /// The normalized destination folder, `/`-joined; empty at the root.
    folder: String,
    /// Its validated segments.
    segments: Vec<String>,
}

/// The `GET /api/receive/resume` response: the matching Partial, or `null`
/// (docs/host-api.md §6.2). No match is not an error.
#[derive(Serialize)]
struct ResumeView {
    #[serde(rename = "match")]
    matched: Option<ResumeMatchView>,
}

/// One matched Partial in the resume query's response.
#[derive(Serialize)]
struct ResumeMatchView {
    transfer_id: String,
    bytes: u64,
    final_name: String,
}

/// The JSON body of `POST /api/receive` (docs/host-api.md §6.3). Only the
/// fields this slice reads are declared; unknown fields are ignored (§1).
#[derive(Deserialize)]
struct ReceiveRequest {
    name: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    modified_ms: Option<u64>,
    /// The Device-side source path, opaque and never canonicalized on the Host.
    #[serde(default)]
    source_path: Option<String>,
    /// The destination folder under the Receive Folder; absent or empty is its
    /// root.
    #[serde(default)]
    folder: Option<String>,
    /// The Host-issued binding (§6.3). Host-issued `transfer.send` is #70, so
    /// for now an unrecognised id is treated as absent.
    #[serde(default, rename = "transfer_id")]
    _transfer_id: Option<String>,
}

/// The `POST /api/receive` success body: the §8.1 Transfer object plus
/// `final_folder` and `poll_after_ms` (docs/host-api.md §6.3). `poll_after_ms`
/// is always `null` here: queueing is #12.
#[derive(Serialize)]
struct ReceiveTransferView {
    transfer_id: String,
    direction: &'static str,
    name: String,
    final_name: String,
    size: u64,
    bytes: u64,
    state: &'static str,
    reason: Option<&'static str>,
    device_id: String,
    folder_transfer_id: Option<String>,
    created_ms: u64,
    final_folder: String,
    poll_after_ms: Option<u32>,
}

/// Serves `GET /api/receive/resume` (docs/host-api.md §6.2, issue #113): the
/// byte query for a Device→Host Transfer. A live Session is required; all
/// parameters are optional except `name`, `size` and `modified_ms`. A `folder`
/// that escapes the Receive Folder is 403 `outside_root` and bad segments are
/// 400 `invalid_path`; no matching Partial is `{"match":null}`, not an error.
async fn receive_resume(
    State(state): State<NetworkState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(device_id) = live_device_id(&state.registry, &headers) else {
        return session_required();
    };
    let parsed = match parse_resume_query(query.as_deref()) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if !receive::valid_name(&parsed.name) {
        return invalid_request("The name must be a single plain file name.");
    }
    let Some(root) = receive_folder(&state.registry) else {
        return json(StatusCode::OK, &ResumeView { matched: None });
    };

    let identity = receive::Identity {
        device_id: &device_id,
        name: &parsed.name,
        source_path: parsed.source_path.as_deref(),
        size: parsed.size,
        modified_ms: parsed.modified_ms,
        folder: &parsed.folder,
    };
    let _guard = receive_guard(&state);
    match receive::find(&root, &parsed.segments, &identity) {
        Ok(found) => json(
            StatusCode::OK,
            &ResumeView {
                matched: found.map(|found| ResumeMatchView {
                    transfer_id: found.transfer_id,
                    bytes: found.bytes,
                    final_name: found.final_name,
                }),
            },
        ),
        Err(receive::ReceiveError::InvalidPath) => invalid_path(),
        Err(receive::ReceiveError::OutsideRoot) => outside_root(),
        Err(receive::ReceiveError::Storage) => storage_full(),
    }
}

/// Serves `POST /api/receive` (docs/host-api.md §6.3, issue #113): opens a
/// fresh Transfer or resumes the matching Partial. A fresh Transfer is 201; a
/// resume is 200. Both carry the §8.1 object plus `final_folder` and
/// `poll_after_ms`. The destination folder is created when missing, every path
/// is canonicalized and refused outside the Receive Folder, and an existing
/// file is never overwritten — the response reports the assigned `final_name`.
async fn open_receive(
    State(state): State<NetworkState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(device_id) = live_device_id(&state.registry, &headers) else {
        return session_required();
    };
    let body = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_else(|_| Bytes::new());
    let request: ReceiveRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return invalid_request("The body must be a JSON receive request."),
    };
    if !receive::valid_name(&request.name) {
        return invalid_request("The name must be a single plain file name.");
    }
    let (Some(size), Some(modified_ms)) = (request.size, request.modified_ms) else {
        return invalid_request("The body must carry size and modified_ms.");
    };
    // The body's `folder` is plain JSON, already decoded, so the only failure
    // [`path_safety::parse_decoded`] reports is a bad segment: 400
    // `invalid_path` (docs/host-api.md §6.3).
    let segments = match path_safety::parse_decoded(request.folder.as_deref().unwrap_or("")) {
        Ok(segments) => segments,
        Err(_) => return invalid_path(),
    };
    let folder = segments.join("/");

    let Some(root) = receive_folder(&state.registry) else {
        return storage_full();
    };

    let identity = receive::Identity {
        device_id: &device_id,
        name: &request.name,
        source_path: request.source_path.as_deref(),
        size,
        modified_ms,
        folder: &folder,
    };
    // Serialize the scan-and-create so two concurrent requests cannot both
    // mint a Partial for one identity (issue #113).
    let _guard = receive_guard(&state);
    let opened = match receive::open(&root, &segments, &identity, now_ms()) {
        Ok(opened) => opened,
        Err(receive::ReceiveError::InvalidPath) => return invalid_path(),
        Err(receive::ReceiveError::OutsideRoot) => return outside_root(),
        Err(receive::ReceiveError::Storage) => return storage_full(),
    };

    // Opening or resuming puts the row in the registry, so the control face's
    // transfers list it (issue #113).
    registry::lock(&state.registry).open_receive_transfer(&registry::ReceiveStart {
        transfer_id: &opened.transfer_id,
        device_id: &device_id,
        name: &opened.name,
        final_name: &opened.final_name,
        final_folder: &opened.folder,
        size,
        bytes: opened.bytes,
        modified_ms,
        created_ms: opened.created_ms,
    });

    let status = if opened.fresh {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    json(
        status,
        &ReceiveTransferView {
            transfer_id: opened.transfer_id,
            direction: "device_to_host",
            name: opened.name,
            final_name: opened.final_name,
            size,
            bytes: opened.bytes,
            state: "running",
            reason: None,
            device_id,
            folder_transfer_id: None,
            created_ms: opened.created_ms,
            final_folder: opened.folder,
            poll_after_ms: None,
        },
    )
}

/// The live Session's `device_id` for `token`, or `None` (401
/// `session_required`). The registry guard is released before the caller does
/// its disk work.
fn live_device_id(registry: &SharedRegistry, headers: &HeaderMap) -> Option<String> {
    let token = cookies::session_token(headers)?;
    let registry = registry::lock(registry);
    registry
        .session(&token)
        .map(|session| session.device_id.clone())
}

/// The §8.1 Transfer object plus `final_folder`, as `PUT` and `GET
/// /api/receive/{transfer_id}` answer it (docs/host-api.md §6.4–§6.5). Unlike
/// the `POST /api/receive` body there is no `poll_after_ms`: queueing is #12.
#[derive(Serialize)]
struct ReceiveStateView {
    transfer_id: String,
    direction: &'static str,
    name: String,
    final_name: String,
    size: u64,
    bytes: u64,
    state: &'static str,
    reason: Option<&'static str>,
    device_id: String,
    folder_transfer_id: Option<String>,
    created_ms: u64,
    final_folder: String,
}

impl ReceiveStateView {
    /// Builds the view from a row's record, which already mirrors the sidecar.
    fn from_record(record: &TransferRecord) -> Self {
        Self {
            transfer_id: record.transfer_id.clone(),
            direction: record.direction,
            name: record.name.clone(),
            final_name: record.final_name.clone(),
            size: record.size,
            bytes: record.bytes,
            state: record.state,
            reason: record.reason,
            device_id: record.device_id.clone(),
            folder_transfer_id: record.folder_transfer_id.clone(),
            created_ms: record.created_ms,
            final_folder: record.final_folder.clone(),
        }
    }
}

/// Serves `GET /api/receive/{transfer_id}` (docs/host-api.md §6.5, issue #114):
/// the held-byte query for a live Device→Host Transfer. A live Session is
/// required and only the Session's Device's Transfer is reported — another
/// Device's id, an unknown one, or a Transfer renamed into place or removed is
/// 404 `not_found`, never 403, so ids never leak.
async fn receive_state(
    State(state): State<NetworkState>,
    Path(transfer_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(device_id) = live_device_id(&state.registry, &headers) else {
        return session_required();
    };
    let record = registry::lock(&state.registry).transfer_record(&transfer_id);
    let Some(record) = record
        .filter(|record| record.direction == "device_to_host" && record.device_id == device_id)
    else {
        return not_found("The Transfer was not found.");
    };
    // A live row is `running` or `paused`; a renamed-into-place or removed one
    // is terminal and leaves the query.
    if !matches!(record.state, "running" | "paused") {
        return not_found("The Transfer was not found.");
    }
    json(StatusCode::OK, &ReceiveStateView::from_record(&record))
}

/// The `X-Transfer-Offset` header of a PUT (docs/host-api.md §6.4): the byte
/// offset the client resumes at. Missing or non-numeric is `None`, which the
/// caller answers 400 `invalid_request`.
fn transfer_offset(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("x-transfer-offset")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// The `Content-Length` header of a PUT, when the client declared one. A
/// chunked body carries none, so nothing can be pre-checked.
fn declared_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Pauses a Device→Host Transfer whose PUT ended early (issue #114): a client
/// that disconnects, or a request body that ends before the declared size.
///
/// The download path's [`TransferBody`] pauses in its `Drop` for the same
/// reason: when the connection dies, the handler future is dropped at its next
/// `await`, so anything not settled by then must settle in a guard. The guard
/// is armed for the duration of the body read and disarmed once the row is
/// settled (`done`) or intentionally answered without ending the body, so the
/// `Drop` only ever pauses a still-`running` row — the same no-op-on-anything-
/// but-`running` rule [`Registry::pause_transfer`] already keeps.
struct PauseOnDrop {
    registry: SharedRegistry,
    transfer_id: String,
    armed: bool,
}

impl PauseOnDrop {
    /// Stops the guard from pausing on drop.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PauseOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Unlike [`TransferBody::Drop`], the paused row is not announced on the
        // Progress Feed yet: this guard holds no feed handle. Deferred with
        // issue #54, which builds the receive side of the feed.
        registry::lock(&self.registry).pause_transfer(&self.transfer_id, "device_offline");
    }
}

/// Serves `PUT /api/receive/{transfer_id}` (docs/host-api.md §6.4, issue #114):
/// the Device's raw bytes stream into the Partial the Transfer opened, at the
/// offset the `X-Transfer-Offset` header reports.
///
/// The receiver-reports-bytes rule: the offset must equal the bytes the Host
/// holds, or the PUT is refused with the true count and nothing is written.
/// Every chunk is written to the Partial and counted into the row and the
/// sidecar — persisted atomically per chunk, so a restart sees the bytes the
/// Host already holds. The final PUT (the one that reaches `size`) renames the
/// Partial into place and answers `done`; a body that ends early leaves the
/// row `paused` with `device_offline`, and a body that exceeds the declared
/// size is refused without ever finalizing.
async fn put_receive(
    State(state): State<NetworkState>,
    Path(transfer_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(device_id) = live_device_id(&state.registry, &headers) else {
        return session_required();
    };
    let row = registry::lock(&state.registry).transfer_record(&transfer_id);
    let Some(row) =
        row.filter(|row| row.direction == "device_to_host" && row.device_id == device_id)
    else {
        // An unknown id, another Device's id, or a row the restart dropped:
        // 404, never 403, so ids never leak.
        return not_found("The Transfer was not found.");
    };
    match row.state {
        "running" => {}
        "paused" | "queued" => return transfer_not_running(),
        "done" | "failed" | "cancelled" => return transfer_closed(),
        _ => return not_found("The Transfer was not found."),
    }
    let Some(offset) = transfer_offset(&headers) else {
        return invalid_request("The request must carry X-Transfer-Offset as an integer.");
    };

    let Some(root) = receive_folder(&state.registry) else {
        return storage_full();
    };
    // The Partial is the durable truth: open it (truncating it to the held
    // count) and compare the offset against the bytes it records. A vanished
    // Partial is an unknown Transfer.
    let mut writer = match receive::PartialWriter::open(&root, &transfer_id) {
        Ok(Some(writer)) => writer,
        Ok(None) => return not_found("The Transfer was not found."),
        Err(_) => return storage_full(),
    };
    if offset != writer.bytes() {
        return offset_mismatch(writer.bytes());
    }
    let size = writer.size();
    let mut held = writer.bytes();
    let remaining = size.saturating_sub(held);

    // A declared `Content-Length` greater than the remaining count is refused
    // before anything is written.
    let declared = declared_content_length(&headers);
    if declared.is_some_and(|length| length > remaining) {
        return payload_too_large();
    }

    // The guard is armed for the body read only: an early end pauses the row,
    // while every settled answer below disarms it first.
    let mut pause = PauseOnDrop {
        registry: state.registry.clone(),
        transfer_id: transfer_id.clone(),
        armed: true,
    };
    // The body streams in, never buffered whole: each chunk is written to the
    // Partial and counted into the row and the sidecar before the next is
    // pulled. This is the receive-side mirror of [`TransferBody::poll_next`],
    // reading the request instead of writing the response.
    let mut stream = Box::pin(body.into_data_stream());
    let mut received: u64 = 0;
    loop {
        let next = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await;
        let Some(chunk) = next else {
            break;
        };
        let Ok(chunk) = chunk else {
            // The connection died mid-body: the same early end as a disconnect.
            // The guard is still armed, so its `Drop` pauses the row.
            return invalid_request("The request body ended before its declared length.");
        };
        if chunk.is_empty() {
            continue;
        }
        received += chunk.len() as u64;

        // The chunk is written under the per-run Partial mutation lock
        // (issue #115): a `DELETE` either closed the Transfer before this
        // chunk — it is then refused unwritten, and the `PUT` stops — or
        // waits until the chunk is durable. No `await` inside the lock.
        let outcome: Result<(), Response> = {
            let _guard = receive_guard(&state);
            let running = registry::lock(&state.registry)
                .transfer_record(&transfer_id)
                .is_some_and(|row| row.state == "running");
            if !running {
                Err(transfer_closed())
            } else {
                let remaining = size.saturating_sub(held);
                if chunk.len() as u64 > remaining {
                    if remaining > 0 {
                        let fits = &chunk[..remaining as usize];
                        match writer.append(fits) {
                            Ok(bytes) => {
                                held = bytes;
                                registry::lock(&state.registry)
                                    .advance_receive_bytes(&transfer_id, held);
                            }
                            Err(_) => {
                                registry::lock(&state.registry)
                                    .fail_transfer(&transfer_id, "storage_full");
                                pause.disarm();
                                return storage_full();
                            }
                        }
                    }
                    Err(payload_too_large())
                } else {
                    match writer.append(&chunk) {
                        Ok(bytes) => {
                            held = bytes;
                            registry::lock(&state.registry)
                                .advance_receive_bytes(&transfer_id, held);
                            Ok(())
                        }
                        Err(_) => {
                            registry::lock(&state.registry)
                                .fail_transfer(&transfer_id, "storage_full");
                            Err(storage_full())
                        }
                    }
                }
            }
        };
        if let Err(response) = outcome {
            pause.disarm();
            return response;
        }
        if held == size {
            // The boundary is reached, but the body may carry more: a chunked
            // sender that lands exactly on `size` and then sends another chunk
            // must be refused, not finalized with its tail silently dropped
            // (issue #114). Poll once more — only bytes already arrived (or the
            // body's clean end) are visible, which is the same availability the
            // rest of this loop reads.
            let more = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await;
            match more {
                None => break,
                Some(Ok(chunk)) => {
                    if !chunk.is_empty() {
                        pause.disarm();
                        return payload_too_large();
                    }
                    // An empty chunk frames nothing; keep polling for the real
                    // next byte or the end.
                }
                Some(Err(_)) => {
                    // The connection died right at the boundary: the same
                    // early end as a disconnect. The guard is still armed, so
                    // its `Drop` pauses the row.
                    return invalid_request("The request body ended before its declared length.");
                }
            }
        }
    }

    // A body that arrived but fell short of what its own framing promised — a
    // declared `Content-Length` that never completed, or a read error — is the
    // early end (issue #114, docs/host-api.md §6.4): the client disconnects
    // mid-send. The Partial and its sidecar stay, the row is paused by the
    // guard's `Drop` on the way out, and the client resumes with `POST
    // /api/receive` and a new `PUT`. A body that ended cleanly short of `size`
    // is not an early end: the client may split a file into several sequential
    // PUTs, each answering 200 `running` at its new held count.
    if declared.is_some_and(|length| received < length) {
        return invalid_request("The request body ended before its declared length.");
    }
    if held < size {
        pause.disarm();
        let record = registry::lock(&state.registry).transfer_record(&transfer_id);
        let Some(record) = record else {
            return not_found("The Transfer was not found.");
        };
        // A `DELETE` that ran after the last chunk closed the Transfer: the
        // body is not answered as a live one (issue #115).
        if record.state != "running" {
            return transfer_closed();
        }
        return json(StatusCode::OK, &ReceiveStateView::from_record(&record));
    }

    // The final PUT: close the Partial and rename it into place under the
    // per-run Partial mutation lock, so a `POST` cannot open a second Partial
    // while this one finalizes, a finalize cannot race a resume (issue #113),
    // and a `DELETE` sees the settled row rather than a half-deleted Transfer
    // (issue #115). The row reaches `done` inside the same lock, so the route
    // never observes a finalized Partial beside a `running` row. No `await`
    // inside the lock. A destination that no longer resolves inside the Receive
    // Folder — swapped for a link since the `POST` — is refused with the
    // contract's receive-path errors (403 `outside_root`, 400 `invalid_path`),
    // never mapped onto `storage_full`, and the row fails so the Transfer never
    // finalizes outside the root (issue #114 review).
    let completed = {
        let _guard = receive_guard(&state);
        let final_name = match writer.finalize() {
            Ok(final_name) => final_name,
            Err(receive::ReceiveError::OutsideRoot) => {
                registry::lock(&state.registry).fail_transfer(&transfer_id, "permission_denied");
                return outside_root();
            }
            Err(receive::ReceiveError::InvalidPath) => {
                registry::lock(&state.registry).fail_transfer(&transfer_id, "permission_denied");
                return invalid_path();
            }
            Err(_) => {
                registry::lock(&state.registry).fail_transfer(&transfer_id, "storage_full");
                return storage_full();
            }
        };
        registry::lock(&state.registry).complete_receive_transfer(&transfer_id, &final_name)
    };
    pause.disarm();
    let Some(record) = completed else {
        // The row left `running` while the body streamed: nothing to answer.
        return not_found("The Transfer was not found.");
    };
    json(StatusCode::OK, &ReceiveStateView::from_record(&record))
}

/// Holds the per-run Receive Folder open lock (issue #113).
fn receive_guard(state: &NetworkState) -> std::sync::MutexGuard<'_, ()> {
    state
        .receive_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Serves `DELETE /api/receive/{transfer_id}` (docs/host-api.md §6.6, issue
/// #115): cancels the Device→Host Transfer and deletes its Partial and
/// sidecar from the Receive Folder, answering 204 with no body and
/// `Cache-Control: no-store`.
///
/// The `reason` is `cancelled_by_user` when absent and `source_changed` when
/// the Device reports one; anything else is 400 `invalid_request`. A `done`
/// Transfer answers 409 `transfer_closed` and keeps its finished file; a
/// `running`, `paused` or `failed` one is deleted, and a second `DELETE` — the
/// Partial and sidecar gone — is 404, as are an unknown id and another
/// Device's id.
///
/// The whole cancel runs under the per-run Partial mutation lock, so a
/// finalizing `PUT` either has not finalized yet (this route deletes the
/// Partial and the `PUT` then finds the row closed) or has (this route finds
/// the row `done` and answers 409): no stray sidecar, no half-deleted Partial.
async fn delete_receive(
    State(state): State<NetworkState>,
    Path(transfer_id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(device_id) = live_device_id(&state.registry, &headers) else {
        return session_required();
    };
    let source_changed = match parse_cancel_reason(query.as_deref()) {
        Ok(source_changed) => source_changed,
        Err(response) => return response,
    };
    let Some(root) = receive_folder(&state.registry) else {
        // No Receive Folder, no Partial to delete: the id is unknown.
        return not_found("The Transfer was not found.");
    };

    // The lock is held across the row read, the removal and the row mutation,
    // so no `PUT` can append or finalize in between (issue #115). No `await`
    // inside the lock.
    let _guard = receive_guard(&state);
    let row = registry::lock(&state.registry).transfer_record(&transfer_id);
    let Some(row) =
        row.filter(|row| row.direction == "device_to_host" && row.device_id == device_id)
    else {
        // An unknown id, another Device's id, or a row the restart dropped:
        // 404, never 403, so ids never leak.
        return not_found("The Transfer was not found.");
    };
    match row.state {
        "done" => return transfer_closed(),
        // A cancelled Transfer was already removed: its id is gone.
        "cancelled" => return not_found("The Transfer was not found."),
        "running" | "paused" | "failed" => {}
        _ => return not_found("The Transfer was not found."),
    }

    // The Partial and its sidecar go; a Partial whose file a crashed `PUT`
    // already left behind is still removed through its sidecar, and an id with
    // nothing left on disk is an already-removed one.
    let removed = match receive::cancel(&root, &transfer_id) {
        Ok(removed) => removed,
        Err(_) => return storage_full(),
    };
    if !removed {
        return not_found("The Transfer was not found.");
    }
    registry::lock(&state.registry).cancel_receive_transfer(&transfer_id, source_changed);

    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::empty())
        .expect("a static header set builds")
}

/// The `reason` of a `DELETE /api/receive/{transfer_id}` (docs/host-api.md
/// §6.6): absent is the default `cancelled_by_user` (`false`), and the one
/// other value the contract names is `source_changed` (`true`). Anything else,
/// an empty value included, is 400 `invalid_request`.
fn parse_cancel_reason(query: Option<&str>) -> Result<bool, Response> {
    let Some(query) = query else {
        return Ok(false);
    };
    let pairs = query_pairs(Some(query))
        .map_err(|_| invalid_request("The query string is not well-formed."))?;
    let Some(raw) = query_value(&pairs, "reason") else {
        return Ok(false);
    };
    let reason = path_safety::decode_percent(raw)
        .map_err(|_| invalid_request("The reason is not properly encoded."))?;
    match reason.as_str() {
        registry::REASON_CANCELLED_BY_USER => Ok(false),
        registry::REASON_SOURCE_CHANGED => Ok(true),
        _ => Err(invalid_request(
            "The reason must be cancelled_by_user or source_changed.",
        )),
    }
}

/// The raw query pairs as `(key, value)`, the key percent-decoded and the value
/// left encoded so each consumer decodes it the way it needs. Malformed
/// percent-encoding is [`PathError::InvalidPath`].
fn query_pairs(query: Option<&str>) -> Result<Vec<(String, String)>, PathError> {
    let Some(query) = query else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        pairs.push((path_safety::decode_percent(key)?, value.to_string()));
    }
    Ok(pairs)
}

/// The first raw value for `key`, if present.
fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(pair_key, _)| pair_key == key)
        .map(|(_, value)| value.as_str())
}

/// Parses the resume identity query (docs/host-api.md §6.2): `name`, `size` and
/// `modified_ms` required; `source_path` and `folder` optional. Bad
/// percent-encoding is 400 `invalid_path`; a missing or non-numeric required
/// field is 400 `invalid_request`.
fn parse_resume_query(query: Option<&str>) -> Result<ResumeQuery, Response> {
    let pairs = query_pairs(query).map_err(|_| invalid_path())?;
    let Some(raw_name) = query_value(&pairs, "name") else {
        return Err(invalid_request(
            "The query must carry name, size and modified_ms.",
        ));
    };
    let name = path_safety::decode_percent(raw_name).map_err(|_| invalid_path())?;
    let size = required_u64(&pairs, "size")?;
    let modified_ms = required_u64(&pairs, "modified_ms")?;
    let source_path = match query_value(&pairs, "source_path") {
        Some(raw) => Some(path_safety::decode_percent(raw).map_err(|_| invalid_path())?),
        None => None,
    };
    let folder_raw = query_value(&pairs, "folder").unwrap_or("");
    let segments = path_safety::parse(folder_raw).map_err(|_| invalid_path())?;
    let folder = segments.join("/");
    Ok(ResumeQuery {
        name,
        size,
        modified_ms,
        source_path,
        folder,
        segments,
    })
}

/// A required, non-negative integer query parameter.
fn required_u64(pairs: &[(String, String)], key: &str) -> Result<u64, Response> {
    let Some(raw) = query_value(pairs, key) else {
        return Err(invalid_request(
            "The query must carry name, size and modified_ms.",
        ));
    };
    raw.trim()
        .parse::<u64>()
        .map_err(|_| invalid_request("The query's size and modified_ms must be integers."))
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
    if receive::is_inside_partials(root, dir) {
        // The Host's own Partial store is not a client-visible folder (issue
        // #113).
        return Err(ReadEntriesError::NotAFolder);
    }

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
        let name = entry.file_name().to_string_lossy().into_owned();

        // Resolve every entry before reading its metadata, so the Host never
        // follows a link out of the root (docs/host-api.md §1). An entry that
        // resolves outside, a broken link, or an entry that vanishes mid-listing
        // is simply not listed. The Host's own Partial store is never a
        // client-visible entry either (issue #113): its canonical path decides,
        // so an alias of the store is hidden whichever name it carries.
        let Ok(canonical) = dunce::canonicalize(&path) else {
            continue;
        };
        if !canonical.starts_with(root) || receive::is_inside_partials(root, &canonical) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&canonical) else {
            continue;
        };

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
    // A request that lands inside the Host's Partial store is refused even when
    // the file exists: the store is Host state, not a client document (issue
    // #113). The canonical path is checked, so an alias of the store is refused
    // too.
    if receive::is_inside_partials(&root, &resolved.path) {
        return not_found("The file was not found.");
    }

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
    let transfer_id = {
        let mut registry = registry::lock(&state.registry);
        let transfer_id = registry.start_transfer(&registry::TransferStart {
            device_id: &device_id,
            root: &root,
            path: &resolved.normalized,
            name,
            size,
            modified_ms,
            start,
            resume,
            created_ms: now_ms(),
        });
        // Announce the `running` state on the Session's Progress Feed before
        // any byte tick (issue #117, docs/host-api.md §8.3).
        if let Some(record) = registry.transfer_record(&transfer_id) {
            state.feed.transfer(&record);
        }
        transfer_id
    };
    let body = Body::from_stream(TransferBody {
        file,
        source: resolved.path.clone(),
        registry: state.registry.clone(),
        feed: state.feed.clone(),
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
    /// The Progress Feed hub the body publishes byte ticks and state changes to
    /// (issue #117).
    feed: feed::SharedFeed,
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
        // A control-face cancel stops the response here: no further byte is
        // read or counted, and the body ends before its promised
        // `Content-Length`, the same observable as a `source_changed` abort
        // (issue #119, docs/host-api.md §9.3).
        if registry::lock(&this.registry).is_cancelled(&this.transfer_id) {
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
                this.settle("source_changed");
                return Poll::Ready(Some(Err(source_changed())));
            }
            Err(error) => {
                // The source vanished or became unreadable mid-response.
                this.settle("source_changed");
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
                    this.settle("source_changed");
                    return Poll::Ready(Some(Err(source_changed())));
                }
                this.remaining -= written as u64;
                let done = this.remaining == 0;
                // The byte count and its feed events are published under the
                // registry lock, the same lock a control-face cancel takes, so
                // a cancel can never be overtaken by a late `progress` tick:
                // once its final `transfer` event is out, the row's feed is
                // silent (issue #119).
                let mut registry = registry::lock(&this.registry);
                let Some(record) =
                    registry.advance_transfer(&this.transfer_id, written as u64, done)
                else {
                    // The row left `running` under this poll's read: the control
                    // face cancelled it (or a Stop cleared it). End the response
                    // before this chunk is written, so no further byte is
                    // counted or served (issue #119).
                    return Poll::Ready(None);
                };
                if done {
                    // The last tick always precedes the final `transfer`
                    // event (issue #117, docs/host-api.md §8.3).
                    settle(&this.feed, &record);
                } else {
                    this.feed.progress(
                        &record.device_id,
                        &record.transfer_id,
                        record.bytes,
                        record.size,
                        false,
                    );
                }
                drop(registry);
                Poll::Ready(Some(Ok(Bytes::from(std::mem::take(&mut this.buf)))))
            }
            Poll::Ready(Err(error)) => {
                // A read error means the source is no longer what the response
                // promised: fail the row with the closest contract reason
                // (docs/host-api.md §8.1) and surface the error.
                this.settle("source_changed");
                Poll::Ready(Some(Err(error)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl TransferBody {
    /// Fails this Transfer with `reason` (issue #88) and, if the row actually
    /// changed, publishes its final `progress` tick and its `transfer` event on
    /// the Progress Feed (issue #117).
    fn settle(&self, reason: &'static str) {
        let record = registry::lock(&self.registry).fail_transfer(&self.transfer_id, reason);
        if let Some(record) = record {
            settle(&self.feed, &record);
        }
    }
}

/// Publishes a settled Transfer's last `progress` tick and its final `transfer`
/// event, then forgets its coalescing clock (issue #117, docs/host-api.md §8.3).
fn settle(feed: &feed::SharedFeed, record: &TransferRecord) {
    feed.progress(
        &record.device_id,
        &record.transfer_id,
        record.bytes,
        record.size,
        true,
    );
    feed.transfer(record);
    feed.finish(&record.transfer_id);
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
        // already `done`, a failed row keeps its reason, a cancelled row stays
        // `cancelled` (only a `running` row ever pauses, so this pause can never
        // overwrite a control-face cancel, issue #119), and a row cleared by a
        // Stop is gone — all no-ops here. A row that did pause is announced on
        // the Progress Feed (issue #117).
        let record =
            registry::lock(&self.registry).pause_transfer(&self.transfer_id, "device_offline");
        if let Some(record) = record {
            settle(&self.feed, &record);
        }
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
            // The new Session replaces the Device's old one (§3, "Session
            // lifetime"): its stream, never the new one's, is ended with
            // reason `replaced` (issue #118).
            state.feed.device_sessions_ended(
                &device.device_id,
                Some(&token),
                feed::REASON_REPLACED,
            );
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
    state
        .feed
        .device_sessions_ended(&device.device_id, Some(&token), feed::REASON_REPLACED);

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
const OFFSET_MISMATCH: &str = "offset_mismatch";
const TRANSFER_NOT_RUNNING: &str = "transfer_not_running";
const TRANSFER_CLOSED: &str = "transfer_closed";
const PAYLOAD_TOO_LARGE: &str = "payload_too_large";
const RANGE_NOT_SATISFIABLE: &str = "range_not_satisfiable";
const RATE_LIMITED: &str = "rate_limited";
const INCOMPATIBLE_PROTOCOL: &str = "incompatible_protocol";
const SERVER_ERROR: &str = "server_error";
const STORAGE_FULL: &str = "storage_full";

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

/// A 507 `storage_full` error in the contract's error envelope (issue #113,
/// docs/host-api.md §6.3): the Host could not write — the Receive Folder, a
/// destination folder, the Partial file or its sidecar.
fn storage_full() -> Response {
    error(
        StatusCode::INSUFFICIENT_STORAGE,
        STORAGE_FULL,
        "The Host could not write the file.",
    )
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
            bytes: None,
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
            bytes: None,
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

/// A 409 `offset_mismatch` error in the contract's error envelope (issue #114,
/// docs/host-api.md §6.4): a PUT started at a different byte count than the
/// Host holds. The error body carries the Host's true `bytes`, the one place
/// the envelope adds this field.
fn offset_mismatch(bytes: u64) -> Response {
    let body = serde_json::to_vec(&ErrorEnvelope {
        error: ApiError {
            code: OFFSET_MISMATCH,
            message: format!("The Host holds {bytes} bytes; the PUT started elsewhere."),
            retry_after_seconds: None,
            host_protocol_version: None,
            supported_protocol_versions: None,
            bytes: Some(bytes),
        },
    })
    .expect("an API response serializes");
    Response::builder()
        .status(StatusCode::CONFLICT)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("a static header set builds")
}

/// A 409 `transfer_not_running` error in the contract's error envelope (issue
/// #114, docs/host-api.md §6.4): a PUT to a queued or paused Transfer.
fn transfer_not_running() -> Response {
    error(
        StatusCode::CONFLICT,
        TRANSFER_NOT_RUNNING,
        "The Transfer is not running; resume it with POST /api/receive first.",
    )
}

/// A 409 `transfer_closed` error in the contract's error envelope (issue #114,
/// docs/host-api.md §6.4): a PUT to a finished, failed or cancelled Transfer.
fn transfer_closed() -> Response {
    error(
        StatusCode::CONFLICT,
        TRANSFER_CLOSED,
        "The Transfer is closed.",
    )
}

/// A 413 `payload_too_large` error in the contract's error envelope (issue
/// #114, docs/host-api.md §6.4): the body exceeds the declared size.
fn payload_too_large() -> Response {
    error(
        StatusCode::PAYLOAD_TOO_LARGE,
        PAYLOAD_TOO_LARGE,
        "The body exceeds the declared size.",
    )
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
    /// Present only on `offset_mismatch` (issue #114, docs/host-api.md §6.4):
    /// the true byte count the Host holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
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
                bytes: None,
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
