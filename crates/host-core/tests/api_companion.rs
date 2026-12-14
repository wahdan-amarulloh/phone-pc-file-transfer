//! Seam 1: the Companion App's routes, driven in-process through cookie-jar
//! HTTP clients and the control face. Issue #91 brought the §2 protocol-version
//! gate; issue #92 brings the Device Token: with no password and Approval off,
//! a Companion App pair admits the Device, mints its Device Token, stores only
//! its hash in the persisted Companion Device store, and returns the token
//! exactly once; re-pairing matches on the reported identity.
//! `docs/host-api.md` §2–§4.2 are the oracle. Assertions are on status codes,
//! headers, JSON bodies and the app-data bytes — never on the Host's
//! internals.

mod harness;

use std::path::{Path, PathBuf};

use harness::TestHost;
use host_core::{DeviceActionError, PROTOCOL_VERSION};
use reqwest::header::{CACHE_CONTROL, SET_COOKIE};
use reqwest::StatusCode;
use serde_json::{json, Value};
use tempfile::TempDir;

/// The file the known Companion Devices live in, inside the app-data folder
/// (issue #92).
const COMPANION_DEVICES_FILE: &str = "companion-devices.json";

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

/// A Companion App pair request for the reported identity (`device_name` and
/// `model`), the shape the app sends on its first Pairing.
fn companion_pair_body(device_name: Option<&str>, model: Option<&str>) -> Value {
    json!({
        "client": "companion",
        "protocol_version": PROTOCOL_VERSION,
        "device_name": device_name,
        "model": model,
    })
}

/// Reads every file under `app_data` as bytes: `(path, bytes)` pairs.
fn app_data_files(app_data: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).expect("the app-data folder is readable") {
            let entry = entry.expect("the app-data entry is readable");
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                let bytes = std::fs::read(&path).expect("the app-data file is readable");
                out.push((path, bytes));
            }
        }
    }
    let mut files = Vec::new();
    walk(app_data, &mut files);
    files.sort();
    files
}

