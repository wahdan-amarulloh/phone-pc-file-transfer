//! Seam 1: the Approval-on Pairing lifecycle (issue #78), driven in-process
//! through cookie-jar HTTP clients and the control face. Assertions are on
//! status codes, headers and JSON bodies, never on the Host's internals.

mod harness;

use std::time::Duration;

use harness::TestHost;
use reqwest::header::SET_COOKIE;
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

/// POSTs a Web Client Pairing request and returns the response.
async fn pair(host: &TestHost, client: &reqwest::Client) -> reqwest::Response {
    client
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host")
}

/// Polls a Pairing request and returns the response.
async fn poll(
    host: &TestHost,
    client: &reqwest::Client,
    pairing_request_id: &str,
) -> reqwest::Response {
    client
        .get(format!("{}/api/pair/{}", host.url(), pairing_request_id))
        .send()
        .await
        .expect("GET /api/pair/{id} reaches the Host")
}

/// The `pairing_request_id` from a 202 pending response body.
async fn pending_request_id(response: reqwest::Response) -> String {
    let body = body_json(response).await;
    body["pairing_request_id"]
        .as_str()
        .expect("the pending shape carries a pairing_request_id")
        .to_string()
}

#[tokio::test]
async fn approval_on_pair_is_held_stored_and_listed_for_approval() {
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
        "a held pair sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["status"], "pending_approval",
        "the pair is held for Approval: {body}"
    );
    assert_eq!(
        body["poll_after_ms"], 2000,
        "the poll cadence is fixed: {body}"
    );
    let pairing_request_id = body["pairing_request_id"]
        .as_str()
        .expect("the pending shape carries a pairing_request_id")
        .to_string();
    assert!(!pairing_request_id.is_empty());

    // The control face lists the now-stored request, in arrival order and with
    // the browser, remote address and asked time needed to judge it.
    let pending = host.pending_pairing_requests();
    assert_eq!(pending.len(), 1, "the request is stored and pending");
    assert_eq!(
        pending[0].pairing_request_id, pairing_request_id,
        "the listed request is the one just minted"
    );
    assert_eq!(
        pending[0].browser, "Chrome",
        "the browser family is recorded"
    );
    assert!(
        pending[0].display_name.starts_with("Chrome on "),
        "the derived display name is recorded, got: {}",
        pending[0].display_name
    );
    assert!(
        pending[0].remote_addr.starts_with("127.0.0.1:"),
        "the remote address is recorded, got: {}",
        pending[0].remote_addr
    );
    assert_eq!(
        pending[0].asked_ms.to_string().len(),
        13,
        "asked_ms is milliseconds since the Unix epoch, got: {}",
        pending[0].asked_ms
    );

    // The poll (no Session needed; the id is the secret) reports pending.
    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK, "a known id polls 200");
    assert!(
        set_cookie(&response).is_none(),
        "a pending poll sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "pending", "the poll is pending: {body}");

    host.stop().await;
}

#[tokio::test]
async fn approve_creates_the_device_and_session_and_the_poll_sets_one_cookie() {
    let mut host = TestHost::new();
    host.start().await;

    let pairing_request_id = pending_request_id(pair(&host, host.client()).await).await;

    host.approve_pairing_request(&pairing_request_id)
        .expect("approving a pending request succeeds");

    // The first approved poll carries the Device and mints the Session cookie.
    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let first_cookie = set_cookie(&response).expect("the first approved poll sets a cookie");
    assert_eq!(
        first_cookie
            .split_once("; ")
            .map(|(name, _)| name.split_once('=').map(|(n, v)| (n, v.len()))),
        Some(Some(("host_session", 64))),
        "the cookie is host_session=<64 hex chars for 256 bits>, got: {first_cookie}"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "the poll is approved: {body}");
    assert_eq!(body["device"]["kind"], "web", "a Web Client Device: {body}");
    let device_id = body["device"]["device_id"]
        .as_str()
        .expect("the approved poll carries the Device id")
        .to_string();
    assert!(!device_id.is_empty());
    assert!(
        body.get("device_token").is_none(),
        "a Web Client gets no device_token: {body}"
    );

    // The cookie the poll minted admits a Session naming the same Device.
    let session = host
        .client()
        .get(format!("{}/api/session", host.url()))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        session.status(),
        StatusCode::OK,
        "the approved poll's cookie admits the Session"
    );
    let session = body_json(session).await;
    assert_eq!(
        session["device"]["device_id"], device_id,
        "the Session names the same Device the poll reported"
    );

    // A second poll returns the same approved status without re-minting a cookie.
    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        set_cookie(&response).is_none(),
        "a second approved poll re-mints no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "still approved: {body}");
    assert_eq!(
        body["device"]["device_id"], device_id,
        "the same Device is reported: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn deny_reports_denied_keeps_the_client_at_401_and_clears_the_pending_list() {
    let mut host = TestHost::new();
    host.start().await;

    let pairing_request_id = pending_request_id(pair(&host, host.client()).await).await;
    assert_eq!(host.pending_pairing_requests().len(), 1);

    host.deny_pairing_request(&pairing_request_id)
        .expect("denying a pending request succeeds");

    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        set_cookie(&response).is_none(),
        "a denied poll sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "denied", "the poll is denied: {body}");

    // The client never received a cookie, so its Session stays 401.
    let session = host
        .client()
        .get(format!("{}/api/session", host.url()))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(session.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(session).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "no cookie, no Session: {body}"
    );

    // A resolved request is no longer offered for approval.
    assert!(
        host.pending_pairing_requests().is_empty(),
        "the denied request leaves the pending list"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_short_expiry_reports_expired_and_never_sets_a_cookie() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_pairing_expiry_ms(150);

    let pairing_request_id = pending_request_id(pair(&host, host.client()).await).await;

    tokio::time::sleep(Duration::from_millis(300)).await;

    // The pending list drops the expired request without a background timer.
    assert!(
        host.pending_pairing_requests().is_empty(),
        "an expired request is not offered for approval"
    );

    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        set_cookie(&response).is_none(),
        "an expired poll never sets a cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "expired", "the poll is expired: {body}");

    let session = host
        .client()
        .get(format!("{}/api/session", host.url()))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        session.status(),
        StatusCode::UNAUTHORIZED,
        "an expired client never got a Session"
    );

    host.stop().await;
}

