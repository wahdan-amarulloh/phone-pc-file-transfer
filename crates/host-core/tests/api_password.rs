//! Seam 1: the password half of access control (issue #56), driven in-process
//! through cookie-jar HTTP clients and the control face. The password is set
//! and removed on the control face, hashed at rest in the settings store, and
//! checked on the Pairing and sign-in routes; Approval governs new Devices
//! exactly as #46 left it while no password is set (docs/host-api.md §3, the
//! Approval table). Assertions are on status codes, headers, JSON bodies and
//! the observable disk state — never on the Host's internals.

mod harness;

use std::path::Path;

use harness::TestHost;
use reqwest::header::SET_COOKIE;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tempfile::TempDir;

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

/// The `GET /api/host` body.
async fn host_info(host: &TestHost) -> Value {
    body_json(
        host.client()
            .get(format!("{}/api/host", host.url()))
            .send()
            .await
            .expect("GET /api/host reaches the Host"),
    )
    .await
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

/// The error `code` of an error-envelope response body.
async fn error_code(response: reqwest::Response) -> String {
    let body = body_json(response).await;
    body["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Reads the error `code`, asserting the status first so a failure names the
/// status instead of the body shape.
async fn assert_invalid_credential(response: reqwest::Response) {
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "a wrong or missing password is 401, not 400"
    );
    assert_eq!(
        error_code(response).await,
        "invalid_credential",
        "the code is stable (docs/host-api.md §1)"
    );
}

/// The password the tests set: long enough to be a real password, and never a
/// substring an honest hash of it would contain.
const PASSWORD: &str = "correct horse battery staple";

#[tokio::test]
async fn without_a_password_the_sign_in_route_is_a_missing_credential() {
    let mut host = TestHost::new();
    host.start().await;

    // No password is set, so there is no credential to sign in with: the only
    // way in is Pairing. A presented password is not a 400; it is a 401.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": "a guess" }),
    )
    .await;
    assert_invalid_credential(response).await;

    host.stop().await;
}

#[tokio::test]
async fn a_set_password_gates_pairing_and_admits_with_no_approval_step() {
    let mut host = TestHost::new();
    let url = host.start().await;
    assert!(
        host.approval_required(),
        "Approval is on, so only a password can admit here"
    );
    host.set_password(PASSWORD)
        .expect("setting the password should persist");

    // The network face reports the password truthfully.
    let info = host_info(&host).await;
    assert_eq!(
        info["password_required"], true,
        "GET /api/host reports the set password: {info}"
    );

    // A missing password is a 401 invalid_credential, not a pending request.
    let response = pair(&host, host.client(), json!({ "client": "web" })).await;
    assert_invalid_credential(response).await;

    // A wrong password likewise.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": "wrong horse" }),
    )
    .await;
    assert_invalid_credential(response).await;
    assert!(
        host.pending_pairing_requests().is_empty(),
        "the password path never holds a request for Approval"
    );

    // The correct password admits with no Approval step: 200, a Device, a
    // cookie (docs/host-api.md §3, the Approval table's password row).
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "the password admits");
    assert!(
        set_cookie(&response).is_some(),
        "the admitted pair sets the session cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "admitted at once: {body}");
    assert_eq!(body["device"]["kind"], "web", "a Web Client Device: {body}");
    assert!(
        host.pending_pairing_requests().is_empty(),
        "no request was ever held"
    );

    // The cookie the pair minted admits a Session.
    let session = host
        .client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        session.status(),
        StatusCode::OK,
        "the cookie from the password pair admits the Session"
    );

    host.stop().await;
}

#[tokio::test]
async fn sign_in_with_the_password_returns_a_session_and_sets_the_cookie() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");

    // A wrong password is 401 invalid_credential.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": "wrong horse" }),
    )
    .await;
    assert_invalid_credential(response).await;

    // A missing password field is also 401 — a missing credential, not a 400.
    let response = sign_in(&host, host.client(), json!({ "client": "web" })).await;
    assert_invalid_credential(response).await;

    // An unknown client kind is still a 400 invalid_request.
    let response = sign_in(&host, host.client(), json!({ "client": "desktop" })).await;
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "an unknown client is invalid_request"
    );
    assert_eq!(error_code(response).await, "invalid_request");

    // The correct password returns the Session object with Set-Cookie.
    let client = host.second_client();
    let response = sign_in(
        &host,
        client,
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the password signs the client in"
    );
    let cookie = set_cookie(&response).expect("sign-in sets the session cookie");
    assert_eq!(
        cookie
            .split_once("; ")
            .map(|(name, _)| name.split_once('=').map(|(n, v)| (n, v.len()))),
        Some(Some(("host_session", 64))),
        "the cookie is host_session=<64 hex chars for 256 bits>, got: {cookie}"
    );
    let body = body_json(response).await;
    assert!(
        body["session_id"].as_str().is_some_and(|id| !id.is_empty()),
        "the Session has an id, got: {body}"
    );
    assert_eq!(body["kind"], "web", "a Web Client Session: {body}");
    assert_eq!(
        body["host_protocol_version"], 1,
        "the Session reports the version: {body}"
    );
    assert!(
        body["device"]["device_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the Session names a Device: {body}"
    );

    // The cookie sign-in minted admits GET /api/session.
    let session = client
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        session.status(),
        StatusCode::OK,
        "the sign-in cookie admits the Session"
    );

    host.stop().await;
}

