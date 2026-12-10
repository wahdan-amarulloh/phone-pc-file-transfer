//! Seam 1: the Web Client Device identity and lifecycle (issue #79), driven
//! in-process through cookie-jar HTTP clients and the control face. Assertions
//! are on status codes, headers, JSON bodies and the control face's reported
//! Devices — never on the Host's internals.

mod harness;

use harness::TestHost;
use host_core::DeviceActionError;
use reqwest::StatusCode;
use serde_json::Value;

/// Reads the JSON body of a response, failing with the text on a bad payload.
async fn body_json(response: reqwest::Response) -> Value {
    response
        .json()
        .await
        .expect("the response body is JSON (docs/host-api.md)")
}

/// The `device_id` from an approved pair/poll response body.
async fn device_id_from(body: Value) -> String {
    body["device"]["device_id"]
        .as_str()
        .expect("an approved pair reports a device_id")
        .to_string()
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

/// The `host_session` token from a `Set-Cookie` value, for probing a stale
/// cookie against the Host after it was replaced or revoked.
fn session_token(cookie: &str) -> String {
    let (name_value, _) = cookie
        .split_once(';')
        .expect("the cookie carries attributes after the value");
    let (_, value) = name_value
        .split_once('=')
        .expect("the cookie is name=value");
    value.to_string()
}

/// Fetches `/api/session` presenting `token` as the `host_session` cookie on a
/// bare client (no jar), so a stale token is probed independent of the jar.
async fn session_with_token(host: &TestHost, token: &str) -> reqwest::Response {
    reqwest::Client::new()
        .get(format!("{}/api/session", host.url()))
        .header(reqwest::header::COOKIE, format!("host_session={token}"))
        .send()
        .await
        .expect("the bare client reaches the Host")
}

#[tokio::test]
async fn connected_devices_list_live_sessions_with_name_kind_and_address() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    pair(&host, host.client()).await;
    pair(&host, host.second_client()).await;

    let devices = host.connected_devices();
    assert_eq!(devices.len(), 2, "two live Sessions are two Devices");
    let chrome = devices
        .iter()
        .find(|device| device.display_name == "Chrome on 127.0.0.1")
        .expect("the Chrome Device is listed");
    assert_eq!(chrome.kind, "web", "a Web Client Device is kind \"web\"");
    assert_eq!(
        chrome.remote_addr, "127.0.0.1",
        "the Device reports its remote address"
    );
    let firefox = devices
        .iter()
        .find(|device| device.display_name == "Firefox on 127.0.0.1")
        .expect("the Firefox Device is listed");
    assert_ne!(
        chrome.device_id, firefox.device_id,
        "distinct User-Agents are distinct Devices"
    );

    host.stop().await;
}

#[tokio::test]
async fn rename_keeps_the_name_across_a_repair_and_changes_the_session_view() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(pair(&host, host.client()).await).await;
    let device_id = device_id_from(paired).await;
    assert_eq!(
        host.connected_devices()[0].display_name,
        "Chrome on 127.0.0.1"
    );

    host.rename_device(&device_id, "My Phone")
        .expect("renaming a known Device succeeds");
    assert_eq!(
        host.connected_devices()[0].display_name,
        "My Phone",
        "a renamed Device shows the new name"
    );

    // A re-pair from the same browser family and address reuses the Device and
    // keeps the renamed display_name (docs/host-api.md §3, "Pairing").
    let repaired = body_json(pair(&host, host.client()).await).await;
    assert_eq!(
        device_id_from(repaired.clone()).await,
        device_id,
        "the re-pair reuses the same Device"
    );
    let session = body_json(
        host.client()
            .get(format!("{}/api/session", host.url()))
            .send()
            .await
            .expect("GET /api/session reaches the Host"),
    )
    .await;
    assert_eq!(
        session["device"]["display_name"], "My Phone",
        "the rename survives the next Session: {session}"
    );
    assert_eq!(
        session["device"]["device_id"], device_id,
        "the Session names the reused Device"
    );

    host.stop().await;
}

#[tokio::test]
async fn revoke_ends_the_session_leaves_the_list_and_allows_a_fresh_pairing() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(pair(&host, host.client()).await).await;
    let device_id = device_id_from(paired).await;
    assert_eq!(host.connected_devices().len(), 1);

    host.revoke_device(&device_id)
        .expect("revoking a known Device succeeds");

    assert!(
        host.connected_devices().is_empty(),
        "a revoked Device leaves the connected list"
    );

    let after = host
        .client()
        .get(format!("{}/api/session", host.url()))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        after.status(),
        StatusCode::UNAUTHORIZED,
        "a revoked Device's cookie is dead"
    );
    let body = body_json(after).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "the code is stable: {body}"
    );

    // With Approval on, the same browser family + address pairs again through
    // the normal pending flow into a fresh Session.
    host.set_approval_required(true);
    let request_id = pending_request_id(pair(&host, host.client()).await).await;
    host.approve_pairing_request(&request_id)
        .expect("approving the fresh request succeeds");
    let body = body_json(poll(&host, host.client(), &request_id).await).await;
    assert_eq!(body["status"], "approved", "the retry is approved: {body}");
    let new_device_id = device_id_from(body).await;
    assert_ne!(
        new_device_id, device_id,
        "the revoked Device's id is not reused; a fresh Device is minted"
    );
    assert_eq!(
        host.connected_devices().len(),
        1,
        "the fresh Session is connected"
    );
    assert_eq!(
        host.client()
            .get(format!("{}/api/session", host.url()))
            .send()
            .await
            .expect("the fresh Session is live")
            .status(),
        StatusCode::OK
    );

    host.stop().await;
}

