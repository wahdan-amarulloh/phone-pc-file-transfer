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
use host_core::{BindSpec, NetworkAdapter, DEFAULT_PORT, PORT_FALLBACK_ATTEMPTS};

/// A fixed adapter list for the injected enumerator, in the given (index) order.
fn adapters(list: &[(u32, &str, &str)]) -> Vec<NetworkAdapter> {
    list.iter()
        .map(|(index, name, ip)| NetworkAdapter {
            index: *index,
            name: (*name).to_string(),
            ipv4: ip.parse().expect("a valid IPv4 literal in the fixture"),
        })
        .collect()
}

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
        "GET / serves the embedded Web Client page, got: {page}"
    );
    // The real page carries the join, pending and connected elements of the
    // no-password flow (issue #47) plus the password and QR-token elements of
    // #59, all in the markup the Host serves even before the page's JavaScript
    // runs. Their visibility is page state, not server state, and the page's
    // own behavior is a manual checklist.
    for element in [
        "id=\"join\"",
        "id=\"pending\"",
        "id=\"connected\"",
        "id=\"password-form\"",
        "type=\"password\"",
        "id=\"password-submit\"",
        "id=\"password-error\"",
        "id=\"rate-limited\"",
        "id=\"token-fallback\"",
    ] {
        assert!(
            page.contains(element),
            "the Web Client page has the {element} element, got: {page}"
        );
    }
    // The connected view also carries the browse markup of issue #120: the
    // Shared Folders section with its roots list, the listing section for one
    // folder level, a breadcrumb/back control and the inline error element.
    for element in [
        "id=\"browse\"",
        "id=\"roots\"",
        "id=\"listing\"",
        "id=\"listing-entries\"",
        "id=\"breadcrumb-back\"",
        "id=\"browse-error\"",
    ] {
        assert!(
            page.contains(element),
            "the Web Client page has the browse {element} element, got: {page}"
        );
    }

    // The tracked, resumable download path of issue #121: a page-managed
    // downloads section with its list and a live status region, served even
    // before the page's JavaScript runs. The resume contract itself
    // (Range/If-Range/Content-Range, docs/host-api.md §5.3) is asserted on
    // the Host side by `api_files.rs` and checked on the page by the manual
    // `(M1, #121)` checklist in docs/roadmap.md.
    for element in [
        "id=\"tracked-downloads\"",
        "id=\"tracked-title\"",
        "id=\"tracked-list\"",
        "id=\"tracked-status\"",
    ] {
        assert!(
            page.contains(element),
            "the Web Client page has the tracked-download {element} element, got: {page}"
        );
    }
    // The Host-driven download progress panel of issue #122: the browse view
    // carries a Host transfers section, fed by the Progress Feed
    // (docs/host-api.md §8.3) rather than by the page's own counters. Its
    // section, title and list are served before the page's JavaScript runs;
    // the event handling itself is checked by the manual `(M1, #122)`
    // checklist in docs/roadmap.md, and the feed route by `api_events.rs`.
    for element in [
        "id=\"host-transfers\"",
        "id=\"host-transfers-title\"",
        "id=\"host-transfers-list\"",
    ] {
        assert!(
            page.contains(element),
            "the Web Client page has the Host-transfer {element} element, got: {page}"
        );
    }
    // The panel follows the Session's Progress Feed: the served markup names
    // the contract's `/api/events` in the panel's `data-feed-url` attribute,
    // which the page's script reads when it opens the feed, and the STRINGS
    // table names its title, like every other label.
    for marker in [
        "data-feed-url=\"/api/events\"",
        "hostTransfers: \"Host transfers\"",
    ] {
        assert!(
            page.contains(marker),
            "the Web Client page carries the Progress Feed {marker} marker, got: {page}"
        );
    }
    // The counts are announced through a polite live region, never only
    // shown: #tracked-status is that one region (design §7), so the polite
    // attribute sits on it, not somewhere else on the page.
    assert!(
        page.contains(
            "<p id=\"tracked-status\" class=\"visually-hidden\" role=\"status\" aria-live=\"polite\">"
        ),
        "the Web Client page's #tracked-status is the polite live region, got: {page}"
    );
    // The per-row action lives in the design's `⋯` action sheet (design
    // §3/§4), opened by a button carrying the popup contract, and §7's
    // visible focus ring and §8's live announcements are all on the page.
    for marker in [
        "id=\"action-sheet\"",
        "aria-haspopup",
        "aria-expanded",
        ":focus-visible",
        "var(--focus-ring)",
        "{name} paused",
        "{name} resumed",
        "{name} downloaded",
        "{name} failed: {message}",
        "{name}, {pct} percent",
    ] {
        assert!(
            page.contains(marker),
            "the Web Client page carries the {marker} marker, got: {page}"
        );
    }

    // The browse view toggles #roots with the hidden attribute alone
    // (showBrowse in the page's script), and #roots sets `display: grid` by
    // id, which outranks a bare `[hidden]` rule. So the served stylesheet
    // must carry the explicit override that actually hides the list while a
    // folder level is open.
    assert!(
        page.contains("#roots[hidden]"),
        "the Web Client page hides #roots when it carries the hidden attribute, got: {page}"
    );

    // showBrowse is only ever called with "roots" and "listing": the Shared
    // Folders title must not be a third, never-entered sub-state, which would
    // leave it hidden forever. Its visibility rides on the roots state.
    assert!(
        !page.contains("\"rootsTitle\""),
        "the Web Client page's showBrowse has no unused rootsTitle sub-state, got: {page}"
    );
    assert!(
        page.contains("view.rootsTitle.hidden = state !== \"roots\""),
        "the Web Client page shows the Shared Folders title only on the roots state, got: {page}"
    );

    // Spec item 79: every user-facing label lives in the page's STRINGS
    // object and is applied by its script, so the served markup carries no
    // hard-coded aria-label (the static <title> is the page title, not a
    // label).
    assert!(
        !page.contains("aria-label=\""),
        "the Web Client page's markup carries no hard-coded aria-label, got: {page}"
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
    let bound = host.start_on(BindSpec::all_interfaces()).await;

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
async fn all_interfaces_starts_on_a_chosen_preferred_port_and_falls_back_from_it() {
    // Hold a discovered port on every interface, so the Host must fall back
    // from it; the port is chosen by the OS and stays busy for the whole test.
    let occupied = tokio::net::TcpListener::bind(("0.0.0.0", 0))
        .await
        .expect("the dummy listener holds a free preferred port");
    let preferred = occupied
        .local_addr()
        .expect("the dummy listener reports its address")
        .port();

    let mut host = TestHost::new();
    let bound = host
        .start_on(BindSpec::AllInterfaces {
            preferred_port: preferred,
        })
        .await;

    assert_eq!(
        bound.ip,
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        "AllInterfaces binds 0.0.0.0"
    );
    assert_ne!(
        bound.port, preferred,
        "the chosen preferred port is busy, so the Host falls back"
    );
    assert!(
        bound.port > preferred && bound.port <= preferred + PORT_FALLBACK_ATTEMPTS,
        "the fallback walks upward from the chosen preferred port, got {}",
        bound.port
    );

    let response = host
        .client()
        .get(format!("http://127.0.0.1:{}/", bound.port))
        .send()
        .await
        .expect("the Host answers on the fallback port");
    assert_eq!(response.status(), 200);

    // Once the chosen port is free again, the Host starts right on it.
    host.stop().await;
    drop(occupied);
    let rebound = host
        .start_on(BindSpec::AllInterfaces {
            preferred_port: preferred,
        })
        .await;
    assert_eq!(
        rebound.port, preferred,
        "the chosen preferred port is bound once it is free"
    );

    host.stop().await;
}

#[tokio::test]
async fn start_while_running_returns_the_current_bound_address_without_rebinding() {
    let mut host = TestHost::new();

    let first = host.start_on(BindSpec::Loopback).await;
    // Even a different spec reports the running binding instead of rebinding.
    let second = host.start_on(BindSpec::all_interfaces()).await;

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

#[tokio::test]
async fn list_adapters_returns_the_injected_adapters_with_names_and_ipv4() {
    let list = adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]);
    let mut host = TestHost::with_enumerator(move || Ok(list.clone()));
    host.start().await;

    let reported = host
        .list_adapters()
        .expect("the injected enumerator succeeds");

    assert_eq!(reported.len(), 2, "both injected adapters are reported");
    assert_eq!(reported[0].name, "Ethernet");
    assert_eq!(reported[0].ipv4, Ipv4Addr::new(192, 168, 1, 5));
    assert_eq!(reported[1].name, "vEthernet");
    assert_eq!(reported[1].ipv4, Ipv4Addr::new(10, 0, 0, 2));

    host.stop().await;
}