#[tokio::test]
async fn setting_a_password_does_not_end_an_existing_session() {
    let mut host = TestHost::new();
    let url = host.start().await;
    host.set_approval_required(false);

    // Pair before the password exists; the cookie is issued.
    let paired = body_json(pair(&host, host.client(), json!({ "client": "web" })).await).await;
    assert_eq!(paired["status"], "approved");

    host.set_password(PASSWORD)
        .expect("setting the password should persist");

    // A password gates new joins, not current Devices: the earlier cookie
    // still answers 200.
    let session = host
        .client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the Host");
    assert_eq!(
        session.status(),
        StatusCode::OK,
        "setting the password does not end the existing Session"
    );

    host.stop().await;
}

#[tokio::test]
async fn an_empty_password_is_rejected_and_nothing_is_persisted() {
    let mut host = TestHost::new();
    host.start().await;

    // Like port zero and a Transfer limit of zero, an empty password is
    // invalid input: it would hash nothing and gate joins on a secret
    // everyone already knows. Removing the password is the supported way to
    // admit without one.
    let error = host
        .set_password("")
        .expect_err("an empty password is refused");
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::InvalidInput,
        "the refusal is invalid input, like the sibling validators: {error}"
    );

    // The rejection persisted nothing: no password, no minted Pairing Token.
    let info = host_info(&host).await;
    assert_eq!(
        info["password_required"], false,
        "GET /api/host still reports no password: {info}"
    );
    assert!(
        host.pairing_token().is_none(),
        "no Pairing Token was minted for the refused password"
    );

    // The Host did not start gating joins: an actually-empty password is not
    // a credential even when nothing is set — it answers 401, not 200, so a
    // stored hash-of-nothing would be caught here.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": "" }),
    )
    .await;
    assert_invalid_credential(response).await;

    host.stop().await;
}

#[tokio::test]
async fn an_empty_password_cannot_overwrite_a_set_password() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let token = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token");

    let error = host
        .set_password("")
        .expect_err("an empty password is refused");
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::InvalidInput,
        "the refusal is invalid input, like the sibling validators: {error}"
    );

    // The prior state is untouched: the password is still required, the
    // Pairing Token still the one minted for it.
    let info = host_info(&host).await;
    assert_eq!(
        info["password_required"], true,
        "GET /api/host still reports the set password: {info}"
    );
    assert_eq!(
        host.pairing_token().map(|current| current.token),
        Some(token.token.clone()),
        "the refused password left the minted Pairing Token alone"
    );

    // The real password still admits.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the password still admits"
    );

    host.stop().await;
}

#[tokio::test]
async fn clearing_the_password_returns_to_the_approval_toggle() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let token = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token");
    host.clear_password()
        .expect("clearing the password should persist");

    // The token the password minted is discarded with it (issue #58).
    assert!(
        host.pairing_token().is_none(),
        "clearing the password discards the Pairing Token"
    );

    // The stale token no longer admits through Pairing: with no password set,
    // Approval governs again, so the discarded token is held like any other
    // join — a surviving token would have been admitted at once.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": token.token }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "with no password, even the stale Pairing Token is held: {response:?}"
    );
    assert!(
        set_cookie(&response).is_none(),
        "a held pair sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "pending_approval", "held: {body}");

    // The network face reports no password.
    let info = host_info(&host).await;
    assert_eq!(
        info["password_required"], false,
        "GET /api/host reports no password: {info}"
    );

    // The password path no longer admits anyone: a presented password is just
    // a missing credential now.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_invalid_credential(response).await;

    // Pairing follows the Approval toggle again: Approval is on (the default),
    // so the pair is held — the stale password does not admit.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "with no password, Approval governs new Devices again"
    );
    assert!(
        set_cookie(&response).is_none(),
        "a held pair sets no cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "pending_approval", "held: {body}");

    host.stop().await;
}

#[tokio::test]
async fn the_hash_round_trips_through_the_settings_store() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");

    {
        let mut host = TestHost::over_app_data(app_data.path());
        host.start().await;
        host.set_password(PASSWORD)
            .expect("setting the password should persist");
        host.stop().await;
    } // the Host is dropped; only the settings file remains

    // On disk: a hash, never recoverable plaintext.
    let stored = std::fs::read_to_string(app_data.path().join("settings.json"))
        .expect("the settings file should exist after the Host is dropped");
    assert!(
        !stored.contains(PASSWORD),
        "the settings file stores no plaintext password, got: {stored}"
    );
    assert!(
        stored.contains("$argon2id$"),
        "the stored value is an argon2id hash, got: {stored}"
    );

    // A fresh Host over the same app-data reports the password and verifies
    // the same one.
    let mut relaunched = TestHost::over_app_data(app_data.path());
    let url = relaunched.start().await;

    let info = host_info(&relaunched).await;
    assert_eq!(
        info["password_required"], true,
        "a fresh Host over the same app-data sees the stored hash: {info}"
    );

    let response = pair(
        &relaunched,
        relaunched.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the same password still signs in after a relaunch"
    );

    let response = pair(
        &relaunched,
        relaunched.second_client(),
        json!({ "client": "web", "password": "wrong horse" }),
    )
    .await;
    assert_invalid_credential(response).await;

    let session = relaunched
        .client()
        .get(format!("{url}/api/session"))
        .send()
        .await
        .expect("GET /api/session reaches the relaunched Host");
    assert_eq!(
        session.status(),
        StatusCode::OK,
        "the relaunched Host's cookie admits the Session"
    );

    relaunched.stop().await;
}

/// The app-data path the harness handed to the Host (compile-time check that
/// the round-trip test above really reuses one folder).
#[test]
fn over_app_data_points_the_host_at_the_given_folder() {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let host = TestHost::over_app_data(app_data.path());
    assert_eq!(
        host.app_data(),
        Path::new(app_data.path()),
        "the harness constructs the Host over exactly the given app-data folder"
    );
}
