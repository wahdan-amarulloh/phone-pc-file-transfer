//! The mDNS advertiser at seam 1 (issue #75): the Host core's control face
//! reports the service identity of a running Host, and the live tests below
//! resolve it over real multicast with the same crate's browse side.
//!
//! The tests in two groups:
//!
//! - The always-run tests assert the non-multicast behaviour through the
//!   control face: the advertised identity (service type, instance name,
//!   bound port, `proto` and `host` TXT values), withdrawal on Stop, the
//!   re-advertised port after a Stop → Start cycle, and that a second Start
//!   while running neither rebinds nor re-registers.
//! - The `#[ignore]`d tests browse `_ppft._tcp.local.` on the local network.
//!   Multicast can be unavailable or filtered (CI, some VPNs and firewalls),
//!   so they do not run by default: run them locally with `just mdns-live`,
//!   which also serializes them because they share the machine name.

mod harness;

use std::time::Duration;

use harness::TestHost;
use host_core::{
    AdvertisementStatus, BindSpec, PROTOCOL_VERSION, SERVICE_TYPE, TXT_HOST, TXT_PROTO,
};
use mdns_sd::{instance_name_unescaped, ResolvedService, ServiceDaemon, ServiceEvent};

/// How long a live browse may take to resolve the Host's service.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a live browse stays silent before the test accepts that the
/// advertisement is gone.
const ABSENCE_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn start_advertises_the_bound_port_and_protocol_identity() {
    let mut host = TestHost::new();
    assert!(
        host.advertisement().is_none(),
        "a stopped Host advertises nothing"
    );

    let bound = host.start_on(BindSpec::all_interfaces()).await;
    let advertisement = host
        .advertisement()
        .expect("a running Host reports its mDNS advertisement on the control face");

    assert_eq!(
        advertisement.service_type, SERVICE_TYPE,
        "the service type is the documented one (docs/host-api.md §13)"
    );
    assert_eq!(
        advertisement.port, bound.port,
        "the SRV port is the port this Start bound, never a cached one"
    );
    assert_eq!(
        advertisement.proto, PROTOCOL_VERSION,
        "the proto TXT record carries the current PROTOCOL_VERSION"
    );
    assert!(
        !advertisement.instance_name.is_empty(),
        "the instance name is the Host's machine name"
    );
    assert_eq!(
        advertisement.host_name, advertisement.instance_name,
        "the host TXT record carries the same machine name"
    );

    // Advertising is best-effort: either the service is registered, or the
    // failure is reported instead of failing Start.
    if let AdvertisementStatus::Failed { error } = &advertisement.status {
        eprintln!("(the advertisement failed in this environment: {error})");
    }

    let response = host
        .client()
        .get(format!("http://127.0.0.1:{}/", bound.port))
        .send()
        .await
        .expect("GET / reaches the started Host");
    assert_eq!(
        response.status(),
        200,
        "Start serves the HTTP face whether or not advertising succeeded"
    );

    host.stop().await;
    assert!(
        host.advertisement().is_none(),
        "Stop withdraws the advertisement along with the listener"
    );
}

#[tokio::test]
async fn loopback_bind_is_not_advertised() {
    let mut host = TestHost::new();
    host.start().await;

    assert!(
        host.advertisement().is_none(),
        "a loopback-only Host is not reachable on the LAN, so it is not advertised"
    );

    host.stop().await;
}

#[tokio::test]
async fn restart_advertises_the_newly_bound_port() {
    // Hold the preferred port on every interface, so this Start must fall
    // back to another port (issue #41).
    let occupied = tokio::net::TcpListener::bind(("0.0.0.0", 0))
        .await
        .expect("the dummy listener holds a free preferred port");
    let preferred = occupied
        .local_addr()
        .expect("the dummy listener reports its address")
        .port();

    let mut host = TestHost::new();
    let first = host
        .start_on(BindSpec::AllInterfaces {
            preferred_port: preferred,
        })
        .await;
    assert_ne!(first.port, preferred, "the busy preferred port is skipped");

    let advertisement = host
        .advertisement()
        .expect("the fallback binding is advertised");
    assert_eq!(
        advertisement.port, first.port,
        "the advertisement carries the fallback port this Start bound"
    );

    host.stop().await;
    drop(occupied);

    // Once the preferred port is free, the next Start binds it, and the
    // advertisement follows the newly bound port instead of a cached one.
    let second = host
        .start_on(BindSpec::AllInterfaces {
            preferred_port: preferred,
        })
        .await;
    assert_eq!(
        second.port, preferred,
        "the freed preferred port is bound again"
    );

    let advertisement = host
        .advertisement()
        .expect("the restarted Host is advertised again");
    assert_eq!(
        advertisement.port, preferred,
        "the re-advertisement carries the newly bound port, not the old fallback"
    );

    host.stop().await;
}

#[tokio::test]
async fn second_start_while_running_does_not_re_register() {
    let mut host = TestHost::new();

    let first = host.start_on(BindSpec::all_interfaces()).await;
    let advertisement = host
        .advertisement()
        .expect("the first Start advertises the Host");

    // Even a different bind spec reports the running binding without
    // rebinding; the same Start must not re-register the service either.
    let second = host.start_on(BindSpec::Loopback).await;
    assert_eq!(second, first, "a second Start reports the same binding");

    let after = host
        .advertisement()
        .expect("the advertisement survives a second Start");
    assert_eq!(
        after.port, advertisement.port,
        "a second Start while running does not re-register the service"
    );
    assert_eq!(after.instance_name, advertisement.instance_name);

    host.stop().await;
}

