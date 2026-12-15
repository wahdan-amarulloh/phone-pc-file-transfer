//! Host core: the UI-free heart of the Host application.
//!
//! It must never depend on the window toolkit (see docs/adr/0003). Planned parts:
//! the HTTP + WebSocket server, Sessions and Devices, Pairing and authentication,
//! Shared Folder access with path canonicalization, the Transfer engine (queue,
//! resume, Partials, naming, integrity), Offers, the persisted settings store
//! (Shared Folders, Receive Folder, concurrency, start-on-launch), and the mDNS
//! advertiser.
//!
//! Its public interface has two faces: a network face for clients and a control
//! face for the window and for tests (see docs/spec.md, "Testing Decisions").

mod api;
mod companion_devices;
mod mdns;
mod password;
mod path_safety;
mod settings;

pub use mdns::{machine_name, Advertisement, AdvertisementStatus};
pub use mdns::{SERVICE_TYPE, TXT_HOST, TXT_PROTO};
pub use settings::{default_app_data_dir, APP_DATA_ENV, DEFAULT_CONCURRENCY};

use mdns::Advertiser;
use settings::Settings;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Protocol version carried in the Companion App handshake.
/// Bump it on any incompatible change to the control or byte-moving protocol.
pub const PROTOCOL_VERSION: u32 = 1;

/// The router type behind the network face; the stack choice is recorded in ADR 0005.
pub type HttpRouter = axum::Router;

/// The port the Host prefers when it binds all interfaces.
///
/// Per `docs/spec.md` the default port is fixed and in the high range, with
/// automatic fallback if busy. It sits above the privileged range so the Host
/// needs no elevation, and below the dynamic range so it is stable across runs.
pub const DEFAULT_PORT: u16 = 45152;

/// How many ports above the preferred port the Host tries before it falls back
/// to an OS-chosen ephemeral port.
pub const PORT_FALLBACK_ATTEMPTS: u16 = 10;

/// A pending Pairing request as the control face lists it (issue #78): what
/// the Host user needs to judge the request — its id, browser family, remote
/// address, derived display name and the time it was asked — in arrival order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPairingRequest {
    /// The opaque, URL-safe id that is also the poll secret.
    pub pairing_request_id: String,
    /// The browser family (e.g. `"Chrome"`, `"Firefox"`).
    pub browser: String,
    /// The remote socket address the request came from.
    pub remote_addr: String,
    /// The display name derived for the Device-to-be.
    pub display_name: String,
    /// When the request was held, in milliseconds since the Unix epoch.
    pub asked_ms: u64,
}

/// An error from approving or denying a Pairing request by id (issue #78):
/// the id is unknown, or the request is already approved, denied or expired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingActionError {
    /// The `pairing_request_id` does not match any held request.
    NotFound,
    /// The request is already approved, denied or expired.
    AlreadyResolved,
}

impl std::fmt::Display for PairingActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("the pairing request id is unknown"),
            Self::AlreadyResolved => f.write_str("the pairing request is already resolved"),
        }
    }
}

impl std::error::Error for PairingActionError {}

/// A Pairing Token as the control face reports it (issue #58): the single-use,
/// short-lived secret in the QR code that admits a Device when a password is
/// set. The window puts `token` in the QR (`?pair_token=…`) and shows the time
/// it `expires_at_ms`, after which the QR is stale and must be regenerated.
///
/// A token exists only while a password is set; it lives in memory for the Host
/// run, is spent on its one successful use, and a Stop clears it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingToken {
    /// The 256-bit random, URL-safe value the QR code carries.
    pub token: String,
    /// When the token stops admitting, in milliseconds since the Unix epoch.
    pub expires_at_ms: u64,
}

/// A connected Device as the control face lists it (issue #79): a Device with a
/// live Session, each carrying its display name, kind and remote address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectedDevice {
    /// The opaque Device id, stable across re-pairs of the same browser
    /// family and remote address.
    pub device_id: String,
    /// The Device's display name, as renamed on the control face.
    pub display_name: String,
    /// The Device's kind: `"web"` or `"companion"`.
    pub kind: String,
    /// The Device's remote address (the client's IP).
    pub remote_addr: String,
}

/// A Transfer row as the control face reports it (issue #88): one Transfer in
/// flight, in either direction.
///
/// `host_to_device` rows are created by `GET` on a Shared Folder file (`HEAD`
/// starts none); `device_to_host` rows are opened by `POST /api/receive`
/// (issue #113). Rows live for the Host run only and carry enough to answer the
/// Transfer object of docs/host-api.md §8.1. `bytes` is the position the row
/// has reached — the range start the Host writes from, or the bytes the Host
/// holds for a Device→Host Partial — and reaches `size` when the row is `done`.
/// A `running` `host_to_device` row holds one of the settings store's
/// concurrency slots (#50); a `device_to_host` row holds none yet — its bytes
/// live in the Partial store and queueing is #12. Queueing, the network
/// listing and cancel are #54.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferRecord {
    /// The opaque Transfer id, minted like every other id; clients may not
    /// parse it (docs/host-api.md §1).
    pub transfer_id: String,
    /// The Transfer direction: `"host_to_device"` or `"device_to_host"`
    /// (docs/host-api.md §8.1).
    pub direction: &'static str,
    /// The file's name under its Shared Folder (or the Device's source name).
    pub name: String,
    /// The name the finished file lands under: the source's name for a
    /// `host_to_device` Transfer, the assigned final name for a Device→Host
    /// Transfer (docs/host-api.md §6.3).
    pub final_name: String,
    /// The normalized destination folder under the Receive Folder for a
    /// Device→Host Transfer; empty at its root (docs/host-api.md §6.3).
    pub final_folder: String,
    /// The file's size in bytes, as the source reported it at request time.
    pub size: u64,
    /// The file position the row has reached, in bytes.
    pub bytes: u64,
    /// The row's state: `"running"`, `"done"`, `"paused"`, `"failed"` or
    /// `"cancelled"` (docs/host-api.md §8.1).
    pub state: &'static str,
    /// Why the row stopped: `"device_offline"` while paused, `"source_changed"`
    /// when failed, `"cancelled_by_user"` when cancelled, and the contract's
    /// other reasons (docs/host-api.md §8.1).
    pub reason: Option<&'static str>,
    /// The id of the Device the Transfer moves bytes with.
    pub device_id: String,
    /// The Folder Transfer group id, `None` for a single-file Transfer
    /// (docs/host-api.md §8.1).
    pub folder_transfer_id: Option<String>,
    /// When the row was created, in milliseconds since the Unix epoch. For a
    /// resumed Device→Host Transfer this is the sidecar's `created_ms`
    /// (docs/host-api.md §6.3).
    pub created_ms: u64,
}

