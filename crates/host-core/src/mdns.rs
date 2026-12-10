//! The mDNS advertiser (issue #75): the Host half of discovery (#22).
//!
//! While the network face is bound on all interfaces, the Host advertises a
//! service the Companion App can browse for (#76). The identity is a contract,
//! recorded in `docs/host-api.md` §13:
//!
//! - service type [`SERVICE_TYPE`] (`_ppft._tcp.local.`)
//! - instance name: the machine name, unique per Host on the LAN
//! - SRV port: the port the current `start` bound, never a cached one
//! - TXT records: `proto=<PROTOCOL_VERSION>` and `host=<machine name>`
//!
//! Advertising is best-effort: a failure (firewall, no multicast route, name
//! already taken) is reported on the control face and logged, and Start still
//! succeeds — discovery is the app's fallback ladder, not a Host requirement.

use std::net::Ipv4Addr;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceInfo};

use crate::PROTOCOL_VERSION;

/// The mDNS service type the Host advertises (`docs/host-api.md` §13).
pub const SERVICE_TYPE: &str = "_ppft._tcp.local.";
/// The TXT key carrying the Host's [`PROTOCOL_VERSION`].
pub const TXT_PROTO: &str = "proto";
/// The TXT key carrying the Host's machine name.
pub const TXT_HOST: &str = "host";

/// The mDNS service identity of a running Host, as the control face reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertisement {
    /// The service type, always [`SERVICE_TYPE`].
    pub service_type: String,
    /// The instance name: the Host's machine name.
    pub instance_name: String,
    /// The SRV port: the port the current `start` bound (issue #41).
    pub port: u16,
    /// The IPv4 address carried in the A record: the default adapter
    /// selection, the same address the Connection screen shows.
    pub ipv4: Ipv4Addr,
    /// The `proto` TXT value, [`PROTOCOL_VERSION`].
    pub proto: u32,
    /// The `host` TXT value: the machine name.
    pub host_name: String,
    /// Whether the service reached the LAN (see [`AdvertisementStatus`]).
    pub status: AdvertisementStatus,
}

/// Whether the advertisement reached the LAN ([`Advertisement`]'s best-effort
/// rule).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdvertisementStatus {
    /// The service is registered and announced on the LAN.
    Registered,
    /// The registration failed (firewall, multicast route, name conflict);
    /// the Host still serves, and discovery is unavailable.
    Failed { error: String },
}

/// The Host's machine name: the mDNS instance name and `host` TXT value.
pub fn machine_name() -> String {
    let name = gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_string();
    if name.is_empty() {
        "ppft-host".to_string()
    } else {
        name
    }
}

/// A registered mDNS service plus the daemon that announced it.
pub(crate) struct Advertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertiser {
    /// Registers the Host's service with a fresh mDNS daemon.
    pub(crate) fn advertise(machine_name: &str, ipv4: Ipv4Addr, port: u16) -> Result<Self, String> {
        let daemon = ServiceDaemon::new().map_err(|error| error.to_string())?;
        let properties = [
            (TXT_PROTO, PROTOCOL_VERSION.to_string()),
            (TXT_HOST, machine_name.to_string()),
        ];
        let service = ServiceInfo::new(
            SERVICE_TYPE,
            machine_name,
            &format!("{machine_name}.local."),
            ipv4.to_string(),
            port,
            &properties[..],
        )
        .map_err(|error| error.to_string())?;

        daemon
            .register(service.clone())
            .map_err(|error| error.to_string())?;
        Ok(Self {
            daemon,
            fullname: service.get_fullname().to_string(),
        })
    }

    /// Withdraws the service (goodbye packets) and stops the daemon.
    ///
    /// Blocks until the daemon has processed the withdrawal, so a following
    /// `start` re-announces cleanly instead of racing the goodbye.
    pub(crate) fn withdraw(self) {
        if let Ok(receiver) = self.daemon.unregister(&self.fullname) {
            let _ = receiver.recv_timeout(Duration::from_secs(2));
        }
        let _ = self.daemon.shutdown();
    }
}
