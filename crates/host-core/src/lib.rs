//! Host core: the UI-free heart of the Host application.
//!
//! It must never depend on the window toolkit (see docs/adr/0003). Planned parts:
//! the HTTP + WebSocket server, Sessions and Devices, Pairing and authentication,
//! Shared Folder access with path canonicalization, the Transfer engine (queue,
//! resume, Partials, naming, integrity), Offers, and the mDNS advertiser.
//!
//! Its public interface has two faces: a network face for clients and a control
//! face for the window and for tests (see docs/spec.md, "Testing Decisions").

/// Protocol version carried in the Companion App handshake.
/// Bump it on any incompatible change to the control or byte-moving protocol.
pub const PROTOCOL_VERSION: u32 = 1;

/// The router type behind the network face; the stack choice is recorded in ADR 0005.
pub type HttpRouter = axum::Router;

/// The placeholder page served at `GET /` until the Web Client exists.
///
/// It is embedded in the binary so the Host never reads its own page from disk.
const PLACEHOLDER_PAGE: &str = concat!(
    "<!doctype html>\n",
    "<html lang=\"en\">\n",
    "  <head>\n",
    "    <meta charset=\"utf-8\">\n",
    "    <title>Phone-to-PC File Transfer</title>\n",
    "  </head>\n",
    "  <body>\n",
    "    <h1>Phone-to-PC File Transfer</h1>\n",
    "    <p>The Host is running. The Web Client arrives in a later milestone.</p>\n",
    "  </body>\n",
    "</html>\n",
);

/// The port the Host prefers when it binds all interfaces.
///
/// Per `docs/spec.md` the default port is fixed and in the high range, with
/// automatic fallback if busy. It sits above the privileged range so the Host
/// needs no elevation, and below the dynamic range so it is stable across runs.
pub const DEFAULT_PORT: u16 = 45152;

/// How many ports above the preferred port the Host tries before it falls back
/// to an OS-chosen ephemeral port.
pub const PORT_FALLBACK_ATTEMPTS: u16 = 10;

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
pub struct Host {
    runtime: tokio::runtime::Handle,
    server: Option<RunningServer>,
    adapters: Box<dyn AdapterEnumerator + Send + Sync>,
}

struct RunningServer {
    bound: BoundAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Host {
    /// Creates a stopped Host that runs its tasks on `runtime`, enumerating the
    /// real OS network adapters for the adapter picker.
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self::with_enumerator(runtime, SystemAdapters::new())
    }

    /// Creates a stopped Host that uses `enumerator` for its adapter list.
    ///
    /// The window uses [`Host::new`] (real interfaces); seam-1 tests pass a
    /// fixed list so default selection and URL composition are deterministic.
    pub fn with_enumerator<E>(runtime: tokio::runtime::Handle, enumerator: E) -> Self
    where
        E: AdapterEnumerator + 'static,
    {
        Self {
            runtime,
            server: None,
            adapters: Box::new(enumerator),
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

    /// Starts the network face according to `bind` and reports the bound address.
    ///
    /// Calling `start` while already running returns the current bound address
    /// without binding a second listener, whatever `bind` asks for.
    pub async fn start(&mut self, bind: BindSpec) -> std::io::Result<BoundAddr> {
        if let Some(server) = &self.server {
            return Ok(server.bound);
        }

        let app = router();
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
            let _ = axum::serve(listener, app).await;
        });

        let bound = addr_rx
            .await
            .map_err(|_| std::io::Error::other("the Host stopped before it could start"))??;
        self.server = Some(RunningServer { bound, task });
        Ok(bound)
    }

    /// Stops the network face, releasing the port it was bound to.
    pub async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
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

fn router() -> HttpRouter {
    use axum::http::header;
    use axum::routing::get;

    async fn placeholder_page() -> impl axum::response::IntoResponse {
        (
            [(header::CACHE_CONTROL, "no-store")],
            axum::response::Html(PLACEHOLDER_PAGE),
        )
    }

    HttpRouter::new().route("/", get(placeholder_page))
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
    async fn start_serves_the_embedded_placeholder_page() {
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
            "GET / serves the embedded placeholder page, got: {response}"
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