/// An error from renaming or revoking a Device by id (issue #79): the id is
/// unknown, the Device was already revoked, or the persisted Companion Device
/// store could not be saved.
///
/// A store-save failure is its own variant (issue #95), not a `NotFound`
/// fallback: the network face answers 500 `server_error` when a save fails, so
/// the control face must not report a save failure as "no such Device" — the
/// window would otherwise tell the Host user the Device was revoked (or
/// renamed) when it was not. `NotFound` stays the only signal an unknown or
/// already-revoked id gives, exactly as #79's tests pin it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceActionError {
    /// The `device_id` does not match a Device the Host knows.
    NotFound,
    /// The Device was found, but persisting the change to the Companion
    /// Device store failed; NOTHING changed — disk-first (issue #95), the
    /// registry and the store file are both exactly as they were, so the
    /// Device stays connected (or named as before) and its Device Token still
    /// admits. The caller retries the same action.
    StoreSave,
}

impl std::fmt::Display for DeviceActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("the device id is unknown"),
            Self::StoreSave => f.write_str("the Companion Device store could not be saved"),
        }
    }
}

impl std::error::Error for DeviceActionError {}

/// An error from cancelling a Transfer by id on the control face (issue #119):
/// the id is unknown, the Transfer is already terminal, or it is not a running
/// `host_to_device` Transfer and so changes nothing.
///
/// A Transfer the Host user cancels becomes `cancelled` with reason
/// `cancelled_by_user` (docs/host-api.md §8.1); these are the cases where no
/// cancel happens. None of them is a panic, and a row that reports an error is
/// left exactly as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferActionError {
    /// The `transfer_id` does not match any Transfer row the Host holds.
    NotFound,
    /// The Transfer is `done` or `cancelled`. Both are terminal (docs/host-api.md
    /// §8.1), so the completed row is never changed; this is the control face's
    /// counterpart of the contract's `transfer_closed` error. Cancelling twice
    /// answers this for the second call.
    Closed,
    /// The Transfer cannot be cancelled from the control face: a `paused` row
    /// waits for its Device to resume, a `failed` one for its retry, and a
    /// `device_to_host` row is cancelled through its Partial, which is a later
    /// slice. The row is left as it was.
    NotCancellable,
}

impl std::fmt::Display for TransferActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("the transfer id is unknown"),
            Self::Closed => f.write_str("the transfer is already closed"),
            Self::NotCancellable => f.write_str("the transfer cannot be cancelled"),
        }
    }
}

impl std::error::Error for TransferActionError {}

/// Where the Host's network face binds and how it chooses its port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindSpec {
    /// Bind every interface (`0.0.0.0`) on `preferred_port`, trying the next
    /// free port upward ([`PORT_FALLBACK_ATTEMPTS`] attempts) and then an
    /// OS-chosen ephemeral port. This is the default: phones on the local
    /// network reach the Host through whichever adapter the window shows.
    ///
    /// The Connection screen's port field holds the preferred port and applies
    /// it on the next Start, so a running Host is never rebound live. Use
    /// [`BindSpec::all_interfaces()`] for the default preferred port
    /// ([`DEFAULT_PORT`]); [`Default`] does the same.
    AllInterfaces { preferred_port: u16 },
    /// Bind loopback (`127.0.0.1`) on an OS-chosen ephemeral port, so tests run
    /// in-process without a fixed port or network exposure.
    Loopback,
}

impl BindSpec {
    /// Binds all interfaces on [`DEFAULT_PORT`], the Host's default preferred
    /// port. The window and existing code start here.
    pub const fn all_interfaces() -> Self {
        Self::AllInterfaces {
            preferred_port: DEFAULT_PORT,
        }
    }
}

impl Default for BindSpec {
    fn default() -> Self {
        Self::all_interfaces()
    }
}

/// The address and port the Host's network face actually bound.
///
/// The port can differ from the preferred port when that port was busy. A
/// caller composes `http://<adapter-ip>:<bound-port>` for whichever adapter it
/// shows; [`BoundAddr::url`] gives the URL for the bound IP itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundAddr {
    /// The bound IP address (`0.0.0.0` for [`BindSpec::AllInterfaces`]).
    pub ip: std::net::IpAddr,
    /// The bound port.
    pub port: u16,
}

impl BoundAddr {
    /// The base URL for the bound IP and port.
    pub fn url(&self) -> String {
        match self.ip {
            std::net::IpAddr::V4(ip) => format!("http://{ip}:{}", self.port),
            std::net::IpAddr::V6(ip) => format!("http://[{ip}]:{}", self.port),
        }
    }
}

/// A local network adapter the Host can show in its adapter picker: a friendly
/// name, an IPv4 address, and the OS adapter index that gives a stable order.
///
/// Only IPv4 is carried in v1: the default selection considers only IPv4
/// (docs/spec.md), so a non-IPv4 address is not needed to compose a URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkAdapter {
    /// The OS adapter index, used for a deterministic default selection.
    pub index: u32,
    /// The adapter's friendly name, e.g. `Ethernet` or `Wi-Fi`.
    pub name: String,
    /// The adapter's IPv4 address.
    pub ipv4: std::net::Ipv4Addr,
}

impl NetworkAdapter {
    /// Whether the adapter's IPv4 is in an RFC 1918 private range
    /// (`10/8`, `172.16/12` or `192.168/16`): the obvious private-LAN choice.
    pub fn is_private_lan(&self) -> bool {
        let [a, b, ..] = self.ipv4.octets();
        a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
    }
}

/// Removes the adapters the Host must not offer in the picker: loopback and
/// link-local. The enumerator already drops down or disconnected interfaces;
/// this is the deterministic filter the control face re-applies, so an injected
/// list is filtered the same way as a real one.
pub fn usable_adapters(adapters: Vec<NetworkAdapter>) -> Vec<NetworkAdapter> {
    adapters
        .into_iter()
        .filter(|adapter| !adapter.ipv4.is_loopback() && !adapter.ipv4.is_link_local())
        .collect()
}

/// The default adapter selection and whether it is a private-LAN address.
///
/// `is_private_lan` is `false` when no RFC 1918 adapter was available and the
/// Host fell back to the first enumerable adapter, so the window can surface
/// that there is no obvious private-LAN address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterSelection {
    /// The selected adapter.
    pub adapter: NetworkAdapter,
    /// Whether the selected adapter has an RFC 1918 private IPv4 address.
    pub is_private_lan: bool,
}

