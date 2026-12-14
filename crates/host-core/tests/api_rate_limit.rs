//! Seam 1: failed-credential rate limiting (issue #57), driven in-process
//! through cookie-jar HTTP clients and the control face. The limit is checked
//! before the credential is verified, so a blocked Device learns nothing: a
//! correct password during the block is still 429. The bucket is per source
//! address and shared across `POST /api/pair` and `POST /api/session`
//! (docs/host-api.md §3). Assertions are on status codes, headers and JSON
//! bodies — never on the Host's internals.

mod harness;

use std::net::SocketAddr;

use harness::TestHost;
use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use serde_json::{json, Value};

/// The password the tests set, and the one a blocked Device must not learn.
const PASSWORD: &str = "correct horse battery staple";
/// The failed-attempt threshold the tests inject: small so a short test can
/// reach the block, but still a normal config value (docs/host-api.md §3's
/// default is 5).
const MAX_FAILURES: u32 = 5;
/// The failure-counting window, short for tests but far longer than any one
/// test's run so no failure is pruned mid-test.
const WINDOW_MS: u64 = 10_000;
/// The block duration for every test that asserts "still blocked": 60 s, far
/// longer than any plausible scheduling gap between the requests such a test
/// makes, so the block cannot expire mid-test. Not merely "short for tests" —
/// the window must dwarf the machine's jitter (issue #111).
const BLOCK_MS: u64 = 60_000;
/// The block duration for the expiry test alone, which genuinely needs a
/// window it can outlast quickly; it must not share a constant sized for a
/// "still blocked" assertion (issue #111).
const EXPIRY_BLOCK_MS: u64 = 300;

/// A `PeerAddressSource` that gives the harness's two cookie-jar clients
/// distinct source addresses by their distinct User-Agents. Both reach the Host
/// over loopback (`127.0.0.1`), and `127.0.0.2` aliasing is unreliable on
/// Windows, so the seam stands in for two real LAN Devices.
fn source_by_user_agent(remote: SocketAddr, user_agent: &str) -> String {
    if user_agent.contains("Firefox") {
        "192.168.1.21".to_string()
    } else {
        remote.ip().to_string()
    }
}

/// Reads the JSON body of a response, failing with the text on a bad payload.
async fn body_json(response: reqwest::Response) -> Value {
    response
        .json()
        .await
        .expect("the response body is JSON (docs/host-api.md)")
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

/// POSTs a session request with `body`.
async fn sign_in(host: &TestHost, client: &reqwest::Client, body: Value) -> reqwest::Response {
    client
        .post(format!("{}/api/session", host.url()))
        .json(&body)
        .send()
        .await
        .expect("POST /api/session reaches the Host")
}

/// Asserts a 401 `invalid_credential` in the error envelope.
async fn assert_invalid_credential(response: reqwest::Response) {
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "a wrong password is 401, not 429, below the threshold"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "invalid_credential",
        "the code is stable (docs/host-api.md §1): {body}"
    );
}

/// Asserts a 429 `rate_limited` with a matching `Retry-After` header and
/// `retry_after_seconds` body field (docs/host-api.md §3).
async fn assert_rate_limited(response: reqwest::Response) {
    assert_eq!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "a blocked attempt is 429"
    );
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .expect("the 429 carries a Retry-After header")
        .parse::<u64>()
        .expect("Retry-After is an integer number of seconds");
    assert!(
        retry_after >= 1,
        "Retry-After is at least one second, got: {retry_after}"
    );

    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "rate_limited",
        "the code is stable: {body}"
    );
    assert_eq!(
        body["error"]["retry_after_seconds"], retry_after,
        "the body and the header agree: {body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "the message is English text for a person, got: {body}"
    );
}

#[tokio::test]
async fn five_failures_then_the_sixth_attempt_is_rate_limited() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    host.set_rate_limit(MAX_FAILURES, WINDOW_MS, BLOCK_MS);

    // Five wrong passwords from one address: each is 401, below the threshold.
    for attempt in 0..MAX_FAILURES {
        let response = sign_in(
            &host,
            host.client(),
            json!({ "client": "web", "password": "wrong horse" }),
        )
        .await;
        assert!(
            response.status() == StatusCode::UNAUTHORIZED,
            "failure {attempt} is 401 before the threshold, got: {}",
            response.status()
        );
        assert_invalid_credential(response).await;
    }

    // The sixth attempt — even with the correct password — is 429, so a blocked
    // Device learns nothing about whether its guess was right.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_rate_limited(response).await;

    host.stop().await;
}