#[tokio::test]
async fn list_adapters_excludes_loopback_and_link_local() {
    let list = adapters(&[
        (1, "Ethernet", "192.168.1.5"),
        (2, "Loopback", "127.0.0.1"),
        (3, "Link-local", "169.254.10.7"),
        (4, "Wi-Fi", "10.0.0.2"),
    ]);
    let mut host = TestHost::with_enumerator(move || Ok(list.clone()));
    host.start().await;

    let names: Vec<String> = host
        .list_adapters()
        .expect("the injected enumerator succeeds")
        .into_iter()
        .map(|adapter| adapter.name)
        .collect();

    assert_eq!(
        names,
        vec!["Ethernet".to_string(), "Wi-Fi".to_string()],
        "loopback and link-local adapters are excluded from the picker"
    );

    host.stop().await;
}

#[tokio::test]
async fn default_adapter_selects_the_first_rfc1918_private_adapter() {
    let list = adapters(&[
        (1, "Ethernet", "192.168.1.5"),
        (5, "vEthernet", "10.0.0.2"),
        (9, "VPN", "172.20.10.3"),
    ]);
    let mut host = TestHost::with_enumerator(move || Ok(list.clone()));
    let bound = host.start_on(BindSpec::Loopback).await;

    let reported = host
        .list_adapters()
        .expect("the injected enumerator succeeds");
    let selection = host_core::default_adapter(&reported).expect("a default adapter exists");

    assert_eq!(
        selection.adapter.ipv4,
        Ipv4Addr::new(192, 168, 1, 5),
        "the first private adapter by index is the default"
    );
    assert!(
        selection.is_private_lan,
        "the default is a private-LAN address"
    );

    let url = host
        .url_for(&selection.adapter)
        .expect("the Host is running, so it composes a URL");
    assert_eq!(
        url,
        format!("http://192.168.1.5:{}", bound.port),
        "the URL uses the chosen adapter's IPv4 and the bound port (#41)"
    );

    host.stop().await;
}