/// Picks the default adapter: the first RFC 1918 private IPv4 adapter by
/// adapter index, or, when none qualifies, the first enumerable adapter (by
/// index) with `is_private_lan` set to `false`. Returns `None` for an empty list.
pub fn default_adapter(adapters: &[NetworkAdapter]) -> Option<AdapterSelection> {
    if let Some(adapter) = adapters
        .iter()
        .filter(|adapter| adapter.is_private_lan())
        .min_by_key(|adapter| adapter.index)
    {
        return Some(AdapterSelection {
            adapter: adapter.clone(),
            is_private_lan: true,
        });
    }

    adapters
        .iter()
        .min_by_key(|adapter| adapter.index)
        .map(|adapter| AdapterSelection {
            adapter: adapter.clone(),
            is_private_lan: false,
        })
}

/// Supplies the Host's local network adapter list.
///
/// Production uses [`SystemAdapters`]. The Host window and seam-1 tests inject
/// their own enumerator, so default selection and URL composition are
/// deterministic and never touch the real interfaces. A plain `Fn` returning a
/// fixed list is an `AdapterEnumerator` too.
pub trait AdapterEnumerator: Send + Sync {
    /// Enumerates the local adapters, skipping down or disconnected interfaces.
    fn enumerate(&self) -> std::io::Result<Vec<NetworkAdapter>>;
}

impl<F> AdapterEnumerator for F
where
    F: Fn() -> std::io::Result<Vec<NetworkAdapter>> + Send + Sync,
{
    fn enumerate(&self) -> std::io::Result<Vec<NetworkAdapter>> {
        self()
    }
}

/// Supplies the source address the failed-credential rate limiter is keyed by
/// (issue #57).
///
/// Production uses the socket's peer address ([`SocketPeerAddress`]), so one
/// Device's failures never block another on the LAN. A seam-1 test injects its
/// own source: loopback clients all share `127.0.0.1`, and `127.0.0.2` aliasing
/// is unreliable on Windows, so the seam gives two cookie-jar clients distinct
/// addresses without a test-only back door into the Host. The resolver sees the
/// request's `User-Agent` as well as the peer address, so a test can tell its
/// two harness clients apart by the distinct agents the harness already sets.
/// A plain `Fn(SocketAddr, &str) -> String` is a `PeerAddressSource` too.
pub trait PeerAddressSource: Send + Sync {
    /// Returns the source address a credential attempt is counted against.
    fn peer_address(&self, remote: std::net::SocketAddr, user_agent: &str) -> String;
}

impl<F> PeerAddressSource for F
where
    F: Fn(std::net::SocketAddr, &str) -> String + Send + Sync,
{
    fn peer_address(&self, remote: std::net::SocketAddr, user_agent: &str) -> String {
        self(remote, user_agent)
    }
}

/// The production peer-address source: the socket's peer IP, ignoring the
/// User-Agent (issue #57). This is the plain-HTTP source address the contract
/// counts failures against.
#[derive(Clone, Copy, Debug, Default)]
pub struct SocketPeerAddress;

impl PeerAddressSource for SocketPeerAddress {
    fn peer_address(&self, remote: std::net::SocketAddr, _user_agent: &str) -> String {
        remote.ip().to_string()
    }
}

/// The production enumerator: the OS's network interfaces, via `if-addrs`.
///
/// It keeps operationally up IPv4 interfaces and orders them by adapter index.
/// Loopback and link-local are removed by [`usable_adapters`] on the control
/// face, so an injected list is filtered identically.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAdapters;

impl SystemAdapters {
    /// Creates the production adapter enumerator.
    pub fn new() -> Self {
        Self
    }
}

impl AdapterEnumerator for SystemAdapters {
    fn enumerate(&self) -> std::io::Result<Vec<NetworkAdapter>> {
        let mut adapters: Vec<NetworkAdapter> = if_addrs::get_if_addrs()?
            .into_iter()
            .filter(|interface| interface.is_oper_up())
            .filter_map(|interface| {
                let ipv4 = match interface.addr {
                    if_addrs::IfAddr::V4(addr) => addr.ip,
                    if_addrs::IfAddr::V6(_) => return None,
                };
                Some(NetworkAdapter {
                    index: interface.index.unwrap_or(0),
                    name: interface.name,
                    ipv4,
                })
            })
            .collect();

        // A stable order for the deterministic default selection.
        adapters.sort_by_key(|adapter| adapter.index);
        Ok(adapters)
    }
}

/// The Host core's control face: the window and tests drive the server through it.
///
/// A `Host` accepts its runtime (ADR 0005) and runs every task on it, so tests
/// run it headless and the Host window runs it on a background runtime while the
/// GPUI executor stays separate. `start` binds according to a [`BindSpec`] and
/// reports the bound address; `stop` ends the server and releases the port so
/// the same value can be started again.
///
/// The adapter list and the URL for a selected adapter are also on this face
/// ([`Host::list_adapters`] and [`Host::url_for`]); [`default_adapter`] chooses
/// the private-LAN default. The adapter enumerator is injected, so tests pass a
/// fixed list instead of the real interfaces.
///
/// The persisted settings (Shared Folders, Receive Folder, concurrency limit,
/// start-on-launch) live on this face too: the Run State owns the one live
/// value (issue #100), this face loads it from the app-data folder when the Host
/// is constructed and saves it, atomically, on every change. The app-data folder
/// is injectable ([`Host::with_app_data`]), so tests point it at a temporary
/// directory and never touch the real profile.
pub struct Host {
    runtime: tokio::runtime::Handle,
    server: Option<RunningServer>,
    adapters: Box<dyn AdapterEnumerator + Send + Sync>,
    /// The source address the failed-credential rate limiter keys on
    /// (issue #57): the socket peer in production, injectable in a seam-1 test.
    peer_address: std::sync::Arc<dyn PeerAddressSource + Send + Sync>,
    app_data_dir: PathBuf,
    /// The registry shared with the network face: the Approval toggle, the
    /// Device records and the Sessions (issue #77).
    ///
    /// It also owns the committed Settings (issue #100): this face keeps no
    /// second copy, so the file is only the adapter that persists that value.
    ///
    /// Lock order when both are held: `state` before `companion_devices`, never
    /// the reverse (see `api::approve_pairing_request`).
    state: api::SharedRegistry,
    /// The persisted store of known Companion App Devices (issue #92), shared
    /// with the network face.
    ///
    /// Lock order when both are held: `state` before `companion_devices`, never
    /// the reverse (see `api::approve_pairing_request`).
    companion_devices: api::SharedCompanionDevices,
    /// The Progress Feed hub (issue #117), shared with the network face and the
    /// streaming download bodies.
    feed: api::feed::SharedFeed,
}

struct RunningServer {
    bound: BoundAddr,
    task: tokio::task::JoinHandle<()>,
    advertisement: Option<Advertisement>,
    advertiser: Option<Advertiser>,
}

