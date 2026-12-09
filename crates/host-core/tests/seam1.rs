//! Seam 1: the Host core's public interface, in-process on an ephemeral port
//! with temporary Shared Folders and a temporary Receive Folder.
//!
//! These tests drive the control face (Start/Stop) and speak the network face
//! like a Web Client: an HTTP client that keeps a cookie jar across requests.
//! Later slices add the `/api` routes and reuse the same harness.

mod harness;

use harness::TestHost;

#[tokio::test]
async fn start_serves_the_web_client_page_over_http() {
    let mut host = TestHost::new();

    // The harness runs the Host with a temporary Shared Folder and a
    // temporary Receive Folder, so later slices test against real roots.
    assert!(host.shared_folder().is_dir());
    assert!(host.receive_folder().is_dir());

    host.start().await;
    let url = host.url().to_string();

    let response = host
        .client()
        .get(format!("{url}/"))
        .send()
        .await
        .expect("GET / reaches the started Host");

    assert_eq!(response.status(), 200, "GET / returns 200");
    assert_eq!(
        response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "GET / carries Cache-Control: no-store (docs/host-api.md)"
    );

    let page = response.text().await.expect("GET / returns a body");
    assert!(
        page.contains("<!doctype html>"),
        "GET / serves the embedded placeholder page, got: {page}"
    );

    host.stop().await;
}

#[tokio::test]
async fn stop_releases_the_port() {
    let mut host = TestHost::new();
    let url = host.start().await;

    let response = host
        .client()
        .get(format!("{url}/"))
        .send()
        .await
        .expect("GET / reaches the started Host before Stop");
    assert_eq!(response.status(), 200);

    host.stop().await;

    assert!(
        host.client().get(format!("{url}/")).send().await.is_err(),
        "a stopped Host no longer answers at {url}"
    );
}

#[tokio::test]
async fn start_after_stop_works() {
    let mut host = TestHost::new();

    let first_url = host.start().await;
    let first = host
        .client()
        .get(format!("{first_url}/"))
        .send()
        .await
        .expect("the first Start serves GET /");
    assert_eq!(first.status(), 200);

    host.stop().await;

    let second_url = host.start().await;
    assert_ne!(
        first_url, second_url,
        "Start after Stop binds a new ephemeral port"
    );

    let second = host
        .client()
        .get(format!("{second_url}/"))
        .send()
        .await
        .expect("the restarted Host serves GET /");
    assert_eq!(second.status(), 200);

    host.stop().await;
}