#[tokio::test]
async fn default_adapter_falls_back_when_no_private_lan_exists() {
    let list = adapters(&[(1, "Public", "8.8.8.8"), (2, "Loopback", "127.0.0.1")]);
    let mut host = TestHost::with_enumerator(move || Ok(list.clone()));
    host.start().await;

    let reported = host
        .list_adapters()
        .expect("the injected enumerator succeeds");
    let selection =
        host_core::default_adapter(&reported).expect("the fallback still picks an adapter");

    assert_eq!(
        selection.adapter.ipv4,
        Ipv4Addr::new(8, 8, 8, 8),
        "with no private adapter, the first enumerable adapter is the default"
    );
    assert!(
        !selection.is_private_lan,
        "the result surfaces that there is no obvious private-LAN address"
    );

    host.stop().await;
}

#[tokio::test]
async fn selecting_a_different_adapter_changes_only_the_composed_url() {
    let list = adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]);
    let mut host = TestHost::with_enumerator(move || Ok(list.clone()));
    let bound = host.start_on(BindSpec::Loopback).await;

    let reported = host
        .list_adapters()
        .expect("the injected enumerator succeeds");
    let url_a = host.url_for(&reported[0]).expect("running");
    let url_b = host.url_for(&reported[1]).expect("running");

    assert_eq!(url_a, format!("http://192.168.1.5:{}", bound.port));
    assert_eq!(url_b, format!("http://10.0.0.2:{}", bound.port));
    assert_ne!(url_a, url_b, "different adapters compose different URLs");
    assert!(
        url_a.ends_with(&format!(":{}", bound.port))
            && url_b.ends_with(&format!(":{}", bound.port)),
        "both URLs reuse the single bound port; the bind never changes"
    );

    host.stop().await;
}

#[test]
fn default_adapter_breaks_private_ties_by_adapter_index() {
    // The vec order is reversed relative to adapter index, so "first in the
    // list" and "first by index" disagree; the index decides.
    let list = adapters(&[
        (9, "VPN", "10.0.0.2"),
        (1, "Ethernet", "192.168.1.5"),
        (5, "vEthernet", "172.20.10.3"),
    ]);

    let selection = host_core::default_adapter(&list).expect("a default exists");

    assert_eq!(selection.adapter.index, 1, "the lowest index wins the tie");
    assert_eq!(selection.adapter.ipv4, Ipv4Addr::new(192, 168, 1, 5));
    assert!(selection.is_private_lan);
}

#[test]
fn is_private_lan_recognizes_only_the_three_rfc1918_ranges() {
    let private = |ip: [u8; 4]| {
        NetworkAdapter {
            index: 0,
            name: String::new(),
            ipv4: ip.into(),
        }
        .is_private_lan()
    };

    assert!(private([10, 0, 0, 2]), "10/8");
    assert!(private([10, 255, 255, 255]), "10/8 upper bound");
    assert!(private([172, 16, 0, 1]), "172.16/12 lower bound");
    assert!(private([172, 20, 10, 3]), "172.16/12 middle");
    assert!(private([172, 31, 255, 255]), "172.16/12 upper bound");
    assert!(private([192, 168, 1, 5]), "192.168/16");

    assert!(!private([172, 15, 255, 255]), "just below 172.16/12");
    assert!(!private([172, 32, 0, 1]), "just above 172.16/12");
    assert!(!private([8, 8, 8, 8]), "public");
    assert!(!private([169, 254, 1, 1]), "link-local is not private");
    assert!(!private([127, 0, 0, 1]), "loopback is not private");
}
