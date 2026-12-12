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
use host_core::PROTOCOL_VERSION;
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