impl Host {
    /// Creates a stopped Host that runs its tasks on `runtime`, enumerating the
    /// real OS network adapters for the adapter picker and keeping its settings
    /// in the user's app-data folder (see [`default_app_data_dir`]).
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self::with_app_data(runtime, default_app_data_dir(), SystemAdapters::new())
    }

    /// Creates a stopped Host that uses `enumerator` for its adapter list and
    /// keeps its settings in the user's app-data folder.
    ///
    /// The window uses [`Host::new`] (real interfaces); seam-1 tests pass a
    /// fixed list so default selection and URL composition are deterministic.
    pub fn with_enumerator<E>(runtime: tokio::runtime::Handle, enumerator: E) -> Self
    where
        E: AdapterEnumerator + 'static,
    {
        Self::with_app_data(runtime, default_app_data_dir(), enumerator)
    }

    /// Creates a stopped Host that keeps its settings in `app_data_dir` and
    /// enumerates adapters through `enumerator`.
    ///
    /// This is the test-facing constructor: a seam-1 test points `app_data_dir`
    /// at a temporary directory and passes a fixed adapter list, so it never
    /// touches the real user profile or the real interfaces. Production uses
    /// [`Host::new`]. A missing or corrupt settings file falls back to the
    /// defaults. Rate limiting keys on the socket's peer address
    /// ([`SocketPeerAddress`]).
    pub fn with_app_data<E>(
        runtime: tokio::runtime::Handle,
        app_data_dir: impl Into<PathBuf>,
        enumerator: E,
    ) -> Self
    where
        E: AdapterEnumerator + 'static,
    {
        Self::assemble(runtime, app_data_dir, enumerator, SocketPeerAddress)
    }

    /// Creates a stopped Host with a custom peer-address source (issue #57).
    ///
    /// Production uses [`SocketPeerAddress`] (the socket's peer IP). A seam-1
    /// test injects its own source so two loopback clients — which share
    /// `127.0.0.1`, and cannot rely on `127.0.0.2` aliasing on Windows — get
    /// distinct rate-limit buckets without a test-only back door. Everything
    /// else matches [`Host::with_app_data`].
    pub fn with_peer_address_source<E, P>(
        runtime: tokio::runtime::Handle,
        app_data_dir: impl Into<PathBuf>,
        enumerator: E,
        peer_address: P,
    ) -> Self
    where
        E: AdapterEnumerator + 'static,
        P: PeerAddressSource + 'static,
    {
        Self::assemble(runtime, app_data_dir, enumerator, peer_address)
    }

    /// The shared constructor: settings, the seeded password hash, the adapter
    /// enumerator and the peer-address source.
    fn assemble<E, P>(
        runtime: tokio::runtime::Handle,
        app_data_dir: impl Into<PathBuf>,
        enumerator: E,
        peer_address: P,
    ) -> Self
    where
        E: AdapterEnumerator + 'static,
        P: PeerAddressSource + 'static,
    {
        let app_data_dir = app_data_dir.into();
        let settings = Settings::load(&app_data_dir);
        let state = api::new_registry();
        // Hand the loaded Settings to the Run State once (issue #100): it owns
        // the one live value both faces read — the persisted password hash, so
        // a Host over existing app-data verifies the same password (issue #56),
        // and the persisted Shared Folders, so a fresh Host serves the same
        // list (issue #89).
        api::set_settings(&state, settings);
        // Load the persisted known Companion Devices (issue #92), so a fresh
        // Host over the same app-data recognises them and their tokens.
        let companion_devices = std::sync::Arc::new(std::sync::Mutex::new(
            companion_devices::CompanionDeviceStore::load(&app_data_dir),
        ));
        // Seed the registry from the store (issue #94): a known Companion
        // Device exists before any request, so a token sign-in or a re-pair
        // keeps the same `device_id` and the Host user's rename right after a
        // Start. Device records only — no Session is minted, so nothing is
        // connected before any request: the device_token is not a Session
        // (docs/host-api.md §3), and Sessions still end on Stop.
        //
        // Lock order: Run State before the Device store (see
        // `api::approve_pairing_request`). Copy the records out and release the
        // store guard first, so the order is never inverted. The snapshot can
        // go stale before seeding, which is harmless: the Host is not yet
        // shared.
        let records = companion_devices::lock(&companion_devices).records();
        {
            let mut registry = api::registry::lock(&state);
            for record in &records {
                registry.seed_companion_device(&record.device_id, record.display_name.clone());
            }
        }
        Self {
            runtime,
            server: None,
            adapters: Box::new(enumerator),
            peer_address: std::sync::Arc::new(peer_address),
            app_data_dir,
            state,
            companion_devices,
            feed: api::new_feed(),
        }
    }

    /// The local network adapters the Host may offer in the picker, enumerated
    /// by the injected enumerator with loopback and link-local addresses
    /// removed. Ordered by adapter index.
    pub fn list_adapters(&self) -> std::io::Result<Vec<NetworkAdapter>> {
        Ok(usable_adapters(self.adapters.enumerate()?))
    }

    /// Composes the base URL for `adapter` from the running Host's bound port
    /// (`#41`): `http://<adapter-ipv4>:<bound-port>`. Changing the selected
    /// adapter changes only this URL, never the bind. `None` while stopped.
    pub fn url_for(&self, adapter: &NetworkAdapter) -> Option<String> {
        self.server
            .as_ref()
            .map(|server| format!("http://{}:{}", adapter.ipv4, server.bound.port))
    }

    /// The Shared Folders, as the canonical absolute paths the Host stores, in
    /// the order they were added.
    pub fn shared_folders(&self) -> Vec<PathBuf> {
        api::settings(&self.state).shared_folders
    }

    /// Adds `folder` as a Shared Folder and persists the change.
    ///
    /// The folder is stored as its canonical absolute path: a symlinked or
    /// junctioned input stores the resolved target (docs/spec.md, "Visibility
    /// and path safety"). Adding a folder already shared, under any spelling
    /// that resolves to the same canonical path, is a no-op. Fails when the
    /// folder does not exist or the settings cannot be persisted; on failure
    /// nothing changes.
    pub fn add_shared_folder(&mut self, folder: &Path) -> std::io::Result<()> {
        let canonical = dunce::canonicalize(folder)?;
        let mut next = api::settings(&self.state);
        if next.shared_folders.contains(&canonical) {
            return Ok(());
        }
        next.shared_folders.push(canonical);
        self.commit(next)
    }

    /// Removes `folder` from the Shared Folders and persists the change.
    ///
    /// The folder may be spelled the way it was added or the way the Host
    /// stores it, and it may no longer exist on disk. Removing a folder that is
    /// not shared is a no-op. Fails only when the settings cannot be persisted.
    pub fn remove_shared_folder(&mut self, folder: &Path) -> std::io::Result<()> {
        let canonical = dunce::canonicalize(folder).ok();
        let mut next = api::settings(&self.state);
        let before = next.shared_folders.len();
        next.shared_folders.retain(|stored| {
            canonical.as_deref() != Some(stored.as_path()) && stored.as_path() != folder
        });
        if next.shared_folders.len() == before {
            return Ok(());
        }
        self.commit(next)
    }

    /// The folder where incoming Transfers land: the explicitly chosen Receive
    /// Folder, or, while no choice is stored, `<first Shared Folder>\Received`
    /// (docs/spec.md). `None` while there is no choice and no Shared Folder to
    /// default from. Reads the one Run State value the network face serves
    /// from, never a second copy (issue #100, #113).
    pub fn receive_folder(&self) -> Option<PathBuf> {
        api::receive_folder(&self.state)
    }

    /// Sets the Receive Folder to `folder`, stored as its canonical absolute
    /// path, or clears the choice with `None` so the default applies again.
    /// Fails when the folder does not exist or the settings cannot be persisted;
    /// on failure nothing changes.
    pub fn set_receive_folder(&mut self, folder: Option<&Path>) -> std::io::Result<()> {
        let explicit = match folder {
            Some(path) => Some(dunce::canonicalize(path)?),
            None => None,
        };
        let mut next = api::settings(&self.state);
        next.receive_folder = explicit;
        self.commit(next)
    }

    /// How many Transfers run at once. Defaults to 3 (docs/spec.md).
    pub fn concurrency(&self) -> u32 {
        api::settings(&self.state).concurrency
    }

    /// Sets how many Transfers run at once. A limit of zero is rejected, since
    /// it could never run a Transfer. Fails when the settings cannot be
    /// persisted; on failure nothing changes.
    pub fn set_concurrency(&mut self, limit: u32) -> std::io::Result<()> {
        if limit == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the concurrency limit must be at least 1",
            ));
        }
        let mut next = api::settings(&self.state);
        next.concurrency = limit;
        self.commit(next)
    }

    /// Whether the server starts when the Host launches. Off by default.
    pub fn start_on_launch(&self) -> bool {
        api::settings(&self.state).start_on_launch
    }

    /// Sets whether the server starts when the Host launches. Fails when the
    /// settings cannot be persisted; on failure nothing changes.
    pub fn set_start_on_launch(&mut self, start: bool) -> std::io::Result<()> {
        let mut next = api::settings(&self.state);
        next.start_on_launch = start;
        self.commit(next)
    }

    /// Whether the first-Start Windows Firewall explanation has been shown
    /// (issue #40). Off until the first Start records it.
    pub fn firewall_explanation_seen(&self) -> bool {
        api::settings(&self.state).firewall_explanation_seen
    }

    /// The port the Host prefers on Start (issue #45), `None` while the Host
    /// user has not chosen one and [`DEFAULT_PORT`] applies. This is the
    /// starting point of [`BindSpec::AllInterfaces`] fallback, not the port the
    /// Host necessarily bound: a busy preferred port still falls back.
    pub fn preferred_port(&self) -> Option<u16> {
        api::settings(&self.state).preferred_port
    }

    /// Sets the port the Host prefers on Start, or clears the choice with
    /// `None` so [`DEFAULT_PORT`] applies again. Port zero is rejected, since
    /// it is never a usable preferred port. Fails when the settings cannot be
    /// persisted; on failure nothing changes.
    pub fn set_preferred_port(&mut self, port: Option<u16>) -> std::io::Result<()> {
        if port == Some(0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the preferred port must be between 1 and 65535",
            ));
        }
        let mut next = api::settings(&self.state);
        next.preferred_port = port;
        self.commit(next)
    }

    /// The selected adapter's IPv4 address (issue #45), a stable identity that
    /// survives adapter reordering, or `None` while no choice is stored and
    /// the private-LAN default applies. A stored adapter that has since
    /// disappeared is still reported; the caller re-resolves it against the
    /// current adapter list and falls back when it is gone.
    pub fn selected_adapter(&self) -> Option<std::net::Ipv4Addr> {
        api::settings(&self.state).selected_adapter
    }

    /// Sets the selected adapter by its IPv4 address, or clears the choice with
    /// `None` so the private-LAN default applies again. Fails when the settings
    /// cannot be persisted; on failure nothing changes.
    pub fn set_selected_adapter(
        &mut self,
        adapter: Option<std::net::Ipv4Addr>,
    ) -> std::io::Result<()> {
        let mut next = api::settings(&self.state);
        next.selected_adapter = adapter;
        self.commit(next)
    }

    /// Records whether the first-Start Windows Firewall explanation has been
    /// shown, so later Starts skip it. Fails when the settings cannot be
    /// persisted; on failure nothing changes.
    pub fn set_firewall_explanation_seen(&mut self, seen: bool) -> std::io::Result<()> {
        let mut next = api::settings(&self.state);
        next.firewall_explanation_seen = seen;
        self.commit(next)
    }

    /// Whether a new Device needs Approval on the PC when no password is set
    /// (issue #77). On by default; visible on the network face through
    /// `GET /api/host`'s `approval_required`.
    pub fn approval_required(&self) -> bool {
        api::approval_required(&self.state)
    }

    /// Whether a password is currently set (issue #56): new Devices then need
    /// it to join rather than the Approval step. Reads the same shared state the
    /// network face reports as `GET /api/host`'s `password_required`, so a Host
    /// window's password card (issue #60) agrees with what a Device sees. A Host
    /// over existing app-data seeds this from the persisted hash, so the state
    /// survives a relaunch.
    pub fn password_required(&self) -> bool {
        api::password_set(&self.state)
    }

    /// Sets the Host's optional password (issue #56).
    ///
    /// The password is stored only as an argon2id hash in the settings file
    /// ("password hash or none", docs/spec.md); nothing observable returns the
    /// hash or the plaintext. Setting a password gates *new* joins — the
    /// Pairing and sign-in routes then need it, with no Approval step — but it
    /// does not end existing Sessions. The memory-hard hash is computed on this
    /// synchronous control-face call, not on the async worker. Setting a
    /// password also mints a fresh Pairing Token for the QR code (issue #58).
    /// An empty password is rejected, since it would gate joins on a secret
    /// everyone already knows: removing the password is the way to admit
    /// without one. Fails when the settings cannot be persisted; on failure
    /// nothing changes.
    pub fn set_password(&mut self, password: &str) -> std::io::Result<()> {
        if password.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the password must not be empty",
            ));
        }
        let hash = password::hash(password);
        let mut next = api::settings(&self.state);
        next.password_hash = Some(hash);
        self.commit(next)?;
        // Setting a password mints the Pairing Token the QR carries (issue
        // #58), so the Host user can show a fresh QR at once.
        api::mint_pairing_token(&self.state);
        Ok(())
    }

    /// Removes the Host's password (issue #56), returning it to the no-password
    /// behaviour of #46: the Approval toggle governs new Devices again and the
    /// password path admits no one. The Pairing Token is discarded with it
    /// (issue #58), since it only admits while a password is set. Existing
    /// Sessions are not ended. Fails when the settings cannot be persisted; on
    /// failure nothing changes.
    pub fn clear_password(&mut self) -> std::io::Result<()> {
        let mut next = api::settings(&self.state);
        next.password_hash = None;
        self.commit(next)?;
        api::clear_pairing_token(&self.state);
        Ok(())
    }

    /// The current Pairing Token (issue #58): the value the QR code carries and
    /// the time it expires. `None` while no password is set, after the token
    /// has expired or been spent, or after a Stop cleared the run.
    pub fn pairing_token(&self) -> Option<PairingToken> {
        api::pairing_token(&self.state).map(|(token, expires_at_ms)| PairingToken {
            token,
            expires_at_ms,
        })
    }

    /// Replaces the Pairing Token with a fresh one (issue #58), invalidating the
    /// previous value immediately, and returns it. `None` while no password is
    /// set: there is nothing to regenerate then.
    pub fn regenerate_pairing_token(&self) -> Option<PairingToken> {
        if !api::password_set(&self.state) {
            return None;
        }
        let (token, expires_at_ms) = api::mint_pairing_token(&self.state);
        Some(PairingToken {
            token,
            expires_at_ms,
        })
    }

    /// Sets how long a Pairing Token stays valid, in milliseconds (issue #58).
    /// The default is 2 minutes (docs/host-api.md §3); the Host window and
    /// seam-1 tests alike use this normal config hook, so a test can shorten
    /// the expiry and observe `invalid_pair_token`. Applies to tokens minted
    /// afterwards. In-memory only.
    pub fn set_pairing_token_expiry_ms(&self, ms: u64) {
        api::set_pairing_token_expiry_ms(&self.state, ms);
    }

    /// Sets the Approval toggle. The change applies immediately to the network
    /// face; it is in-memory only, so a new Host run starts with Approval on.
    /// Persisting the toggle is a follow-up on the settings store.
    pub fn set_approval_required(&self, required: bool) {
        api::set_approval_required(&self.state, required);
    }

    /// Sets how long a pending Pairing request stays valid, in milliseconds
    /// (issue #78). The default is 5 minutes (docs/host-api.md §3); the Host
    /// window and seam-1 tests alike use this normal config hook, so a test
    /// can shorten the expiry and observe `expired`. In-memory only.
    pub fn set_pairing_expiry_ms(&self, ms: u64) {
        api::set_pairing_expiry_ms(&self.state, ms);
    }

    /// Sets the failed-credential rate limit (issue #57): `max_failures` within
    /// `window_ms` trigger a block of `block_ms`. The defaults are 5 failures
    /// within 60 s triggering a 60 s block (docs/host-api.md §3); the Host
    /// window and seam-1 tests alike use this normal config hook, so a test can
    /// shorten the durations. Applies to new attempts immediately. In-memory
    /// only.
    pub fn set_rate_limit(&self, max_failures: u32, window_ms: u64, block_ms: u64) {
        api::set_rate_limit(&self.state, max_failures, window_ms, block_ms);
    }

    /// Sets the Progress Feed's coalescing and keepalive intervals in
    /// milliseconds (issue #117). The defaults are the contract's 250 ms per
    /// Transfer for `progress` and 15 s for `: keepalive` (docs/host-api.md
    /// §8.3); the Host window and seam-1 tests alike use this hook so a test
    /// observes byte ticks and keepalives without waiting out the real
    /// keepalive. In-memory only.
    pub fn set_feed_timings(&self, progress_ms: u64, keepalive_ms: u64) {
        api::set_feed_timings(&self.feed, progress_ms, keepalive_ms);
    }

    /// The pending Pairing requests (issue #78) in arrival order: the id,
    /// browser, remote address, derived display name and `asked_ms` the Host
    /// user needs to judge each request. A request whose expiry has passed is
    /// left out, so it is not offered for approval.
    pub fn pending_pairing_requests(&self) -> Vec<PendingPairingRequest> {
        api::pending_pairing_requests(&self.state)
    }

    /// Approves a pending Pairing request by `pairing_request_id` (issue #78):
    /// creates the Device and its Session, and moves the request to approved,
    /// so the next poll sets the cookie — and mints that Device Token
    /// (issue #93). A Companion App request is admitted through the Companion
    /// Device store, reusing a known Device's record by identity (§4.2).
    /// An unknown or already-resolved id is an error, never a panic.
    pub fn approve_pairing_request(
        &self,
        pairing_request_id: &str,
    ) -> Result<(), PairingActionError> {
        api::approve_pairing_request(
            &self.state,
            &self.companion_devices,
            &self.feed,
            pairing_request_id,
        )
    }

    /// Denies a pending Pairing request by `pairing_request_id` (issue #78):
    /// the client's poll returns denied and no cookie is ever set, so that
    /// client's `GET /api/session` stays 401. An unknown or already-resolved
    /// id is an error, never a panic.
    pub fn deny_pairing_request(&self, pairing_request_id: &str) -> Result<(), PairingActionError> {
        api::deny_pairing_request(&self.state, pairing_request_id)
    }

    /// The connected Devices (issue #79): those with a live Session, in a
    /// stable order, each with its display name, kind and remote address.
    pub fn connected_devices(&self) -> Vec<ConnectedDevice> {
        api::connected_devices(&self.state)
    }

    /// Cancels a running `host_to_device` Transfer by its opaque
    /// `transfer_id` (issue #119, docs/spec.md 55, docs/host-api.md §9.3): the
    /// in-flight HTTP response is aborted at its next poll — no further bytes
    /// are counted and the response ends before its promised `Content-Length` —
    /// the row becomes `cancelled` with reason `cancelled_by_user`, keeping the
    /// bytes written so far, and the owning Session's Progress Feed receives the
    /// row's one final `transfer` event with that state. `cancelled` is then
    /// terminal: the row leaves `GET /api/transfers` and the feed, while
    /// [`Host::transfers`] keeps reporting it like `done`.
    ///
    /// Only a `running` row can be cancelled. A `done` or already-`cancelled`
    /// row answers [`TransferActionError::Closed`] and is never changed; a
    /// `paused` or `failed` row and a `device_to_host` row answer
    /// [`TransferActionError::NotCancellable`]; an unknown id answers
    /// [`TransferActionError::NotFound`]. None of them panics. Cancelling and
    /// completing race under one lock, so a Transfer ends in exactly one of the
    /// two states and only that state is ever reported.
    pub fn cancel_transfer(&self, transfer_id: &str) -> Result<(), TransferActionError> {
        api::cancel_transfer(&self.state, &self.feed, transfer_id)
    }

    /// The current Transfer rows (issue #88), in the order the Host created
    /// them: one `host_to_device` row per `GET` download of a Shared Folder
    /// file, for the control face and the Host window to observe without the
    /// network listing of #54.
    pub fn transfers(&self) -> Vec<TransferRecord> {
        api::transfers(&self.state)
    }

    /// Renames a Device by `device_id` (issue #79): the new `display_name` is
    /// kept on the Device record, so a later Session for the same browser
    /// family and remote address reports the new name. For a Companion Device
    /// the persisted store record is renamed with it (issue #95, §4.2's rename
    /// rule), keeping the reported identity and the stored token hash — so the
    /// same Device Token still signs in, reporting the new name. An unknown or
    /// already-revoked id is an error, never a panic; a store-save failure is
    /// [`DeviceActionError::StoreSave`].
    pub fn rename_device(
        &self,
        device_id: &str,
        display_name: &str,
    ) -> Result<(), DeviceActionError> {
        api::rename_device(
            &self.state,
            &self.companion_devices,
            device_id,
            display_name,
        )
    }

    /// Revokes a Device by `device_id` (issue #79): ends its Session and drops
    /// its Device record, so its cookie's next authenticated request is 401
    /// `session_required` and it leaves the connected list. A Companion
    /// Device's persisted store entry — its Device Token's hash — is deleted
    /// and the store saved atomically (issue #95, docs/host-api.md §3
    /// "Revocation"), so the token stops admitting in the same run, after a
    /// Stop → Start, and on a fresh Host over the same app-data folder; the
    /// Device pairs again only as a fresh Pairing. The Device's open Progress
    /// Feed stream receives `session.ended` reason `revoked` and ends (issue
    /// #118). An unknown or already-revoked id is an error, never a panic; a
    /// store-save failure is [`DeviceActionError::StoreSave`].
    pub fn revoke_device(&self, device_id: &str) -> Result<(), DeviceActionError> {
        api::revoke_device(&self.state, &self.companion_devices, &self.feed, device_id)
    }

    /// Persists `next` and only then hands it to the Run State, so a failed save
    /// leaves both the served value and the file at their previous values
    /// (issue #100).
    ///
    /// The Run State lock is taken only for the final assignment — never across
    /// `Settings::save` (directory creation, write, rename), which is the
    /// network face's hot path (`/api/host`, every sign-in, `roots/list/files`).
    /// That is safe because every control-face call takes `&mut self`: no other
    /// setter can interleave between this save and this assignment, so nobody
    /// commits a stale snapshot over a newer one.
    fn commit(&mut self, next: Settings) -> std::io::Result<()> {
        next.save(&self.app_data_dir)?;
        api::set_settings(&self.state, next);
        Ok(())
    }

    /// Starts the network face according to `bind` and reports the bound address.
    ///
    /// Calling `start` while already running returns the current bound address
    /// without binding a second listener, whatever `bind` asks for.
    pub async fn start(&mut self, bind: BindSpec) -> std::io::Result<BoundAddr> {
        if let Some(server) = &self.server {
            return Ok(server.bound);
        }

        // A Stop dropped the run's Device records (issue #77); re-seed the
        // known Companion Devices device-only, so the same Host after a
        // Stop → Start recognises them exactly like a fresh Host does
        // (issue #94). No Session is minted: Sessions still end on Stop.
        //
        // Lock order: Run State before the Device store (see
        // `api::approve_pairing_request`). Copy the records out and release the
        // store guard first, so the order is never inverted. Staleness is
        // harmless: `&mut self` holds while stopped.
        let records = companion_devices::lock(&self.companion_devices).records();
        {
            let mut registry = api::registry::lock(&self.state);
            for record in &records {
                registry.seed_companion_device(&record.device_id, record.display_name.clone());
            }
        }

        let app = api::router(
            self.state.clone(),
            self.companion_devices.clone(),
            self.peer_address.clone(),
            self.feed.clone(),
        );
        let (addr_tx, addr_rx) = tokio::sync::oneshot::channel();
        let task = self.runtime.spawn(async move {
            let listener = match bind_listener(bind).await {
                Ok(listener) => listener,
                Err(error) => {
                    let _ = addr_tx.send(Err(error));
                    return;
                }
            };
            let addr = match listener.local_addr() {
                Ok(addr) => addr,
                Err(error) => {
                    let _ = addr_tx.send(Err(error));
                    return;
                }
            };
            let _ = addr_tx.send(Ok(BoundAddr {
                ip: addr.ip(),
                port: addr.port(),
            }));
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let bound = addr_rx
            .await
            .map_err(|_| std::io::Error::other("the Host stopped before it could start"))??;
        let (advertisement, advertiser) = self.advertise(bind, bound);
        self.server = Some(RunningServer {
            bound,
            task,
            advertisement,
            advertiser,
        });
        Ok(bound)
    }

    /// Best-effort mDNS advertisement for a server that just bound (#75).
    ///
    /// Only an all-interfaces bind is advertised: a loopback-only Host is not
    /// reachable on the LAN. A failure is logged and reported on the control
    /// face; it never fails `start`.
    fn advertise(
        &self,
        bind: BindSpec,
        bound: BoundAddr,
    ) -> (Option<Advertisement>, Option<Advertiser>) {
        if !matches!(bind, BindSpec::AllInterfaces { .. }) {
            return (None, None);
        }

        let machine_name = mdns::machine_name();
        let advertisement = Advertisement {
            service_type: SERVICE_TYPE.to_string(),
            instance_name: machine_name.clone(),
            port: bound.port,
            ipv4: self.advertised_ipv4(),
            proto: PROTOCOL_VERSION,
            host_name: machine_name.clone(),
            status: AdvertisementStatus::Registered,
        };

        match Advertiser::advertise(&machine_name, advertisement.ipv4, bound.port) {
            Ok(advertiser) => (Some(advertisement), Some(advertiser)),
            Err(error) => {
                eprintln!("mDNS advertisement failed; the Host still serves: {error}");
                let failed = Advertisement {
                    status: AdvertisementStatus::Failed { error },
                    ..advertisement
                };
                (Some(failed), None)
            }
        }
    }

    /// The IPv4 address the mDNS A record carries: the default adapter
    /// selection (private-LAN first, like the Connection screen's URL), or
    /// loopback when no adapter enumerates.
    fn advertised_ipv4(&self) -> std::net::Ipv4Addr {
        let adapters = self.list_adapters().unwrap_or_default();
        default_adapter(&adapters)
            .map(|selection| selection.adapter.ipv4)
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST)
    }

    /// The mDNS service the running Host advertises, or tried to advertise
    /// (issue #75): `None` while stopped, or while bound loopback-only.
    ///
    /// The `port` is always the port the current `start` bound; a Stop →
    /// Start cycle re-advertises the newly bound port. `status` reports
    /// whether the service is registered on the LAN, or the best-effort
    /// failure that never stopped Start.
    pub fn advertisement(&self) -> Option<Advertisement> {
        self.server
            .as_ref()
            .and_then(|server| server.advertisement.clone())
    }

    /// Stops the network face, releasing the port it was bound to.
    ///
    /// Stop also ends every Session and drops every Device record, so a cookie
    /// from before the Stop is unknown after the next Start (issue #77), and
    /// every open Progress Feed stream receives `session.ended` reason
    /// `host_stopped` and ends (issue #118, docs/host-api.md §8.3).
    pub async fn stop(&mut self) {
        api::clear_run(&self.state);
        // The Progress Feed's streams and tick clocks belong to the run too
        // (issue #117): end them with it, so no subscriber outlives Stop.
        self.feed.all_sessions_ended(api::feed::REASON_HOST_STOPPED);
        // The `host_stopped` event must reach each stream before its
        // connection closes, so drain the open bodies (bounded) before the
        // server task is aborted (issue #118). Each body decrements the hub's
        // counter once it has flushed the event and finished. The wait runs on
        // the Host's runtime, because `stop` may be called from the window's
        // own executor; with no open stream there is nothing to wait for.
        if self.feed.live_streams() > 0 {
            let feed = self.feed.clone();
            let drain = self.runtime.spawn(async move {
                let drained = async {
                    while feed.live_streams() > 0 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(2), drained)
                    .await
                    .is_err()
            });
            if matches!(drain.await, Ok(true)) {
                eprintln!("the Progress Feed did not drain before the Host stopped");
            }
        }
        if let Some(server) = self.server.take() {
            // Withdraw the mDNS advertisement along with the listener (#75).
            if let Some(advertiser) = server.advertiser {
                advertiser.withdraw();
            }
            server.task.abort();
            let _ = server.task.await;
        }
    }
}

