//! Seam 1: the §2 protocol-version gate on the two routes the Companion App
//! calls (issue #91), driven in-process through cookie-jar HTTP clients and the
//! control face. `docs/host-api.md` §2 is the oracle: with `client`
//! `"companion"`, `protocol_version` is required on `POST /api/pair` and
//! `POST /api/session`, must equal the Host's version (an exact match in v1),
//! and the gate runs before any credential check so a wrong version never
//! counts as a failed credential. A Web Client's version, present or not, is
//! ignored. Assertions are on status codes, headers and JSON bodies — never on
//! the Host's internals.

mod harness;

use harness::TestHost;
use host_core::PROTOCOL_VERSION;
use reqwest::header::{CACHE_CONTROL, SET_COOKIE};
use reqwest::StatusCode;
use serde_json::{json, Value};

/// Reads the JSON body of a response, failing with the text on a bad payload.
async fn body_json(response: reqwest::Response) -> Value {
    response
        .json()
        .await
        .expect("the response body is JSON (docs/host-api.md)")
}

/// The `Set-Cookie` header value of a response, if any.
fn set_cookie(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// POSTs a Pairing request with `body` and returns the response.
async fn pair(host: &TestHost, client: &reqwest::Client, body: Value) -> reqwest::Response {
    client
        .post(format!("{}/api/pair", host.url()))
        .json(&body)
        .send()
        .await
        .expect("POST /api/pair reaches the Host")
}

/// POSTs a session request with `body` and returns the response.
async fn sign_in(host: &TestHost, client: &reqwest::Client, body: Value) -> reqwest::Response {
    client
        .post(format!("{}/api/session", host.url()))
        .json(&body)
        .send()
        .await
        .expect("POST /api/session reaches the Host")
}

/// The §2 426 fixture for a Companion App that sent `sent`: the error object is
/// exactly this, no more and no less (docs/host-api.md §2).
async fn assert_incompatible_protocol(response: reqwest::Response, sent: u32) {
    assert_eq!(
        response.status(),
        StatusCode::UPGRADE_REQUIRED,
        "a version mismatch is 426 (docs/host-api.md §2)"
    );
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "the 426 carries Cache-Control: no-store"
    );
    let body = body_json(response).await;
    let expected = json!({
        "error": {
            "code": "incompatible_protocol",
            "message": format!(
                "This Host uses protocol {PROTOCOL_VERSION}; the Companion App sent {sent}. \
                 Update the Host or the app."
            ),
            "host_protocol_version": PROTOCOL_VERSION,
            "supported_protocol_versions": [PROTOCOL_VERSION],
        }
    });
    assert_eq!(
        body, expected,
        "the 426 body is the exact §2 fixture: {body}"
    );
}

/// Asserts a 400 `invalid_request` whose envelope omits the §2 fields, as the
/// contract requires on every other error (docs/host-api.md §1).
async fn assert_invalid_request_without_protocol_fields(response: reqwest::Response) {
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "a missing protocol_version is 400"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "invalid_request",
        "the code is stable (docs/host-api.md §1): {body}"
    );
    assert!(
        body["error"].get("host_protocol_version").is_none(),
        "the §2 fields stay omitted on every other error: {body}"
    );
    assert!(
        body["error"].get("supported_protocol_versions").is_none(),
        "the §2 fields stay omitted on every other error: {body}"
    );
}

#[tokio::test]
async fn companion_pair_with_a_wrong_version_answers_426_with_the_exact_body() {
    let mut host = TestHost::new();
    host.start().await;

    let response = pair(
        &host,
        host.client(),
        json!({ "client": "companion", "protocol_version": 2 }),
    )
    .await;
    assert_incompatible_protocol(response, 2).await;

    // The refused request never reached Pairing: nothing is held for Approval.
    assert!(
        host.pending_pairing_requests().is_empty(),
        "a version-refused pair is not held for Approval"
    );

    host.stop().await;
}

#[tokio::test]
async fn companion_pair_without_a_version_answers_400_invalid_request() {
    let mut host = TestHost::new();
    host.start().await;

    let response = pair(&host, host.client(), json!({ "client": "companion" })).await;
    assert_invalid_request_without_protocol_fields(response).await;

    // The refused request never reached Pairing, even with Approval on.
    assert!(
        host.pending_pairing_requests().is_empty(),
        "a version-refused pair is not held for Approval"
    );

    host.stop().await;
}