/// Asserts no file under the test's app-data folder contains `needle` in its
/// bytes — the plaintext token must never touch the disk (issue #92).
fn assert_no_app_data_bytes_contain(host: &TestHost, needle: &str) {
    for (path, bytes) in app_data_files(host.app_data()) {
        let found = bytes
            .windows(needle.len())
            .any(|window| window == needle.as_bytes());
        assert!(
            !found,
            "the plaintext token must never appear in the app-data bytes, but {} contains it",
            path.display()
        );
    }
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

/// With no password and Approval off, the first Companion App pair answers 200
/// with a `device_token`, the Device object, and `Set-Cookie`
/// (docs/host-api.md §4.2, issue #92).
#[tokio::test]
async fn companion_pair_with_approval_off_mints_a_device_token() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let response = pair(
        &host,
        host.client(),
        companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "an admitted Companion App pair answers 200 (§4.2)"
    );
    let cookie = set_cookie(&response).expect("the pair sets the session cookie");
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
    assert_eq!(
        body["device"]["display_name"], "Pixel 6a",
        "`device_name` names the Device when present: {body}"
    );
    let token = body["device_token"]
        .as_str()
        .expect("the first Companion App pair returns its device_token")
        .to_string();
    assert!(
        token.starts_with("dt_"),
        "the Device Token carries the reader-only dt_ prefix: {token}"
    );
    assert!(
        token.len() > "dt_".len(),
        "the Device Token is non-empty beyond the prefix: {token}"
    );
    assert!(
        token["dt_".len()..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'),
        "the Device Token is URL-safe: {token}"
    );

    // The token admits nothing readable back: it is never returned again.
    host.stop().await;
}

/// The Device Token is returned exactly once: re-pairing the same identity
/// answers 200 with the same `device_id`, no `device_token`, and the usual
/// `Set-Cookie` (docs/host-api.md §4.2, issue #92).
#[tokio::test]
async fn re_pairing_the_same_identity_reuses_the_device_without_a_token() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let first = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = first["device_token"]
        .as_str()
        .expect("the first pair returns the token")
        .to_string();
    let device_id = first["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();

    // A second pair with the same identity is the same Device signing in
    // again: no new token, no new Device.
    let second = pair(
        &host,
        host.client(),
        companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
    )
    .await;
    assert_eq!(
        second.status(),
        StatusCode::OK,
        "a known Companion Device re-pairs at once (§4.2)"
    );
    assert!(
        set_cookie(&second).is_some(),
        "the re-pair sets the session cookie as usual"
    );
    let body = body_json(second).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(
        body["device"]["device_id"], device_id,
        "re-pairing matches on identity and keeps the Device"
    );
    assert!(
        body.get("device_token").is_none(),
        "the token is returned only once, never again: {body}"
    );
    assert_ne!(
        body["device_token"].as_str(),
        Some(token.as_str()),
        "a fresh token would be a minted secret; there is none"
    );

    host.stop().await;
}

/// The known Companion Devices are persisted in the app-data folder, and no
/// file there ever contains the plaintext token — only a hash does
/// (issue #92). The store survives a fresh Host over the same app-data.
#[tokio::test]
async fn the_token_is_hashed_at_rest_and_survives_a_fresh_host_over_the_same_app_data() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let mut host = TestHost::over_app_data(app_data.path());
    host.start().await;
    host.set_approval_required(false);

    let first = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = first["device_token"]
        .as_str()
        .expect("the first pair returns the token")
        .to_string();
    let device_id = first["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();

    // The store file was written, and no app-data byte carries the plaintext.
    let store_path = host.app_data().join(COMPANION_DEVICES_FILE);
    assert!(
        store_path.is_file(),
        "the Companion Device store file exists in the app-data folder"
    );
    assert_no_app_data_bytes_contain(&host, &token);

    // A fresh Host over the same app-data still recognises the Device:
    // re-pairing answers with the same device_id and no token.
    host.stop().await;
    let mut second_host = TestHost::over_app_data(app_data.path());
    second_host.start().await;
    second_host.set_approval_required(false);

    let re_pair = body_json(
        pair(
            &second_host,
            second_host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(
        re_pair["device"]["device_id"], device_id,
        "the known Companion Device survived the restart: {re_pair}"
    );
    assert!(
        re_pair.get("device_token").is_none(),
        "a known Device is not re-minted a token after a restart: {re_pair}"
    );

    second_host.stop().await;
}

/// A Companion Device's name is `device_name` when reported, else `model`,
/// both trimmed; today's User-Agent naming applies only when both are empty
/// (docs/host-api.md §3 "Pairing", issue #92).
#[tokio::test]
async fn companion_pair_names_the_device_from_device_name_then_model() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    // Both present: `device_name` wins.
    let with_name = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("My Phone"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(
        with_name["device"]["display_name"], "My Phone",
        "`device_name` names the Device when both are reported: {with_name}"
    );

    // Only the model: the model names the Device.
    let model_only = body_json(
        pair(
            &host,
            host.second_client(),
            companion_pair_body(None, Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(
        model_only["device"]["display_name"], "Pixel 6a",
        "`model` names the Device when no `device_name` is reported: {model_only}"
    );

    // Whitespace is trimmed.
    let untrimmed = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("  Padded  "), None),
        )
        .await,
    )
    .await;
    assert_eq!(
        untrimmed["device"]["display_name"], "Padded",
        "the reported name is trimmed: {untrimmed}"
    );

    // Neither: today's User-Agent naming applies.
    let neither = pair(&host, host.client(), companion_pair_body(None, None)).await;
    assert_eq!(
        neither.status(),
        StatusCode::OK,
        "the pair is still admitted"
    );
    let body = body_json(neither).await;
    assert_eq!(
        body["device"]["display_name"], "Chrome on 127.0.0.1",
        "with no reported name, the browser family and address name the Device: {body}"
    );

    host.stop().await;
}

/// The reported identity (`device_name`, else `model`) drives re-pairing, so a
/// rename of the display name never stops the Host recognising the Device —
/// and the rename survives the re-pair (issue #92, §3 "Pairing").
#[tokio::test]
async fn re_pairing_matches_on_identity_not_the_display_name() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let first = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let device_id = first["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();

    host.rename_device(&device_id, "Study phone")
        .expect("renaming a known Device succeeds");

    // Re-pair with the same reported identity, renamed display name.
    let second = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(
        second["device"]["device_id"], device_id,
        "identity, not the display name, matches the Device: {second}"
    );
    assert_eq!(
        second["device"]["display_name"], "Study phone",
        "the rename survives the re-pair (§3): {second}"
    );
    assert!(
        second.get("device_token").is_none(),
        "no second token for the same Device: {second}"
    );

    host.stop().await;
}

/// A Stop clears Web Client Device records but not the known Companion
/// Devices: within one run, a stopped-and-restarted Host still recognises the
/// Companion Device by identity, while a Web Client Device is gone (issue #92).
#[tokio::test]
async fn clear_run_keeps_the_known_companion_devices() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();

    host.stop().await;
    host.start().await;
    host.set_approval_required(false);

    // The Companion Device is still known after the Stop.
    let re_pair = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(
        re_pair["device"]["device_id"], device_id,
        "clear_run keeps the known Companion Devices: {re_pair}"
    );
    assert!(
        re_pair.get("device_token").is_none(),
        "no fresh token for a Device the Host still knows: {re_pair}"
    );

    // A Web Client Device record is gone with the Stop: the same browser
    // family and address pairs as a fresh Device.
    let web_pair =
        body_json(pair(&host, host.second_client(), json!({ "client": "web" })).await).await;
    assert_ne!(
        web_pair["device"]["device_id"].as_str(),
        Some(device_id.as_str()),
        "Web Client Device records still disappear on Stop (issue #77)"
    );

    host.stop().await;
}

/// A failed store write must not hand the app a token the Host forgets: the
/// pair answers 500 `server_error` and no Device exists to re-pair into
/// (issue #92, §1's `server_error`).
#[tokio::test]
async fn a_failed_store_write_answers_server_error_and_mints_nothing() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    // Squat on the store's path with a directory: the atomic save's rename
    // over the target then fails on every OS, deterministically, and the
    // directory is removed afterwards so the TempDir cleans up.
    std::fs::create_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store path can be squatted with a directory");

    let response = pair(
        &host,
        host.client(),
        companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "a failed store write is 500, not a handed-out token"
    );
    let cookie = set_cookie(&response);
    assert!(
        cookie.is_none(),
        "no session cookie for an admission that did not happen"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "server_error",
        "the code is stable (docs/host-api.md §1): {body}"
    );
    assert!(
        body.get("device_token").is_none(),
        "no token is handed out when the store could not be saved: {body}"
    );
    assert!(
        host.connected_devices().is_empty(),
        "no Device exists after the failed write"
    );

    // Undo the squat so the TempDir can be cleaned up.
    std::fs::remove_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the squatted directory can be removed");

    host.stop().await;
}

/// A failed store write on the approved poll must not hand the app a token
/// either (issue #99, §4.3): the poll answers 500 `server_error` with no cookie
/// and no `device_token`, and nothing was ever delivered — the Host never
/// persisted a token the app was never shown, so the same approved request
/// polls again and mints exactly one then.
#[tokio::test]
async fn a_failed_store_write_on_the_approved_poll_answers_server_error_and_delivers_nothing() {
    let mut host = TestHost::new();
    host.start().await;

    let pairing_request_id = pending_request_id(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    host.approve_pairing_request(&pairing_request_id)
        .expect("the approval succeeds");

    // Squat on the store's path with a directory: the atomic save's rename
    // over the target then fails on every OS, deterministically. (No store
    // file exists yet here: the approval minted no token.)
    std::fs::create_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store path can be squatted with a directory");

    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "a failed store write is 500, not a delivered token"
    );
    let cookie = set_cookie(&response);
    assert!(
        cookie.is_none(),
        "no session cookie for a delivery that did not happen"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "server_error",
        "the code is stable (docs/host-api.md §1): {body}"
    );
    assert!(
        body.get("device_token").is_none(),
        "no token is delivered when the store could not be saved: {body}"
    );

    // Restore the store and poll again: the request is still approved, and
    // because nothing was delivered by the failed poll the poll mints exactly
    // one token now — a second delivery would mean the failure had leaked one.
    std::fs::remove_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the squatted directory can be removed");
    let retry = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(
        retry.status(),
        StatusCode::OK,
        "the approved request polls again after the failure"
    );
    let body = body_json(retry).await;
    assert_eq!(body["status"], "approved", "{body}");
    let token = body["device_token"]
        .as_str()
        .expect("the restored poll delivers a token exactly once")
        .to_string();
    assert!(
        token.starts_with("dt_"),
        "the fresh token carries the reader-only dt_ prefix: {token}"
    );
    assert_no_app_data_bytes_contain(&host, &token);

    host.stop().await;
}

/// A companion pair while a password is set stays on #56's branch: the password
/// gate decides, no Device Token is minted on that path (issue #92).
#[tokio::test]
async fn companion_pair_with_a_password_set_keeps_the_password_branch() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");

    let response = pair(
        &host,
        host.client(),
        json!({
            "client": "companion",
            "protocol_version": PROTOCOL_VERSION,
            "model": "Pixel 6a",
            "password": PASSWORD,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the correct password admits at once (§3)"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(body["device"]["kind"], "companion", "{body}");
    assert!(
        body.get("device_token").is_none(),
        "the password branch mints no Device Token in this slice: {body}"
    );

    host.stop().await;
}

/// Polls a Pairing request and returns the response (docs/host-api.md §4.3).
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

/// With Approval on, a Companion App pair is still held: 202
/// `pending_approval` with a `pairing_request_id`, a poll before approval
/// answers `pending`, and no Device exists yet (issue #93, docs/host-api.md
/// §4.2–§4.3).
#[tokio::test]
async fn approval_on_holds_a_companion_pair_and_the_poll_answers_pending() {
    let mut host = TestHost::new();
    host.start().await;
    assert!(
        host.approval_required(),
        "Approval is on by default on the control face"
    );

    let response = pair(
        &host,
        host.client(),
        companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "the Companion App pair is held for Approval"
    );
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

    // The held request is listed for the Host user with the identity the
    // Companion App reported (issue #93: the held request records what it
    // will admit).
    let pending = host.pending_pairing_requests();
    assert_eq!(pending.len(), 1, "the held request is offered for approval");
    assert_eq!(
        pending[0].pairing_request_id, pairing_request_id,
        "the listed request is the one just minted"
    );
    assert_eq!(
        pending[0].display_name, "Pixel 6a",
        "the held request carries the Companion App's reported name: {pending:?}"
    );

    // A poll before approval answers pending: no Device, no cookie.
    let poll = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(poll.status(), StatusCode::OK, "a known id polls 200");
    assert!(set_cookie(&poll).is_none(), "a pending poll sets no cookie");
    let body = body_json(poll).await;
    assert_eq!(body["status"], "pending", "{body}");
    assert!(
        body.get("device").is_none() && body.get("device_token").is_none(),
        "a pending poll carries no Device and no token: {body}"
    );
    assert!(
        host.connected_devices().is_empty(),
        "no Device exists before the approval"
    );

    host.stop().await;
}

/// The first approved poll mints the Device Token, persists only its hash,
/// and answers 200 with `status: "approved"`, the Device and a
/// `device_token`, setting the Session cookie exactly as today. A second
/// poll answers the same status and Device with no `device_token` and no
/// `Set-Cookie` (issue #93, docs/host-api.md §4.3).
#[tokio::test]
async fn the_first_approved_poll_mints_a_device_token_exactly_once() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(true);

    let pairing_request_id = pending_request_id(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;

    host.approve_pairing_request(&pairing_request_id)
        .expect("approving a pending request succeeds");

    let first = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(
        first.status(),
        StatusCode::OK,
        "the first approved poll answers 200"
    );
    let cookie = set_cookie(&first).expect("the first approved poll sets the session cookie");
    assert!(
        cookie.starts_with("host_session="),
        "the Session cookie exactly as today: {cookie}"
    );
    let body = body_json(first).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(body["device"]["kind"], "companion", "{body}");
    assert_eq!(body["device"]["display_name"], "Pixel 6a", "{body}");
    let token = body["device_token"]
        .as_str()
        .expect("the first approved poll carries a device_token")
        .to_string();
    assert!(
        token.starts_with("dt_") && token.len() > "dt_".len(),
        "the Device Token carries the reader-only dt_ prefix: {token}"
    );

    // The plaintext token never reaches the disk: only its hash is stored.
    assert_no_app_data_bytes_contain(&host, &token);

    // The second poll: same status, same Device, no token, no cookie.
    let second = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(second.status(), StatusCode::OK, "still approved");
    assert!(
        set_cookie(&second).is_none(),
        "a second approved poll re-mints no cookie"
    );
    let body = body_json(second).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(
        body["device"]["kind"], "companion",
        "the same Device is reported: {body}"
    );
    assert!(
        body.get("device_token").is_none(),
        "the token is delivered exactly once: {body}"
    );

    // The cookie the first poll minted admits a Session naming that Device.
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
        session["device"]["display_name"], "Pixel 6a",
        "the Session names the Device the poll reported: {session}"
    );

    host.stop().await;
}

/// A held request denied through the control face never mints or persists a
/// token: the poll answers `denied` with no token, no cookie, and no store
/// file at all (issue #93, docs/host-api.md §4.3).
#[tokio::test]
async fn a_denied_companion_request_polls_denied_with_no_token_and_no_cookie() {
    let mut host = TestHost::new();
    host.start().await;

    let pairing_request_id = pending_request_id(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;

    host.deny_pairing_request(&pairing_request_id)
        .expect("denying a pending request succeeds");

    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        set_cookie(&response).is_none(),
        "a denied poll sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "denied", "{body}");
    assert!(
        body.get("device_token").is_none() && body.get("device").is_none(),
        "a denied poll carries no token and no Device: {body}"
    );
    assert!(
        !host.app_data().join(COMPANION_DEVICES_FILE).is_file(),
        "a denied request never mints or persists a token"
    );

    host.stop().await;
}

/// A held request left to expire never mints or persists a token: the poll
/// answers `expired` with no token, no cookie, and no store file (issue #93,
/// docs/host-api.md §4.3).
#[tokio::test]
async fn an_expired_companion_request_polls_expired_with_no_token_and_no_cookie() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_pairing_expiry_ms(150);

    let pairing_request_id = pending_request_id(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        set_cookie(&response).is_none(),
        "an expired poll sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "expired", "{body}");
    assert!(
        body.get("device_token").is_none() && body.get("device").is_none(),
        "an expired poll carries no token and no Device: {body}"
    );
    assert!(
        !host.app_data().join(COMPANION_DEVICES_FILE).is_file(),
        "an expired request never mints or persists a token"
    );

    host.stop().await;
}

/// A known Companion Device pairing again while Approval is on is held like
/// any other; after the approval its poll reuses the Device record — the same
/// `device_id` — sets the cookie, and carries **no** `device_token`
/// (issue #93, docs/host-api.md §4.2's re-pair rule through §4.3).
#[tokio::test]
async fn a_known_device_pairing_again_under_approval_gets_no_token_on_the_approved_poll() {
    let mut host = TestHost::new();
    host.start().await;

    // First Pairing while Approval is off: the Device is minted and known.
    host.set_approval_required(false);
    let first = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let device_id = first["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();

    // The known Device pairs again while Approval is on: held.
    host.set_approval_required(true);
    let held = pair(
        &host,
        host.client(),
        companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
    )
    .await;
    assert_eq!(
        held.status(),
        StatusCode::ACCEPTED,
        "a known Device is still held while Approval is on"
    );
    let pairing_request_id = pending_request_id(held).await;

    host.approve_pairing_request(&pairing_request_id)
        .expect("approving the held request succeeds");

    let response = poll(&host, host.client(), &pairing_request_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        set_cookie(&response).is_some(),
        "the approved poll sets the session cookie as usual"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "{body}");
    assert_eq!(
        body["device"]["device_id"], device_id,
        "the poll reuses the known Device record: {body}"
    );
    assert!(
        body.get("device_token").is_none(),
        "no device_token for a Device the Host already knows: {body}"
    );

    host.stop().await;
}

/// If the Host stops between the approval and the first poll, no token was
/// minted or stored: the Device can pair again and receive one. The approved
/// request's poll after the Stop is 404, the store carries no token, and the
/// re-pair is minted a fresh token (issue #93).
#[tokio::test]
async fn a_stop_before_the_first_poll_leaves_no_token_and_the_device_pairs_again() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let mut host = TestHost::over_app_data(app_data.path());
    host.start().await;

    let pairing_request_id = pending_request_id(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;

    host.approve_pairing_request(&pairing_request_id)
        .expect("the approval succeeds");

    // Stop before any poll: no token was ever minted or stored.
    host.stop().await;

    assert!(
        !app_data.path().join(COMPANION_DEVICES_FILE).is_file(),
        "the Host must never persist a token the app was never shown"
    );

    // The fresh Host over the same app-data does not know the request, and
    // the same identity pairs again as a new Companion App Device, minted a
    // token it is actually shown this time.
    let mut second_host = TestHost::over_app_data(app_data.path());
    second_host.start().await;
    second_host.set_approval_required(false);

    let poll = second_host
        .client()
        .get(format!(
            "{}/api/pair/{}",
            second_host.url(),
            pairing_request_id
        ))
        .send()
        .await
        .expect("GET /api/pair/{id} reaches the Host");
    assert_eq!(
        poll.status(),
        StatusCode::NOT_FOUND,
        "the old request id died with the Stop"
    );

    let re_pair = body_json(
        pair(
            &second_host,
            second_host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(re_pair["status"], "approved", "{re_pair}");
    let token = re_pair["device_token"]
        .as_str()
        .expect("the re-pair is minted a token the app is shown")
        .to_string();
    assert!(
        token.starts_with("dt_"),
        "the fresh token carries the reader-only dt_ prefix: {token}"
    );
    assert_no_app_data_bytes_contain(&second_host, &token);

    second_host.stop().await;
}

/// The store record of the Companion Device named `identity`, read from the
/// store file on disk (issue #92).
fn stored_record_by_identity(app_data: &Path, identity: &str) -> Option<Value> {
    let text = std::fs::read_to_string(app_data.join(COMPANION_DEVICES_FILE))
        .expect("the Companion Device store file exists on disk");
    let store: Value = serde_json::from_str(&text).expect("the store file is valid JSON");
    store["devices"]
        .as_array()
        .expect("the store carries a devices array")
        .iter()
        .find(|record| record["identity"] == json!(identity))
        .cloned()
}

/// A Companion App sign-in request body: `client: "companion"`,
/// `protocol_version` and an optional `device_token` (docs/host-api.md §4.4).
fn companion_session_body(device_token: Option<&str>) -> Value {
    json!({
        "client": "companion",
        "protocol_version": PROTOCOL_VERSION,
        "device_token": device_token,
    })
}

/// The `host_session` token from a `Set-Cookie` value, so a pre-Stop cookie
/// can be probed after the Start on a bare client (no jar).
fn cookie_token(cookie: &str) -> String {
    let (name_value, _) = cookie
        .split_once(';')
        .expect("the cookie carries attributes after the value");
    let (_, value) = name_value
        .split_once('=')
        .expect("the cookie is name=value");
    value.to_string()
}

/// The stored record of the Companion Device `token` was minted for, read
/// from the store file on disk: its `device_id` and its `token_hash` (the
/// only form the token is stored in, issue #92).
fn stored_record(app_data: &Path, token: &str) -> Value {
    let text = std::fs::read_to_string(app_data.join(COMPANION_DEVICES_FILE))
        .expect("the Companion Device store file exists on disk");
    let store: Value = serde_json::from_str(&text).expect("the store file is valid JSON");
    let expected_hash = sha256_hex(token);
    store["devices"]
        .as_array()
        .expect("the store carries a devices array")
        .iter()
        .find(|record| record["token_hash"] == json!(expected_hash))
        .cloned()
        .expect("the minted token's hash is persisted in the store")
}

/// The SHA-256 hex of `input`, computed the one way the contract defines it
/// (docs/host-api.md §4.4 hashes the token before comparing).
fn sha256_hex(input: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A Companion App signs in with its Device Token (docs/host-api.md §4.4):
/// 200 with the Session object and `Set-Cookie`, no Pairing and no Approval
/// (the store is the source of truth here); a later `GET /api/session` with
/// the cookie names the same Device. The persisted record — identity to
/// `device_id`, the token's hash — is asserted on disk, not just in memory.
#[tokio::test]
async fn a_device_token_opens_a_session_with_no_pairing_and_no_approval() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the pair carries a device_id")
        .to_string();

    // The persisted record is really on disk: the identity maps to the
    // device_id and the token's hash is stored (never the plaintext).
    let record = stored_record(host.app_data(), &token);
    assert_eq!(
        record["device_id"], device_id,
        "the store record carries the Device's id: {record}"
    );
    assert_eq!(
        record["identity"], "Pixel 6a",
        "the store record is keyed by the reported identity: {record}"
    );
    assert_eq!(
        record["token_hash"],
        json!(sha256_hex(&token)),
        "the store carries the token's SHA-256 hash: {record}"
    );
    assert_ne!(
        record["token_hash"],
        json!(token),
        "the store never carries the plaintext token: {record}"
    );

    // The sign-in uses a bare cookie-jar client, so the pair's Session
    // cookie stays out of the way and the token is the only credential.
    let signer = reqwest::Client::builder()
        .cookie_store(true)
        .user_agent(harness::WEB_CLIENT_USER_AGENT)
        .build()
        .expect("the bare sign-in client should build");
    let response = sign_in(&host, &signer, companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a known Device Token admits the Session with no Pairing: {response:?}"
    );
    let cookie = set_cookie(&response).expect("the sign-in sets the session cookie");
    assert!(
        cookie.starts_with("host_session="),
        "the sign-in sets the Session cookie: {cookie}"
    );
    let body = body_json(response).await;
    assert!(
        body["session_id"].as_str().is_some_and(|id| !id.is_empty()),
        "the Session has an id: {body}"
    );
    assert_eq!(
        body["device"]["device_id"], device_id,
        "the Session belongs to the Device the token was minted for: {body}"
    );
    assert_eq!(
        body["device"]["display_name"], "Pixel 6a",
        "the Session reports the Device's display name: {body}"
    );
    assert_eq!(
        body["device"]["kind"], "companion",
        "the Device is a Companion App Device: {body}"
    );
    assert_eq!(
        body["kind"], "companion",
        "the Session is companion: {body}"
    );
    assert_eq!(
        body["host_protocol_version"], PROTOCOL_VERSION,
        "the Session reports the Host's protocol version: {body}"
    );

    // The cookie names the same Device.
    let session = signer
        .get(format!("{}/api/session", host.url()))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        session.status(),
        StatusCode::OK,
        "the sign-in cookie admits the Session"
    );
    let session = body_json(session).await;
    assert_eq!(
        session["device"]["device_id"], device_id,
        "the cookie names the same Device: {session}"
    );
    assert_eq!(session["kind"], "companion", "{session}");

    host.stop().await;
}

/// An unknown token, a garbage token and a revoked-style mismatch are 401
/// `invalid_credential` — never a server error — answered promptly (SHA-256
/// of a 32-byte token, no slow hashing), and counted through the failed-
/// credential hooks exactly like a wrong password (docs/host-api.md §4.4, §3).
#[tokio::test]
async fn an_unknown_or_garbage_device_token_is_401_invalid_credential_promptly() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);
    // Shorten the block so the rate-limit effect is observable quickly.
    host.set_rate_limit(2, 10_000, 60_000);

    // A well-formed but unknown token.
    let started = std::time::Instant::now();
    let response = sign_in(
        &host,
        host.client(),
        companion_session_body(Some("dt_00000000000000000000000000000000")),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "an unknown token is 401, not a server error"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "invalid_credential",
        "the code is stable (docs/host-api.md §1): {body}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the check is a SHA-256 away, not a slow hash away: {:?}",
        started.elapsed()
    );

    // A garbage token: same code.
    let response = sign_in(
        &host,
        host.client(),
        companion_session_body(Some("not-a-token")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential", "{body}");

    // The failures counted through the same failed-credential hooks: the
    // third attempt is blocked, though its token would also have failed.
    let response = sign_in(
        &host,
        host.client(),
        companion_session_body(Some("dt_00000000000000000000000000000000")),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "unknown-token failures fill the same bucket as wrong passwords"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "rate_limited", "{body}");

    host.stop().await;
}

/// With no `device_token`, a companion sign-in keeps today's behavior
/// (docs/host-api.md §4.4): the password decides when one is set, and with no
/// password there is no credential, so the attempt is 401
/// `invalid_credential`. The Web Client path is untouched by this slice.
#[tokio::test]
async fn a_companion_sign_in_without_a_device_token_keeps_todays_behavior() {
    let mut host = TestHost::new();
    host.start().await;

    // No password set: no credential to check, so 401 invalid_credential.
    let response = sign_in(&host, host.client(), companion_session_body(None)).await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "with no password and no token there is no credential (issue #56)"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential", "{body}");

    // With a password set, the companion sign-in without a token follows the
    // password branch: the correct password signs in as a companion Session.
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let response = sign_in(
        &host,
        host.client(),
        json!({
            "client": "companion",
            "protocol_version": PROTOCOL_VERSION,
            "password": PASSWORD,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the password branch still admits a companion sign-in without a token"
    );
    let body = body_json(response).await;
    assert_eq!(body["kind"], "companion", "{body}");
    assert!(
        body["device"]["kind"] == "companion",
        "the sign-in names a companion Device: {body}"
    );

    // The wrong password is still 401.
    let response = sign_in(
        &host,
        host.client(),
        json!({
            "client": "companion",
            "protocol_version": PROTOCOL_VERSION,
            "password": "wrong horse",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential", "{body}");

    host.stop().await;
}

/// The Device Token survives a Stop → Start: the store is the source of
/// truth, so the restarted Host admits the saved token with no Pairing and
/// no Approval (left on to prove it), while a pre-Stop session cookie stays
/// unknown (`401 session_required`) — only the token survives
/// (docs/host-api.md §3 "Session lifetime", §4.4).
#[tokio::test]
async fn the_saved_token_opens_a_session_after_stop_and_start_without_approval() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the pair carries a device_id")
        .to_string();

    // The paired client's cookie is live before the Stop and names the same
    // Device; the raw Set-Cookie from the re-pair is grabbed separately so a
    // bare client can probe it after the Start.
    let pre_stop_session = host
        .client()
        .get(format!("{}/api/session", host.url()))
        .send()
        .await
        .expect("the paired client's cookie is live before the Stop");
    assert_eq!(
        pre_stop_session.status(),
        StatusCode::OK,
        "the paired client's cookie is live before the Stop"
    );
    let pre_stop_body = body_json(pre_stop_session).await;
    assert_eq!(
        pre_stop_body["device"]["device_id"], device_id,
        "the pre-Stop Session names the same Device: {pre_stop_body}"
    );
    let pre_stop_cookie = set_cookie(
        &pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .expect("a known Device's re-pair sets a cookie");

    host.stop().await;
    // Approval stays on: the token route must not need it.
    host.set_approval_required(true);
    host.start().await;

    // Every Session ended with the Stop, and no Device is connected before
    // any request: the known Companion Device is recorded, but a Device in
    // the connected list is one with a live Session, and the device_token is
    // not a Session (docs/host-api.md §3).
    assert!(
        host.connected_devices().is_empty(),
        "no Device is connected before any request after the Start: {:?}",
        host.connected_devices()
    );

    // The pre-Stop cookie is unknown: Sessions still end on Stop.
    let stale = reqwest::Client::new()
        .get(format!("{}/api/session", host.url()))
        .header(
            reqwest::header::COOKIE,
            format!("host_session={}", cookie_token(&pre_stop_cookie)),
        )
        .send()
        .await
        .expect("the bare client reaches the Host");
    assert_eq!(
        stale.status(),
        StatusCode::UNAUTHORIZED,
        "a cookie from before the Stop is unknown after the Start"
    );
    let body = body_json(stale).await;
    assert_eq!(body["error"]["code"], "session_required", "{body}");

    // The saved token signs in with no Pairing request held and no Approval.
    let signer = reqwest::Client::builder()
        .user_agent(harness::WEB_CLIENT_USER_AGENT)
        .build()
        .expect("the bare sign-in client should build");
    let response = sign_in(&host, &signer, companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the saved token admits the Session after the restart, with Approval on"
    );
    assert!(
        host.pending_pairing_requests().is_empty(),
        "a token sign-in holds no Pairing request"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["device"]["device_id"], device_id,
        "the token signs in as the same Device: {body}"
    );
    assert_eq!(body["kind"], "companion", "{body}");

    // The token-backed Session appears in the connected Devices once, with
    // kind "companion" and the real remote address.
    let devices = host.connected_devices();
    assert_eq!(
        devices.len(),
        1,
        "exactly one live Session after the token sign-in: {devices:?}"
    );
    assert_eq!(
        devices[0].device_id, device_id,
        "the connected Device is the token's Device: {devices:?}"
    );
    assert_eq!(devices[0].kind, "companion", "{devices:?}");
    assert_eq!(
        devices[0].remote_addr, "127.0.0.1",
        "the connected Device reports the real remote address: {devices:?}"
    );

    host.stop().await;
}

/// The Device Token survives a fresh Host built over the same app-data
/// folder: the store is the source of truth, so `Host::assemble` seeds the
/// registry from it and the token is admitted the same way — 200, the same
/// Device, no Pairing, no Approval (left on to prove it)
/// (docs/host-api.md §4.4, issue #92).
#[tokio::test]
async fn a_fresh_host_over_the_same_app_data_admits_the_saved_token() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let mut host = TestHost::over_app_data(app_data.path());
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the pair carries a device_id")
        .to_string();

    host.stop().await;
    drop(host);

    // A fresh Host over the same app-data: the store is loaded in assemble
    // and the registry is seeded from it before any request.
    let mut fresh = TestHost::over_app_data(app_data.path());
    fresh.start().await;
    assert!(
        fresh.approval_required(),
        "Approval is on for the fresh Host, to prove the token needs none"
    );

    // Seeding records the known Companion Device but mints no Session: the
    // device_token is not a Session, and a Device in the connected list is
    // one with a live Session (docs/host-api.md §3).
    assert!(
        fresh.connected_devices().is_empty(),
        "a fresh Host has no connected Device before any request: {:?}",
        fresh.connected_devices()
    );

    let signer = reqwest::Client::builder()
        .user_agent(harness::WEB_CLIENT_USER_AGENT)
        .build()
        .expect("the bare sign-in client should build");
    let response = sign_in(&fresh, &signer, companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the fresh Host admits the same token the same way"
    );
    assert!(
        fresh.pending_pairing_requests().is_empty(),
        "a token sign-in holds no Pairing request"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["device"]["device_id"], device_id,
        "the token signs in as the same Device after the fresh Host: {body}"
    );
    assert_eq!(body["device"]["kind"], "companion", "{body}");
    assert_eq!(body["kind"], "companion", "{body}");

    // After the token sign-in the Device appears exactly once, with kind
    // "companion" and the real remote address.
    let devices = fresh.connected_devices();
    assert_eq!(
        devices.len(),
        1,
        "exactly one live Session after the token sign-in: {devices:?}"
    );
    assert_eq!(
        devices[0].device_id, device_id,
        "the connected Device is the token's Device: {devices:?}"
    );
    assert_eq!(devices[0].kind, "companion", "{devices:?}");
    assert_eq!(
        devices[0].remote_addr, "127.0.0.1",
        "the seeded empty address is replaced by the real one: {devices:?}"
    );

    // The store record is still the same on disk.
    let record = stored_record(fresh.app_data(), &token);
    assert_eq!(
        record["device_id"], device_id,
        "the store record survived the fresh Host unchanged: {record}"
    );

    fresh.stop().await;
}

/// Revoking a Companion Device deletes its persisted store entry (the token's
/// hash) and saves the store atomically (issue #95, docs/host-api.md §3
/// "Revocation"): the old Device Token is dead — 401 `invalid_credential` in
/// the same run, after a Stop → Start, and on a fresh Host over the same
/// app-data folder; the Start's re-seeding never resurrects it. Re-pairing is
/// a fresh Pairing: with Approval on it answers 202 `pending_approval` and,
/// once approved, the poll delivers a **fresh** `device_token` exactly once.
#[tokio::test]
async fn revoking_a_companion_device_deletes_the_stored_token_and_a_repair_starts_fresh() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let mut host = TestHost::over_app_data(app_data.path());
    host.start().await;
    host.set_approval_required(false);

    // First Pairing: the token is minted, stored hashed, and alive.
    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the first pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();
    let record = stored_record_by_identity(host.app_data(), "Pixel 6a")
        .expect("the Companion Device's record is persisted");
    assert_eq!(record["device_id"], json!(device_id), "{record}");
    assert_eq!(record["token_hash"], json!(sha256_hex(&token)), "{record}");

    // Revoke through the control face.
    host.revoke_device(&device_id)
        .expect("revoking a known Companion Device succeeds");

    // The persisted entry is gone from the store file on disk.
    assert!(
        stored_record_by_identity(host.app_data(), "Pixel 6a").is_none(),
        "the revoked Device's store entry is deleted"
    );
    let store_text = std::fs::read_to_string(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store file still exists after the revoke");
    let store: Value = serde_json::from_str(&store_text).expect("the store file is valid JSON");
    assert!(
        store["devices"]
            .as_array()
            .expect("the store carries a devices array")
            .iter()
            .all(|record| record["token_hash"] != json!(sha256_hex(&token))),
        "no record carries the revoked token's hash: {store}"
    );
    assert_no_app_data_bytes_contain(&host, &token);

    // Same run: the old token is 401 invalid_credential, and no Pairing
    // request is held (the token route is no Pairing).
    let response = sign_in(&host, host.client(), companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "the revoked token no longer opens a Session in the same run"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential", "{body}");
    assert!(
        host.pending_pairing_requests().is_empty(),
        "a rejected token is not held for Approval"
    );

    // Re-pairing with the same identity is a fresh Pairing: with Approval on
    // it is held, and the approved poll delivers a fresh token exactly once.
    host.set_approval_required(true);
    let held = pair(
        &host,
        host.client(),
        companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
    )
    .await;
    let pairing_request_id = pending_request_id(held).await;
    host.approve_pairing_request(&pairing_request_id)
        .expect("the fresh Pairing is approved");
    let approved = body_json(poll(&host, host.client(), &pairing_request_id).await).await;
    assert_eq!(approved["status"], "approved", "{approved}");
    let fresh_token = approved["device_token"]
        .as_str()
        .expect("the approved poll of the re-pair delivers a fresh token")
        .to_string();
    assert_ne!(
        fresh_token, token,
        "the re-pair mints a fresh token, not the revoked one"
    );
    assert!(
        fresh_token.starts_with("dt_"),
        "the fresh token carries the reader-only dt_ prefix: {fresh_token}"
    );
    let fresh_device_id = approved["device"]["device_id"]
        .as_str()
        .expect("the approved poll carries a device_id")
        .to_string();
    assert_ne!(
        fresh_device_id, device_id,
        "a revoked Device re-pairs as a fresh Device, not its old record"
    );
    assert!(
        set_cookie(&poll(&host, host.client(), &pairing_request_id).await).is_none(),
        "a second poll re-mints no cookie; the token was delivered once"
    );
    assert_no_app_data_bytes_contain(&host, &fresh_token);
    let fresh_record = stored_record_by_identity(host.app_data(), "Pixel 6a")
        .expect("the fresh record is persisted");
    assert_eq!(
        fresh_record["token_hash"],
        json!(sha256_hex(&fresh_token)),
        "{fresh_record}"
    );

    // Stop → Start: re-seeding from the store must not resurrect the revoked
    // token, and the fresh one must survive.
    host.stop().await;
    host.start().await;
    let response = sign_in(&host, host.client(), companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "the revoked token is still dead after Stop → Start"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential", "{body}");
    let response = sign_in(
        &host,
        host.client(),
        companion_session_body(Some(&fresh_token)),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the fresh token opens a Session after the restart"
    );

    // A fresh Host over the same app-data folder: the same holds.
    host.stop().await;
    drop(host);
    let mut second_host = TestHost::over_app_data(app_data.path());
    second_host.start().await;
    let response = sign_in(
        &second_host,
        second_host.client(),
        companion_session_body(Some(&token)),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "the revoked token is dead on a fresh Host over the same app-data"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_credential", "{body}");
    let response = sign_in(
        &second_host,
        second_host.client(),
        companion_session_body(Some(&fresh_token)),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the fresh token survives the fresh Host"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["device"]["device_id"], fresh_device_id,
        "the fresh Host names the re-paired Device: {body}"
    );

    second_host.stop().await;
}

/// Revoking with Approval off: the revoked Device pairs again immediately and
/// is minted a fresh token at once (docs/host-api.md §3, §4.2). Revoking a Web
/// Client Device stays as #79 left it, and an unknown or already-revoked
/// `device_id` still returns `DeviceActionError::NotFound`.
#[tokio::test]
async fn revoking_keeps_the_error_surface_and_an_approval_off_repair_mints_fresh() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    // Unknown and already-revoked device_ids still error as today.
    assert_eq!(
        host.revoke_device("dev_unknown"),
        Err(DeviceActionError::NotFound),
        "revoking an unknown Device is a clear error, never a panic"
    );

    // A Companion Device revoked, then re-paired with Approval off: admitted
    // at once with a fresh token.
    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the first pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the first pair carries a device_id")
        .to_string();
    host.revoke_device(&device_id)
        .expect("revoking a known Companion Device succeeds");

    let re_pair = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(
        re_pair["status"], "approved",
        "with Approval off the fresh Pairing admits at once: {re_pair}"
    );
    let fresh_token = re_pair["device_token"]
        .as_str()
        .expect("the immediate re-pair is minted a fresh token")
        .to_string();
    assert_ne!(
        fresh_token, token,
        "the fresh Pairing mints a new token, not the revoked one"
    );
    assert_no_app_data_bytes_contain(&host, &fresh_token);

    // A Web Client Device's revoke is unchanged: the control face reports it,
    // its cookie dies, and nothing is written to the store file.
    let web_paired =
        body_json(pair(&host, host.second_client(), json!({ "client": "web" })).await).await;
    let web_device_id = web_paired["device"]["device_id"]
        .as_str()
        .expect("the Web Client pair carries a device_id")
        .to_string();
    host.revoke_device(&web_device_id)
        .expect("revoking a Web Client Device still succeeds");
    assert_eq!(
        host.connected_devices()
            .iter()
            .filter(|device| device.device_id == web_device_id)
            .count(),
        0,
        "the revoked Web Client Device leaves the connected list"
    );

    // The already-revoked ids still error.
    assert_eq!(
        host.revoke_device(&device_id),
        Err(DeviceActionError::NotFound),
        "revoking an already-revoked Companion Device is a clear error"
    );
    assert_eq!(
        host.revoke_device(&web_device_id),
        Err(DeviceActionError::NotFound),
        "revoking an already-revoked Web Client Device is a clear error"
    );

    host.stop().await;
}

/// A failed store save on revoke leaves everything untouched (issue #95): the
/// control face answers `DeviceActionError::StoreSave` with the Device and its
/// Session still present, and the old Device Token STILL opens a Session —
/// 200, not 401 — because nothing half-applied: the registry keeps the Device
/// and the store file keeps the token's hash, so a Start cannot resurrect a
/// "revoked" Device. Mirrors the pairing path's squat test above.
#[tokio::test]
async fn a_failed_store_save_on_revoke_leaves_the_device_and_its_token_intact() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the pair carries a device_id")
        .to_string();

    // Squat a directory on the store's path: the pair already wrote the file,
    // so replace it, and the atomic save's rename over the target then fails
    // on every OS, deterministically. The store's in-memory set is untouched
    // by the squat, so the token's hash is still known in this run.
    std::fs::remove_file(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store file can be removed for the squat");
    std::fs::create_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store path can be squatted with a directory");

    assert_eq!(
        host.revoke_device(&device_id),
        Err(DeviceActionError::StoreSave),
        "a failed store save is StoreSave, not success"
    );
    assert!(
        host.connected_devices()
            .iter()
            .any(|device| device.device_id == device_id),
        "the Device is still connected after the failed save"
    );

    // The old token STILL admits: nothing half-applied.
    let response = sign_in(&host, host.client(), companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the token stays valid while the revoke is not saved"
    );
    let body = body_json(response).await;
    assert_eq!(body["device"]["device_id"], device_id, "{body}");

    // Undo the squat so the TempDir can be cleaned up.
    std::fs::remove_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the squatted directory can be removed");

    host.stop().await;
}

/// A failed store save on rename leaves everything untouched (issue #95): the
/// control face answers `DeviceActionError::StoreSave`, the registry keeps the
/// old display name, and the store file keeps the old one too — the token
/// still signs in under the old name, so nothing half-applied.
#[tokio::test]
async fn a_failed_store_save_on_rename_leaves_the_device_and_its_name_intact() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the pair carries a device_id")
        .to_string();

    // Squat a directory on the store's path: the pair already wrote the file,
    // so replace it, and the atomic save's rename over the target then fails
    // on every OS, deterministically. The store's in-memory set is untouched
    // by the squat, so the token's hash is still known in this run.
    std::fs::remove_file(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store file can be removed for the squat");
    std::fs::create_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the store path can be squatted with a directory");

    assert_eq!(
        host.rename_device(&device_id, "Study phone"),
        Err(DeviceActionError::StoreSave),
        "a failed store save is StoreSave, not success"
    );
    assert_eq!(
        host.connected_devices()[0].display_name,
        "Pixel 6a",
        "the registry keeps the old display name after the failed save"
    );

    // The token still signs in, still under the old name.
    let response = sign_in(&host, host.client(), companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the token stays valid while the rename is not saved"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["device"]["display_name"], "Pixel 6a",
        "the sign-in reports the old name after the failed save: {body}"
    );

    // Undo the squat so the TempDir can be cleaned up.
    std::fs::remove_dir(host.app_data().join(COMPANION_DEVICES_FILE))
        .expect("the squatted directory can be removed");

    host.stop().await;
}

/// Renaming a Companion Device updates the persisted store record and saves it
/// (issue #95, §4.2's rename rule), keeping the reported `identity` and
/// `token_hash` untouched. The new `display_name` is what a later
/// `POST /api/session` with the same Device Token reports, it survives a
/// Stop → Start and a fresh Host over the same app-data folder, and a re-pair
/// of the renamed Device (same identity) is still recognised: 200 with the
/// same `device_id`, no `device_token`, and the renamed display name.
#[tokio::test]
async fn renaming_a_companion_device_persists_and_survives_restart_and_repair() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let mut host = TestHost::over_app_data(app_data.path());
    host.start().await;
    host.set_approval_required(false);

    let paired = body_json(
        pair(
            &host,
            host.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    let token = paired["device_token"]
        .as_str()
        .expect("the pair mints a Device Token")
        .to_string();
    let device_id = paired["device"]["device_id"]
        .as_str()
        .expect("the pair carries a device_id")
        .to_string();

    // The rename goes through the control face and persists.
    host.rename_device(&device_id, "Study phone")
        .expect("renaming a known Companion Device succeeds");
    let record = stored_record_by_identity(host.app_data(), "Pixel 6a")
        .expect("the renamed record is still keyed by the reported identity");
    assert_eq!(record["device_id"], json!(device_id), "{record}");
    assert_eq!(
        record["display_name"], "Study phone",
        "the persisted record carries the new display name: {record}"
    );
    assert_eq!(
        record["token_hash"],
        json!(sha256_hex(&token)),
        "the rename never touches the stored token hash: {record}"
    );
    assert_no_app_data_bytes_contain(&host, &token);

    // The same Device Token signs in, reporting the new name; the cookie's
    // GET /api/session shows the same.
    let signer = reqwest::Client::builder()
        .cookie_store(true)
        .user_agent(harness::WEB_CLIENT_USER_AGENT)
        .build()
        .expect("the bare sign-in client should build");
    let response = sign_in(&host, &signer, companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the token still opens a Session after the rename"
    );
    let body = body_json(response).await;
    assert_eq!(body["device"]["device_id"], device_id, "{body}");
    assert_eq!(
        body["device"]["display_name"], "Study phone",
        "the sign-in reports the new display name: {body}"
    );
    let session = body_json(
        signer
            .get(format!("{}/api/session", host.url()))
            .send()
            .await
            .expect("GET /api/session reaches the Host"),
    )
    .await;
    assert_eq!(
        session["device"]["display_name"], "Study phone",
        "GET /api/session shows the new display name: {session}"
    );

    // The rename survives Stop → Start: the sign-in reports the new name.
    host.stop().await;
    host.start().await;
    let restarted = reqwest::Client::builder()
        .cookie_store(true)
        .user_agent(harness::WEB_CLIENT_USER_AGENT)
        .build()
        .expect("the restarted sign-in client should build");
    let response = sign_in(&host, &restarted, companion_session_body(Some(&token))).await;
    assert_eq!(response.status(), StatusCode::OK, "the token still works");
    let body = body_json(response).await;
    assert_eq!(
        body["device"]["display_name"], "Study phone",
        "the rename survives Stop → Start: {body}"
    );

    // And a fresh Host over the same app-data folder.
    host.stop().await;
    drop(host);
    let mut fresh = TestHost::over_app_data(app_data.path());
    fresh.start().await;
    // Approval off, so the re-pair below is answered at once (§4.2).
    fresh.set_approval_required(false);
    let fresh_signer = reqwest::Client::builder()
        .cookie_store(true)
        .user_agent(harness::WEB_CLIENT_USER_AGENT)
        .build()
        .expect("the fresh sign-in client should build");
    let response = sign_in(&fresh, &fresh_signer, companion_session_body(Some(&token))).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the token survives the fresh Host"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["device"]["display_name"], "Study phone",
        "the rename survives a fresh Host over the same app-data: {body}"
    );

    // A re-pair of the renamed Device (same identity) is still recognised:
    // 200, the same device_id, no device_token, the renamed display name.
    let re_pair = body_json(
        pair(
            &fresh,
            fresh.client(),
            companion_pair_body(Some("Pixel 6a"), Some("Pixel 6a")),
        )
        .await,
    )
    .await;
    assert_eq!(re_pair["status"], "approved", "{re_pair}");
    assert_eq!(
        re_pair["device"]["device_id"], device_id,
        "the renamed Device is still recognised by its identity: {re_pair}"
    );
    assert!(
        re_pair.get("device_token").is_none(),
        "a re-pair of a known Device mints no token: {re_pair}"
    );
    assert_eq!(
        re_pair["device"]["display_name"], "Study phone",
        "the re-pair keeps the renamed display name: {re_pair}"
    );

    fresh.stop().await;
}