#[tokio::test]
async fn a_block_expires_and_the_correct_password_signs_in() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    host.set_rate_limit(MAX_FAILURES, WINDOW_MS, EXPIRY_BLOCK_MS);

    for _ in 0..MAX_FAILURES {
        let response = sign_in(
            &host,
            host.client(),
            json!({ "client": "web", "password": "wrong horse" }),
        )
        .await;
        assert_invalid_credential(response).await;
    }
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_rate_limited(response).await;

    // Wait past the shortened block, then the correct password signs in.
    tokio::time::sleep(std::time::Duration::from_millis(EXPIRY_BLOCK_MS + 300)).await;

    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "after the block expires the correct password is admitted again"
    );
    let body = body_json(response).await;
    assert_eq!(body["kind"], "web", "a Web Client Session: {body}");

    host.stop().await;
}

#[tokio::test]
async fn a_success_resets_the_counter() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    host.set_rate_limit(MAX_FAILURES, WINDOW_MS, BLOCK_MS);

    // Four wrong passwords: one short of the threshold.
    for _ in 0..(MAX_FAILURES - 1) {
        let response = sign_in(
            &host,
            host.client(),
            json!({ "client": "web", "password": "wrong horse" }),
        )
        .await;
        assert_invalid_credential(response).await;
    }

    // A correct sign-in resets the counter.
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the correct password resets the counter and signs in"
    );

    // Four more wrong passwords: a fresh count, still short of the threshold,
    // so none is 429.
    for attempt in 0..(MAX_FAILURES - 1) {
        let response = sign_in(
            &host,
            host.client(),
            json!({ "client": "web", "password": "wrong horse" }),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} after the reset is 401, never 429"
        );
    }

    host.stop().await;
}

#[tokio::test]
async fn one_address_does_not_block_another() {
    let mut host = TestHost::with_peer_address_source(source_by_user_agent);
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    host.set_rate_limit(MAX_FAILURES, WINDOW_MS, BLOCK_MS);

    // The first client (Chrome) exhausts its bucket and is blocked.
    for _ in 0..MAX_FAILURES {
        let response = sign_in(
            &host,
            host.client(),
            json!({ "client": "web", "password": "wrong horse" }),
        )
        .await;
        assert_invalid_credential(response).await;
    }
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_rate_limited(response).await;

    // The second client (Firefox) is a distinct source address: it signs in
    // while the first is blocked.
    let response = sign_in(
        &host,
        host.second_client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a distinct source address is not blocked by another's failures"
    );
    let body = body_json(response).await;
    assert_eq!(body["kind"], "web", "a Web Client Session: {body}");

    host.stop().await;
}

#[tokio::test]
async fn approval_paths_never_trigger_rate_limiting() {
    let mut host = TestHost::new();
    host.start().await;
    // No password set; Approval on. The threshold is deliberately lower than
    // the number of Pairing requests this test makes.
    host.set_approval_required(true);
    host.set_pairing_expiry_ms(600);
    host.set_rate_limit(2, WINDOW_MS, BLOCK_MS);

    // More Pairing requests than the threshold: all held, never 429.
    let mut pairing_request_ids = Vec::new();
    for _ in 0..5 {
        let response = pair(&host, host.client(), json!({ "client": "web" })).await;
        assert_eq!(
            response.status(),
            StatusCode::ACCEPTED,
            "a held Pairing request is never a rate-limit failure"
        );
        let body = body_json(response).await;
        assert_eq!(body["status"], "pending_approval", "held: {body}");
        pairing_request_ids.push(
            body["pairing_request_id"]
                .as_str()
                .expect("the pending shape carries an id")
                .to_string(),
        );
    }

    // Approve one, deny another, let the rest expire: none of these are
    // credential failures either.
    host.approve_pairing_request(&pairing_request_ids[0])
        .expect("the first request is pending");
    host.deny_pairing_request(&pairing_request_ids[1])
        .expect("the second request is pending");
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;

    // A further Pairing request is still held, never 429, after every state.
    let response = pair(&host, host.client(), json!({ "client": "web" })).await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "the Approval path never counts against the rate limit"
    );

    host.stop().await;
}

#[tokio::test]
async fn failures_on_pair_and_session_share_one_bucket() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_password(PASSWORD)
        .expect("setting the password should persist");
    host.set_rate_limit(MAX_FAILURES, WINDOW_MS, BLOCK_MS);

    // Alternate wrong attempts across the two routes: together they fill one
    // per-address bucket.
    for attempt in 0..MAX_FAILURES {
        let response = if attempt % 2 == 0 {
            pair(
                &host,
                host.client(),
                json!({ "client": "web", "password": "wrong horse" }),
            )
            .await
        } else {
            sign_in(
                &host,
                host.client(),
                json!({ "client": "web", "password": "wrong horse" }),
            )
            .await
        };
        assert_invalid_credential(response).await;
    }

    // The sixth attempt on either route is 429: the bucket is shared.
    let response = pair(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_rate_limited(response).await;
    let response = sign_in(
        &host,
        host.client(),
        json!({ "client": "web", "password": PASSWORD }),
    )
    .await;
    assert_rate_limited(response).await;

    host.stop().await;
}
