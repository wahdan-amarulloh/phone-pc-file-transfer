//! Seam 1: the Host core's public interface, in-process on a loopback
//! ephemeral port with temporary Shared Folders and a temporary Receive Folder.
//!
//! These tests drive the control face (Start/Stop) and speak the network face
//! like a Web Client: an HTTP client that keeps a cookie jar across requests.
//! Later slices add the `/api` routes and reuse the same harness. Bind and
//! fallback behaviour asserts the reported bound address on the control face,
//! plus reachability on the network face — never the Host's internals.

mod harness;

use std::net::{IpAddr, Ipv4Addr};

use harness::TestHost;
use host_core::{BindSpec, DEFAULT_PORT, PORT_FALLBACK_ATTEMPTS};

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

#[tokio::test]
async fn loopback_binds_an_ephemeral_port_reachable_on_loopback() {
    let mut host = TestHost::new();

    let bound = host.start_on(BindSpec::Loopback).await;

    assert_eq!(
        bound.ip,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        "Loopback binds 127.0.0.1"
    );
    assert_ne!(bound.port, 0, "the OS chose a concrete ephemeral port");

    let response = host
        .client()
        .get(format!("http://127.0.0.1:{}/", bound.port))
        .send()
        .await
        .expect("the loopback Host answers on 127.0.0.1");
    assert_eq!(response.status(), 200, "GET / returns 200 on loopback");

    host.stop().await;
}

#[tokio::test]
async fn all_interfaces_takes_the_next_free_port_when_the_preferred_port_is_busy() {
    // Hold the preferred port on every interface, so the Host cannot use it.
    let occupied = tokio::net::TcpListener::bind(("0.0.0.0", DEFAULT_PORT))
        .await
        .expect("the dummy listener occupies the preferred port");

    let mut host = TestHost::new();
    let bound = host.start_on(BindSpec::AllInterfaces).await;

    assert_eq!(
        bound.ip,
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        "AllInterfaces binds 0.0.0.0"
    );
    assert_ne!(
        bound.port, DEFAULT_PORT,
        "Start succeeds on another port instead of failing"
    );
    assert!(
        (DEFAULT_PORT..=DEFAULT_PORT + PORT_FALLBACK_ATTEMPTS).contains(&bound.port),
        "the next free port upward (bounded attempts) is chosen, got {}",
        bound.port
    );

    let response = host
        .client()
        .get(format!("http://127.0.0.1:{}/", bound.port))
        .send()
        .await
        .expect("the Host answers on the fallback port");
    assert_eq!(
        response.status(),
        200,
        "GET / returns 200 on the fallback port"
    );

    drop(occupied);
    host.stop().await;
}

#[tokio::test]
async fn start_while_running_returns_the_current_bound_address_without_rebinding() {
    let mut host = TestHost::new();

    let first = host.start_on(BindSpec::Loopback).await;
    // Even a different spec reports the running binding instead of rebinding.
    let second = host.start_on(BindSpec::AllInterfaces).await;

    assert_eq!(second, first, "a second Start reports the same binding");

    let response = host
        .client()
        .get(format!("{}/", first.url()))
        .send()
        .await
        .expect("the Host still serves after a second Start");
    assert_eq!(response.status(), 200);

    host.stop().await;
}