/// Binds the listener for `bind`, trying the preferred ports in order.
///
/// `AllInterfaces` never fails merely because the preferred port is busy: it
/// walks a bounded run of ports upward and finally lets the OS choose one.
async fn bind_listener(bind: BindSpec) -> std::io::Result<tokio::net::TcpListener> {
    match bind {
        BindSpec::Loopback => {
            tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await
        }
        BindSpec::AllInterfaces { preferred_port } => {
            let interface = std::net::Ipv4Addr::UNSPECIFIED;
            for port in preferred_ports(preferred_port) {
                if let Ok(listener) = tokio::net::TcpListener::bind((interface, port)).await {
                    return Ok(listener);
                }
            }
            tokio::net::TcpListener::bind((interface, 0)).await
        }
    }
}

/// The ports `AllInterfaces` tries, in order: the preferred port and a bounded
/// run above it.
fn preferred_ports(preferred_port: u16) -> impl Iterator<Item = u16> {
    (0..=PORT_FALLBACK_ATTEMPTS).filter_map(move |offset| preferred_port.checked_add(offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_starts_at_one() {
        assert_eq!(PROTOCOL_VERSION, 1);
    }

    #[test]
    fn http_stack_compiles() {
        use axum::{extract::ws::WebSocketUpgrade, response::Response, routing::get, Router};

        async fn ws_upgrade(ws: WebSocketUpgrade) -> Response {
            ws.on_upgrade(|_socket| async {})
        }

        let _app: Router = Router::new().route("/api/ws", get(ws_upgrade));
        let _runtime = tokio::runtime::Runtime::new().unwrap();
    }

    /// Speaks plain HTTP/1.1 to the Host like a Web Client would.
    async fn http_get(url: &str, path: &str) -> std::io::Result<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let addr = url.trim_start_matches("http://");
        let mut stream = tokio::net::TcpStream::connect(addr).await?;
        let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        Ok(response)
    }

    #[tokio::test]
    async fn start_serves_the_embedded_web_client_page() {
        let mut host = Host::new(tokio::runtime::Handle::current());
        let bound = host
            .start(BindSpec::Loopback)
            .await
            .expect("the Host should start");
        let url = bound.url();
        assert_eq!(
            bound.ip,
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            "Loopback binds 127.0.0.1"
        );
        assert_ne!(bound.port, 0, "the OS chose a concrete ephemeral port");
        assert!(
            url.starts_with("http://127.0.0.1:"),
            "Start reports the bound URL, got: {url}"
        );

        let response = http_get(&url, "/")
            .await
            .expect("GET / should reach the Host");
        assert!(
            response.starts_with("HTTP/1.1 200"),
            "GET / returns 200, got: {response}"
        );
        assert!(
            response.contains("<!doctype html>"),
            "GET / serves the embedded Web Client page, got: {response}"
        );
        assert!(
            response.to_lowercase().contains("cache-control: no-store"),
            "GET / carries Cache-Control: no-store (docs/host-api.md), got: {response}"
        );

        host.stop().await;
    }

    #[tokio::test]
    async fn stop_releases_the_port_and_start_binds_a_new_ephemeral_port() {
        let mut host = Host::new(tokio::runtime::Handle::current());

        let first = host
            .start(BindSpec::Loopback)
            .await
            .expect("the Host should start");
        let first_url = first.url();
        let first_addr = first_url.trim_start_matches("http://").to_string();
        let response = http_get(&first_url, "/")
            .await
            .expect("GET / reaches the first Host");
        assert!(response.starts_with("HTTP/1.1 200"));

        host.stop().await;

        // A stopped Host no longer answers on its old URL: the port was released.
        assert!(
            tokio::net::TcpStream::connect(&first_addr).await.is_err(),
            "a stopped Host no longer accepts connections at {first_addr}"
        );

        // The same Host starts again, this time on a new ephemeral port.
        let second = host
            .start(BindSpec::Loopback)
            .await
            .expect("the Host should start again after Stop");
        assert_ne!(first, second, "Start after Stop binds a new ephemeral port");
        let second_url = second.url();
        let response = http_get(&second_url, "/")
            .await
            .expect("GET / reaches the restarted Host");
        assert!(response.starts_with("HTTP/1.1 200"));

        host.stop().await;
    }
}