#[tokio::test]
async fn repair_reuses_the_device_and_replaces_the_old_session() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let first = pair(&host, host.client()).await;
    let old_cookie = first
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(session_token)
        .expect("the first pair sets a cookie");
    let old_device_id = device_id_from(body_json(first).await).await;

    let second = pair(&host, host.client()).await;
    let new_cookie = second
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(session_token)
        .expect("the re-pair sets a cookie");
    let new_device_id = device_id_from(body_json(second).await).await;

    assert_eq!(
        new_device_id, old_device_id,
        "the re-pair reuses the same Device"
    );
    assert_ne!(
        new_cookie, old_cookie,
        "the re-pair mints a fresh Session cookie"
    );

    // The old cookie is dead (the Session was replaced, host-api.md §3).
    let stale = session_with_token(&host, &old_cookie).await;
    assert_eq!(
        stale.status(),
        StatusCode::UNAUTHORIZED,
        "the replaced Session's cookie is unknown"
    );
    // The new cookie names the reused Device.
    let live = session_with_token(&host, &new_cookie).await;
    assert_eq!(live.status(), StatusCode::OK, "the new cookie works");
    let body = body_json(live).await;
    assert_eq!(body["device"]["device_id"], old_device_id);

    assert_eq!(
        host.connected_devices().len(),
        1,
        "re-pair keeps one Device, not two"
    );

    host.stop().await;
}

#[tokio::test]
async fn repair_with_approval_on_reuses_the_device_and_replaces_the_session() {
    let mut host = TestHost::new();
    host.start().await;
    // Approval is on by default.

    let first_id = pending_request_id(pair(&host, host.client()).await).await;
    host.approve_pairing_request(&first_id)
        .expect("the first request is approved");
    let first_poll = poll(&host, host.client(), &first_id).await;
    let old_cookie = first_poll
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(session_token)
        .expect("the first approved poll sets a cookie");
    let old_device_id = device_id_from(body_json(first_poll).await).await;

    // The same browser family + address pairs again and is held.
    let second_id = pending_request_id(pair(&host, host.client()).await).await;
    host.approve_pairing_request(&second_id)
        .expect("the re-pair request is approved");
    let second_poll = poll(&host, host.client(), &second_id).await;
    let new_cookie = second_poll
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(session_token)
        .expect("the second approved poll sets a cookie");
    let new_device_id = device_id_from(body_json(second_poll).await).await;

    assert_eq!(
        new_device_id, old_device_id,
        "the approved re-pair reuses the same Device"
    );
    assert_ne!(new_cookie, old_cookie, "a fresh Session cookie is minted");

    let stale = session_with_token(&host, &old_cookie).await;
    assert_eq!(
        stale.status(),
        StatusCode::UNAUTHORIZED,
        "the replaced Session's cookie is unknown after an approved re-pair"
    );
    let live = session_with_token(&host, &new_cookie).await;
    assert_eq!(live.status(), StatusCode::OK, "the new cookie works");

    host.stop().await;
}

#[tokio::test]
async fn stop_drops_devices_so_the_connected_list_is_empty_and_cookies_are_unknown() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = pair(&host, host.client()).await;
    let stale_cookie = paired
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(session_token)
        .expect("the pair sets a cookie");
    assert_eq!(host.connected_devices().len(), 1);

    host.stop().await;
    host.start().await;

    assert!(
        host.connected_devices().is_empty(),
        "Stop dropped every Device record"
    );
    let after = session_with_token(&host, &stale_cookie).await;
    assert_eq!(
        after.status(),
        StatusCode::UNAUTHORIZED,
        "a cookie from before the Stop is unknown after the Start"
    );
    let body = body_json(after).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "stable code: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn rename_and_revoke_report_an_error_for_an_unknown_or_revoked_device() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    assert_eq!(
        host.rename_device("dev_unknown", "Nope"),
        Err(DeviceActionError::NotFound),
        "renaming an unknown Device is a clear error, never a panic"
    );
    assert_eq!(
        host.revoke_device("dev_unknown"),
        Err(DeviceActionError::NotFound),
        "revoking an unknown Device is a clear error, never a panic"
    );

    let paired = body_json(pair(&host, host.client()).await).await;
    let device_id = device_id_from(paired).await;
    host.revoke_device(&device_id)
        .expect("the first revoke succeeds");
    assert_eq!(
        host.revoke_device(&device_id),
        Err(DeviceActionError::NotFound),
        "revoking an already-revoked Device is a clear error"
    );
    assert_eq!(
        host.rename_device(&device_id, "Gone"),
        Err(DeviceActionError::NotFound),
        "renaming an already-revoked Device is a clear error"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_web_client_device_is_untracked_before_any_pair() {
    let mut host = TestHost::new();
    host.start().await;

    assert!(
        host.connected_devices().is_empty(),
        "nothing is connected before any Device pairs"
    );

    host.stop().await;
}
