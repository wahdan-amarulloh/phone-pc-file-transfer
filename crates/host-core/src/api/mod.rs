//! The Host's network face: the JSON API routes of `docs/host-api.md` §1–§4
//! and the JSON error envelope of §1.
//!
//! The router is stateless per request; everything mutable lives in the shared
//! registry ([`SharedRegistry`]) the control face also holds, so the network
//! face and the window agree on the Approval toggle, the Devices and the
//! Sessions.

pub(crate) mod registry;

mod cookies;
mod user_agent;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::State;
use axum::http::header;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use serde::Deserialize;
use serde::Serialize;

use crate::{machine_name, HttpRouter, PROTOCOL_VERSION};

/// The registry shared by the network and control faces under a lock.
pub(crate) type SharedRegistry = Arc<Mutex<registry::Registry>>;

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

/// Ends every Session and drops every Device record (issue #77's Stop rule).
pub(crate) fn clear_run(state: &SharedRegistry) {
    registry::lock(state).clear_run();
}

/// The placeholder page served at `GET /` until the Web Client exists.
///
/// It is embedded in the binary so the Host never reads its own page from disk.
const PLACEHOLDER_PAGE: &str = concat!(
    "<!doctype html>\n",
    "<html lang=\"en\">\n",
    "  <head>\n",
    "    <meta charset=\"utf-8\">\n",
    "    <title>Phone-to-PC File Transfer</title>\n",
    "  </head>\n",
    "  <body>\n",
    "    <h1>Phone-to-PC File Transfer</h1>\n",
    "    <p>The Host is running. The Web Client arrives in a later milestone.</p>\n",
    "  </body>\n",
    "</html>\n",
);

/// Builds the network face's router over `state`.
pub(crate) fn router(state: SharedRegistry) -> HttpRouter {
    axum::Router::<SharedRegistry>::new()
        .route("/", get(placeholder_page))
        .route("/api/host", get(host_info))
        .route("/api/pair", post(pair))
        .route("/api/session", get(session).delete(delete_session))
        .with_state(state)
}

/// Serves the embedded placeholder page (see [`PLACEHOLDER_PAGE`]).
async fn placeholder_page() -> Response {
    response(
        StatusCode::OK,
        header::CONTENT_TYPE,
        "text/html; charset=utf-8",
        || Body::from(PLACEHOLDER_PAGE),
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
async fn host_info(State(state): State<SharedRegistry>) -> Response {
    let approval_required = approval_required(&state);
    let info = HostInfo {
        host_name: machine_name(),
        protocol_version: PROTOCOL_VERSION,
        password_required: false,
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
}

/// The immediate-success pair result of §4.2, without `device_token` (that is
/// the Companion App's, #64, and never appears for a Web Client).
#[derive(Serialize)]
struct PairApproved {
    status: &'static str,
    device: registry::Device,
}

/// The held pair result of §4.2. The request is not stored in this slice (#78);
/// the id is minted for the response shape only.
#[derive(Serialize)]
struct PairPending {
    status: &'static str,
    pairing_request_id: String,
    poll_after_ms: u32,
}

/// Serves `POST /api/pair`.
///
/// A malformed body or an unknown `client` is 400 `invalid_request`. A valid
/// pair is held (202 pending shape) while Approval is on, and admitted at once
/// (200 plus a Session cookie) while Approval is off.
async fn pair(
    State(state): State<SharedRegistry>,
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
    let kind = match request.client.as_str() {
        "web" => "web",
        "companion" => "companion",
        _ => return invalid_request("The client must be \"web\" or \"companion\"."),
    };

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let remote_ip = remote.ip().to_string();

    let mut registry = registry::lock(&state);
    if registry.approval_required() {
        drop(registry);
        let pending = PairPending {
            status: "pending_approval",
            pairing_request_id: mint_id("pair_", 8),
            poll_after_ms: 2000,
        };
        return json(StatusCode::ACCEPTED, &pending);
    }

    let display_name = match kind {
        "companion" => request
            .device_name
            .as_deref()
            .or(request.model.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| user_agent::display_name(user_agent, &remote_ip)),
        _ => user_agent::display_name(user_agent, &remote_ip),
    };
    let device = registry::Device {
        device_id: mint_id("dev_", 6),
        display_name,
        kind,
        remote_addr: remote.to_string(),
    };
    let session = registry::Session {
        session_id: mint_id("ses_", 8),
        device_id: device.device_id.clone(),
        kind,
    };
    let token = mint_id("", 32);
    let admitted = device.clone();
    registry.admit(device, token.clone(), session);
    drop(registry);

    json_with_cookie(
        StatusCode::OK,
        &PairApproved {
            status: "approved",
            device: admitted,
        },
        cookies::session_cookie(&token),
    )
}

/// The Session object of `GET /api/session` (docs/host-api.md §4.5).
#[derive(Serialize)]
struct SessionView {
    session_id: String,
    device: registry::Device,
    kind: &'static str,
    host_protocol_version: u32,
}

/// Serves `GET /api/session`: the Session named by the live cookie, or 401.
async fn session(State(state): State<SharedRegistry>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    let registry = registry::lock(&state);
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
async fn delete_session(State(state): State<SharedRegistry>, headers: HeaderMap) -> Response {
    let Some(token) = cookies::session_token(&headers) else {
        return session_required();
    };
    let ended = registry::lock(&state).end_session(&token);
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

/// The stable error codes this slice's routes use (docs/host-api.md §1).
const INVALID_REQUEST: &str = "invalid_request";
const SESSION_REQUIRED: &str = "session_required";

/// A 400 `invalid_request` error in the contract's error envelope.
fn invalid_request(message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, INVALID_REQUEST, message)
}

/// A 401 `session_required` error in the contract's error envelope.
fn session_required() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        SESSION_REQUIRED,
        "A live Session is required.",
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
}

/// Builds an error response in the envelope, with `Cache-Control: no-store`.
fn error(status: StatusCode, code: &'static str, message: &str) -> Response {
    json(
        status,
        &ErrorEnvelope {
            error: ApiError {
                code,
                message: message.to_string(),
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