/// Browses [`SERVICE_TYPE`] on `daemon` until the Host's instance resolves
/// with `port`, ignoring resolutions of the same instance name that carry
/// another (stale) port. `None` when nothing matched within `timeout`.
async fn resolve_host_service(
    daemon: &ServiceDaemon,
    instance_name: &str,
    port: u16,
    timeout: Duration,
) -> Option<ResolvedService> {
    let receiver = daemon.browse(SERVICE_TYPE).expect("the browse starts");
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let event = tokio::time::timeout_at(deadline, receiver.recv_async())
            .await
            .ok()?
            .ok()?;
        if let ServiceEvent::ServiceResolved(service) = event {
            if instance_name_unescaped(&service.fullname) == instance_name && service.port == port {
                return Some(*service);
            }
        }
    }
}

/// Browses [`SERVICE_TYPE`] on `daemon` for `instance_name` and panics when
/// it resolves within `timeout`: the ticket's "a resolver finds nothing".
async fn assert_host_service_is_gone(
    daemon: &ServiceDaemon,
    instance_name: &str,
    timeout: Duration,
) {
    let receiver = daemon.browse(SERVICE_TYPE).expect("the browse starts");
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let Ok(remaining) = tokio::time::timeout_at(deadline, receiver.recv_async()).await else {
            return;
        };
        if let Ok(ServiceEvent::ServiceResolved(service)) = remaining {
            assert!(
                instance_name_unescaped(&service.fullname) != instance_name,
                "the Host's service resolved after Stop: {} on port {}",
                service.fullname,
                service.port
            );
        }
    }
}

#[tokio::test]
#[ignore = "live mDNS: needs multicast on this machine (not CI); run with `just mdns-live`"]
async fn live_browse_resolves_the_service_and_stop_withdraws_it() {
    let browser = ServiceDaemon::new().expect("the test's mDNS browser starts");

    let mut host = TestHost::new();
    let bound = host.start_on(BindSpec::all_interfaces()).await;
    let advertisement = host
        .advertisement()
        .expect("the running Host advertises on the control face");
    assert!(
        matches!(advertisement.status, AdvertisementStatus::Registered),
        "the service is registered, got {:?}",
        advertisement.status
    );

    let resolved = resolve_host_service(
        &browser,
        &advertisement.instance_name,
        bound.port,
        RESOLVE_TIMEOUT,
    )
    .await
    .expect("a browse on this machine resolves the Host's service within the timeout");
    assert_eq!(resolved.ty_domain, SERVICE_TYPE);
    assert_eq!(resolved.port, bound.port, "the SRV port is the bound port");

    let proto = PROTOCOL_VERSION.to_string();
    assert_eq!(
        resolved.get_property_val_str(TXT_PROTO),
        Some(proto.as_str()),
        "the proto TXT record carries the protocol version"
    );
    assert_eq!(
        resolved.get_property_val_str(TXT_HOST),
        Some(advertisement.host_name.as_str()),
        "the host TXT record carries the machine name"
    );

    host.stop().await;

    assert_host_service_is_gone(&browser, &advertisement.instance_name, ABSENCE_TIMEOUT).await;
    let _ = browser.shutdown();
}

#[tokio::test]
#[ignore = "live mDNS: needs multicast on this machine (not CI); run with `just mdns-live`"]
async fn live_restart_advertises_the_new_port_and_a_second_start_does_not_duplicate() {
    let browser = ServiceDaemon::new().expect("the test's mDNS browser starts");

    // Hold the preferred port so the first Start falls back to another port.
    let occupied = tokio::net::TcpListener::bind(("0.0.0.0", 0))
        .await
        .expect("the dummy listener holds a free preferred port");
    let preferred = occupied
        .local_addr()
        .expect("the dummy listener reports its address")
        .port();

    let mut host = TestHost::new();
    let first = host
        .start_on(BindSpec::AllInterfaces {
            preferred_port: preferred,
        })
        .await;
    let advertisement = host
        .advertisement()
        .expect("the fallback binding is advertised");

    let resolved = resolve_host_service(
        &browser,
        &advertisement.instance_name,
        first.port,
        RESOLVE_TIMEOUT,
    )
    .await
    .expect("the LAN browse resolves the service on the fallback port");
    assert_eq!(resolved.port, first.port);

    // A second Start while running neither rebinds nor re-registers: the one
    // service instance keeps answering on the first port.
    let again = host.start_on(BindSpec::all_interfaces()).await;
    assert_eq!(again, first, "a second Start reports the same binding");
    resolve_host_service(
        &browser,
        &advertisement.instance_name,
        first.port,
        RESOLVE_TIMEOUT,
    )
    .await
    .expect("the original registration is still the one answering");

    host.stop().await;
    drop(occupied);

    // After Stop → Start on the freed preferred port, the advertisement
    // carries the newly bound port, never the cached fallback.
    let second = host
        .start_on(BindSpec::AllInterfaces {
            preferred_port: preferred,
        })
        .await;
    assert_eq!(
        second.port, preferred,
        "the freed preferred port is bound again"
    );

    let re_resolved = resolve_host_service(
        &browser,
        &advertisement.instance_name,
        preferred,
        RESOLVE_TIMEOUT,
    )
    .await
    .expect("the LAN browse resolves the service on the newly bound port");
    assert_eq!(
        re_resolved.port, preferred,
        "the re-advertisement carries the newly bound port"
    );

    host.stop().await;
    let _ = browser.shutdown();
}