#[tokio::test]
async fn companion_session_with_a_wrong_version_answers_426_with_the_exact_body() {
    let mut host = TestHost::new();
    host.start().await;

    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "companion", "protocol_version": 2 }),
    )
    .await;
    assert_incompatible_protocol(response, 2).await;

    host.stop().await;
}

#[tokio::test]
async fn companion_session_without_a_version_answers_400_invalid_request() {
    let mut host = TestHost::new();
    host.start().await;

    let response = sign_in(&host, host.client(), json!({ "client": "companion" })).await;
    assert_invalid_request_without_protocol_fields(response).await;

    host.stop().await;
}

/// The password the gate test sets: long enough to be a real password.
const PASSWORD: &str = "correct horse battery staple";

#[tokio::test]
async fn the_session_gate_runs_before_any_credential_check() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");

    // A wrong version answers 426 even with a password set, and repeated
    // wrong-version attempts never count as failed credentials: the rate
    // limit's 5-failures threshold (docs/host-api.md §3) is not reached.
    for _ in 0..6 {
        let response = sign_in(
            &host,
            host.client(),
            json!({ "client": "companion", "protocol_version": 2 }),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UPGRADE_REQUIRED,
            "the gate runs before the credential check"
        );
    }
    let response = sign_in(&host, host.client(), json!({ "client": "companion" })).await;
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "a missing version is still 400, not a credential check"
    );

    // The correct password still admits on the first try: no failure was
    // recorded, so no block is in force.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "wrong versions never counted as failed credentials"
    );

    host.stop().await;
}

#[tokio::test]
async fn companion_pair_with_version_1_keeps_todays_shape_while_approval_is_on() {
    let mut host = TestHost::new();
    host.start().await;
    assert!(
        host.approval_required(),
        "Approval is on by default on the control face"
    );

    let response = pair(
        &host,
        host.client(),
        json!({ "client": "companion", "protocol_version": 1 }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED, "the pair is held");
    assert!(
        set_cookie(&response).is_none(),
        "a held pair sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "pending_approval", "{body}");
    assert_eq!(body["poll_after_ms"], 2000, "{body}");
    let pairing_request_id = body["pairing_request_id"]
        .as_str()
        .expect("the pending shape carries a pairing_request_id")
        .to_string();

    // The control face approves; the poll admits the Companion App Device.
    host.approve_pairing_request(&pairing_request_id)
        .expect("the approval succeeds");
    let poll = host
        .client()
        .get(format!("{}/api/pair/{}", host.url(), pairing_request_id))
        .send()
        .await
        .expect("GET /api/pair/{id} reaches the Host");
    assert_eq!(poll.status(), StatusCode::OK);
    let cookie = set_cookie(&poll).expect("the approved poll sets the session cookie");
    assert!(
        cookie.starts_with("host_session="),
        "the Session cookie: {cookie}"
    );
    let body = body_json(poll).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(
        body["device"]["kind"], "companion",
        "the Device is a Companion App Device: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn companion_pair_with_version_1_admits_at_once_while_approval_is_off() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let response = pair(
        &host,
        host.client(),
        json!({ "client": "companion", "protocol_version": 1 }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "admitted at once");
    let cookie = set_cookie(&response).expect("an approved pair sets the session cookie");
    assert!(
        cookie.starts_with("host_session="),
        "the Session cookie: {cookie}"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(
        body["device"]["kind"], "companion",
        "the Device is a Companion App Device: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_web_clients_protocol_version_is_ignored() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    // A Web Client that carries a version — even a wrong one — pairs exactly
    // as today: the Host serves it and always matches (docs/host-api.md §2).
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "protocol_version": 2 }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "the version is ignored");
    assert!(
        set_cookie(&response).is_some(),
        "the Web Client pair still sets the session cookie"
    );

    // The same on the sign-in route.
    let response = sign_in(
        &host,
        host.second_client(),
        json!({ "client": "web", "protocol_version": 2, "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "no password is set, so the ignored version leaves today's 401"
    );

    host.stop().await;
}
