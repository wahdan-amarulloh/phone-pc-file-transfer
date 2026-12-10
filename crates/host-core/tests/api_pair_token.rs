//! Seam 1: the single-use Pairing Token (issue #58), driven in-process through
//! cookie-jar HTTP clients and the control face. With a password set, the
//! control face exposes a short-lived token the QR code carries; `POST
//! /api/pair` accepts it as the alternative to the password, admitting with no
//! Approval step and spending the token (docs/host-api.md §3). A used, expired,
//! regenerated or unknown token is 401 `invalid_pair_token`, and failures count
//! in the same per-address bucket as a wrong password (issue #57). Assertions
//! are on status codes, headers, JSON bodies and the control face — never on
//! the Host's internals.

mod harness;

use std::net::SocketAddr;

use harness::TestHost;
use reqwest::header::SET_COOKIE;
use reqwest::StatusCode;
use serde_json::{json, Value};

/// The password the tests set: long enough to be a real password.
const PASSWORD: &str = "correct horse battery staple";
/// The shortened token expiry the tests inject, so `expired` is observable
/// without sleeping past the real 2 minutes (docs/host-api.md §3).
const TOKEN_EXPIRY_MS: u64 = 400;
/// The failed-attempt threshold, short enough to reach a block quickly.
const MAX_FAILURES: u32 = 4;
/// The failure-counting window, long enough that no failure is pruned mid-test.
const WINDOW_MS: u64 = 10_000;
/// The block duration, short so the test does not wait a minute.
const BLOCK_MS: u64 = 500;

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

/// POSTs a Pairing request with `body`.
async fn pair(host: &TestHost, client: &reqwest::Client, body: Value) -> reqwest::Response {
    client
        .post(format!("{}/api/pair", host.url()))
        .json(&body)
        .send()
        .await
        .expect("POST /api/pair reaches the Host")
}

/// The error `code` of an error-envelope response body.
async fn error_code(response: reqwest::Response) -> String {
    let body = body_json(response).await;
    body["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Asserts a 401 `invalid_pair_token` in the error envelope (docs/host-api.md
/// §1): a used, expired, regenerated or unknown token.
async fn assert_invalid_pair_token(response: reqwest::Response) {
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "a bad Pairing Token is 401"
    );
    assert_eq!(
        error_code(response).await,
        "invalid_pair_token",
        "the code is stable (docs/host-api.md §1)"
    );
}

/// A `PeerAddressSource` that gives the harness's two cookie-jar clients
/// distinct source addresses by their distinct User-Agents (issue #57).
fn source_by_user_agent(remote: SocketAddr, user_agent: &str) -> String {
    if user_agent.contains("Firefox") {
        "192.168.1.21".to_string()
    } else {
        remote.ip().to_string()
    }
}

#[tokio::test]
async fn a_pairing_token_admits_with_no_approval_step() {
    let mut host = TestHost::new();
    host.start().await;
    assert!(
        host.approval_required(),
        "Approval is on, so only the token or password can admit here"
    );
    host.set_password(PASSWORD)
        .expect("setting the password should persist");

    // Setting a password mints a token the control face can read.
    let pairing = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token");
    assert_eq!(
        pairing.token.len(),
        64,
        "the token is 256 bits as URL-safe hex, got: {:?}",
        pairing.token
    );

    // The token admits at once: 200, a Device, a cookie, and no Approval step.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": pairing.token }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "the token admits");
    assert!(
        set_cookie(&response).is_some(),
        "the admitted pair sets the session cookie"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "approved", "admitted at once: {body}");
    assert_eq!(body["device"]["kind"], "web", "a Web Client Device: {body}");
    assert!(
        host.pending_pairing_requests().is_empty(),
        "the token path never holds a request for Approval"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_pairing_token_is_single_use() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let token = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token")
        .token;

    // The first use spends the token and admits.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": token }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "the token admits once");

    // The same token is spent: a second use is 401 invalid_pair_token.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": token }),
    )
    .await;
    assert_invalid_pair_token(response).await;

    // The password path still admits the same client afterwards.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the password path still works after the token is spent"
    );

    host.stop().await;
}

#[tokio::test]
async fn an_expired_pairing_token_is_rejected() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_pairing_token_expiry_ms(TOKEN_EXPIRY_MS);
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let token = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token")
        .token;

    // Wait past the shortened expiry, not the real 2 minutes.
    tokio::time::sleep(std::time::Duration::from_millis(TOKEN_EXPIRY_MS + 150)).await;

    // The control face no longer reports a live token.
    assert!(
        host.pairing_token().is_none(),
        "an expired token is not offered for the QR"
    );

    // The expired token is 401 invalid_pair_token.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": token }),
    )
    .await;
    assert_invalid_pair_token(response).await;

    // The password path still admits, so the client can fall back.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the password path still admits after an expiry"
    );

    host.stop().await;
}

#[tokio::test]
async fn regenerating_the_pairing_token_invalidates_the_old_one() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let old = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token")
        .token;

    // Regenerate through the control face: a new value replaces the old.
    let new = host
        .regenerate_pairing_token()
        .expect("regenerate replaces the token")
        .token;
    assert_ne!(old, new, "regenerate mints a different token");

    // The old token is invalid immediately.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": old }),
    )
    .await;
    assert_invalid_pair_token(response).await;

    // The new token admits.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": new }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the regenerated token admits a Device"
    );

    host.stop().await;
}

#[tokio::test]
async fn no_password_means_no_token_and_the_field_is_ignored() {
    let mut host = TestHost::new();
    host.start().await;

    // No password: the control face reports no token to put in the QR.
    assert!(
        host.pairing_token().is_none(),
        "with no password there is no token"
    );
    assert!(
        host.regenerate_pairing_token().is_none(),
        "with no password there is nothing to regenerate"
    );

    // A pair request carrying a `pair_token` ignores it: no 401, the no-password
    // behaviour of #46 applies (Approval is on, so the request is held).
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": "not-a-real-token" }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "with no password the pair_token field is ignored, never 401"
    );
    let body = body_json(response).await;
    assert_eq!(body["status"], "pending_approval", "held: {body}");

    host.stop().await;
}

#[tokio::test]
async fn token_failures_count_toward_the_rate_limit() {
    let mut host = TestHost::with_peer_address_source(source_by_user_agent);
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    host.set_rate_limit(MAX_FAILURES, WINDOW_MS, BLOCK_MS);
    let valid = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token")
        .token;

    // Bogus tokens from one address fill the bucket, each a 401.
    for attempt in 0..MAX_FAILURES {
        let response = pair(
            &host,
            host.client(),
            json!({ "client": "web", "pair_token": "bogus-token" }),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "failed token {attempt} is 401 before the threshold"
        );
        assert_invalid_pair_token(response).await;
    }

    // A valid token during the block is still 429: the limit is checked before
    // the token is verified.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": valid }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "a valid token during the block is 429"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "rate_limited",
        "the code is stable: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_token_from_a_previous_run_is_rejected() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    let token = host
        .pairing_token()
        .expect("a set password exposes a Pairing Token")
        .token;

    // Stop clears the runtime token; Start again has none until one is minted.
    host.stop().await;
    host.start().await;
    assert!(
        host.pairing_token().is_none(),
        "Stop clears the token, so a restart offers no stale QR token"
    );

    // The old token is 401 invalid_pair_token on the new run.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "pair_token": token }),
    )
    .await;
    assert_invalid_pair_token(response).await;

    host.stop().await;
}
