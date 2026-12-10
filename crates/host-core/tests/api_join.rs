//! Seam 1: the JSON API's hosting, Pairing, Session and Approval behavior
//! (issue #77), driven in-process through cookie-jar HTTP clients and the
//! control face. Assertions are on status codes, headers and JSON bodies, never
//! on the Host's internals.

mod harness;

use harness::TestHost;
use reqwest::header::{CACHE_CONTROL, SET_COOKIE};
use reqwest::StatusCode;
use serde_json::Value;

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

/// Pairs a Web Client and returns the response.
async fn pair(host: &TestHost, client: &reqwest::Client) -> reqwest::Response {
    client
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host")
}

#[tokio::test]
async fn host_info_reports_protocol_and_the_approval_toggle() {
    let mut host = TestHost::new();
    let url = host.start().await;

    assert!(
        host.approval_required(),
        "Approval is on by default on the control face"
    );

    let response = host
        .client()
        .get(format!("{url}/api/host"))
        .send()
        .await
        .expect("GET /api/host reaches the Host");
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "GET /api/host carries Cache-Control: no-store"
    );
    let info = body_json(response).await;
    assert_eq!(info["protocol_version"], 1, "the protocol version is 1");
    assert_eq!(info["password_required"], false, "no password is set");
    assert_eq!(info["approval_required"], true, "Approval is on by default");
    assert!(
        info["host_name"]
            .as_str()
            .is_some_and(|name| !name.is_empty()),
        "the Host reports its machine name, got: {info}"
    );

    host.set_approval_required(false);
    assert!(
        !host.approval_required(),
        "the control face reports the flip"
    );

    let response = host
        .client()
        .get(format!("{url}/api/host"))
        .send()
        .await
        .expect("GET /api/host reaches the Host after the toggle");
    assert_eq!(response.status(), 200);
    let info = body_json(response).await;
    assert_eq!(
        info["approval_required"], false,
        "the network face follows the control face's toggle"
    );

    host.stop().await;
}
#[tokio::test]
async fn pair_with_approval_off_admits_a_web_client_and_sets_the_session_cookie() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let response = pair(&host, host.client()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "the pair response carries Cache-Control: no-store"
    );

    let cookie = set_cookie(&response).expect("an approved pair sets the session cookie");
    let (name, attributes) = cookie
        .split_once("; ")
        .expect("the cookie is name=value plus attributes");
    assert_eq!(
        name.split_once('=').map(|(n, v)| (n, v.len())),
        Some(("host_session", 64)),
        "the cookie is host_session=<64 hex chars for 256 bits>, got: {cookie}"
    );
    assert_eq!(
        attributes, "Path=/; HttpOnly; SameSite=Lax",
        "the cookie carries exactly the contract's attributes, got: {cookie}"
    );

    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "the pair is admitted: {body}");
    assert_eq!(body["device"]["kind"], "web", "a Web Client Device: {body}");
    assert!(
        body["device"]["device_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the Device has an id, got: {body}"
    );
    assert_eq!(
        body["device"]["display_name"], "Chrome on 127.0.0.1",
        "the display name comes from the browser family and the remote address: {body}"
    );
    assert!(
        body.get("device_token").is_none(),
        "a Web Client gets no device_token: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn pair_with_approval_on_returns_the_pending_shape_without_a_cookie() {
    let mut host = TestHost::new();
    host.start().await;

    let response = pair(&host, host.client()).await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "Approval is on, so the pair is held"
    );
    assert!(
        set_cookie(&response).is_none(),
        "a pending pair sets no cookie"
    );

    let body = body_json(response).await;
    assert_eq!(
        body["status"], "pending_approval",
        "held for Approval: {body}"
    );
    assert!(
        body["pairing_request_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the pending shape carries a pairing_request_id, got: {body}"
    );
    assert_eq!(
        body["poll_after_ms"], 2000,
        "the poll cadence is fixed: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn pair_rejects_a_malformed_body_in_the_error_envelope() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_approval_required(false);

    let not_json = host
        .client()
        .post(format!("{url}/api/pair"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body("this is not json")
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(not_json.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        not_json
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let body = body_json(not_json).await;
    assert_eq!(
        body["error"]["code"], "invalid_request",
        "the code is stable: {body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "the message is English text for a person, got: {body}"
    );

    let unknown_client = host
        .client()
        .post(format!("{url}/api/pair"))
        .json(&serde_json::json!({ "client": "desktop" }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(unknown_client.status(), StatusCode::BAD_REQUEST);
    let body = body_json(unknown_client).await;
    assert_eq!(
        body["error"]["code"], "invalid_request",
        "a bad client: {body}"
    );

    let missing_client = host
        .client()
        .post(format!("{url}/api/pair"))
        .json(&serde_json::json!({ "protocol_version": 1 }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(missing_client.status(), StatusCode::BAD_REQUEST);
    let body = body_json(missing_client).await;
    assert_eq!(
        body["error"]["code"], "invalid_request",
        "a missing client: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn session_names_the_paired_device_and_requires_a_live_cookie() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_approval_required(false);

    let paired = body_json(pair(&host, host.client()).await).await;
    let device = paired["device"].clone();

    let response = host
        .client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the live cookie admits the Session"
    );
    let session = body_json(response).await;
    assert!(
        session["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the Session has an id, got: {session}"
    );
    assert_eq!(
        session["device"], device,
        "the Session names the paired Device"
    );
    assert_eq!(session["kind"], "web", "a Web Client Session: {session}");
    assert_eq!(
        session["host_protocol_version"], 1,
        "the Session reports the version"
    );

    let response = host
        .second_client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "no cookie, no Session: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn delete_session_ends_the_session_and_clears_the_cookie() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;

    let response = host
        .client()
        .delete(format!("{url}/api/session"))
        .send()
        .await
        .expect("DELETE /api/session reaches the Host");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let response = host
        .client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "the ended Session's cookie is unknown afterwards"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "the code is stable: {body}"
    );

    let response = host
        .client()
        .delete(format!("{url}/api/session"))
        .send()
        .await
        .expect("DELETE /api/session reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "deleting with no live Session is session_required"
    );

    host.stop().await;
}

#[tokio::test]
async fn two_clients_hold_two_distinct_sessions_at_once() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_approval_required(false);

    let first = body_json(pair(&host, host.client()).await).await;
    let second = body_json(pair(&host, host.second_client()).await).await;
    assert_ne!(
        first["device"]["device_id"], second["device"]["device_id"],
        "two clients are two Devices"
    );
    assert_eq!(first["device"]["display_name"], "Chrome on 127.0.0.1");
    assert_eq!(second["device"]["display_name"], "Firefox on 127.0.0.1");

    let first_session = body_json(
        host.client()
            .get(format!("{url}/api/session"))
            .send()
            .await
            .expect("the first client's Session is live"),
    )
    .await;
    let second_session = body_json(
        host.second_client()
            .get(format!("{url}/api/session"))
            .send()
            .await
            .expect("the second client's Session is live"),
    )
    .await;

    assert_eq!(
        first_session["device"]["device_id"], first["device"]["device_id"],
        "the first cookie names the first Device"
    );
    assert_eq!(
        second_session["device"]["device_id"], second["device"]["device_id"],
        "the second cookie names the second Device"
    );
    assert_ne!(
        first_session["session_id"], second_session["session_id"],
        "the two Sessions are distinct"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_cookie_from_before_a_stop_is_unknown_after_the_next_start() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;
    assert_eq!(
        host.client()
            .get(format!("{url}/api/session"))
            .send()
            .await
            .expect("the Session is live before Stop")
            .status(),
        StatusCode::OK
    );

    host.stop().await;
    let url = host.start().await;

    let response = host
        .client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the restarted Host");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "Stop ended every Session, so the old cookie is unknown: {body}"
    );

    host.stop().await;
}