#[tokio::test]
async fn an_unknown_pairing_request_id_is_404_not_found() {
    let mut host = TestHost::new();
    host.start().await;

    let response = poll(&host, host.client(), "pair_does_not_exist").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "not_found",
        "the code is stable: {body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "the message is English text for a person, got: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_denied_client_may_pair_again_and_get_a_fresh_pending_request() {
    let mut host = TestHost::new();
    host.start().await;

    let first = pending_request_id(pair(&host, host.client()).await).await;
    host.deny_pairing_request(&first)
        .expect("denying a pending request succeeds");
    body_json(poll(&host, host.client(), &first).await).await;

    // A denied Device may pair again: a new POST is a new request, not an error.
    let response = pair(&host, host.client()).await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "a denied client can pair again"
    );
    let second = pending_request_id(response).await;
    assert_ne!(first, second, "the retry is a fresh request");
    assert_eq!(
        host.pending_pairing_requests().len(),
        1,
        "the fresh request is pending and listed"
    );

    host.stop().await;
}

#[tokio::test]
async fn an_expired_client_may_pair_again_and_get_a_fresh_pending_request() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_pairing_expiry_ms(150);

    let first = pending_request_id(pair(&host, host.client()).await).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let body = body_json(poll(&host, host.client(), &first).await).await;
    assert_eq!(
        body["status"], "expired",
        "the first request expired: {body}"
    );

    // The expired client may pair again, getting a fresh pending request.
    let response = pair(&host, host.client()).await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "an expired client can pair again"
    );
    let second = pending_request_id(response).await;
    assert_ne!(first, second, "the retry is a fresh request");
    let body = body_json(poll(&host, host.client(), &second).await).await;
    assert_eq!(
        body["status"], "pending",
        "the fresh request is pending, not an error: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn approving_or_denying_an_unknown_or_resolved_id_reports_an_error() {
    let mut host = TestHost::new();
    host.start().await;

    assert!(
        host.approve_pairing_request("pair_does_not_exist").is_err(),
        "approving an unknown id is an error, never a panic"
    );
    assert!(
        host.deny_pairing_request("pair_does_not_exist").is_err(),
        "denying an unknown id is an error, never a panic"
    );

    let pairing_request_id = pending_request_id(pair(&host, host.client()).await).await;
    host.approve_pairing_request(&pairing_request_id)
        .expect("the first approval succeeds");
    assert!(
        host.approve_pairing_request(&pairing_request_id).is_err(),
        "approving an already-approved id is an error"
    );
    assert!(
        host.deny_pairing_request(&pairing_request_id).is_err(),
        "denying an already-approved id is an error"
    );

    host.stop().await;
}

#[tokio::test]
async fn pending_requests_are_listed_in_arrival_order() {
    let mut host = TestHost::new();
    host.start().await;

    let first = pending_request_id(pair(&host, host.client()).await).await;
    let second = pending_request_id(pair(&host, host.second_client()).await).await;

    let pending = host.pending_pairing_requests();
    assert_eq!(pending.len(), 2, "both requests are pending");
    assert_eq!(
        pending[0].pairing_request_id, first,
        "the first arrival is listed first"
    );
    assert_eq!(
        pending[1].pairing_request_id, second,
        "the second arrival is listed second"
    );
    assert_eq!(pending[0].browser, "Chrome", "the first browser is named");
    assert_eq!(pending[1].browser, "Firefox", "the second browser is named");

    host.stop().await;
}
