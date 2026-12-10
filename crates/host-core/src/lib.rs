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

/// How many ports above [`DEFAULT_PORT`] the Host tries before it falls back to
/// an OS-chosen ephemeral port.
pub const PORT_FALLBACK_ATTEMPTS: u16 = 10;

/// Where the Host's network face binds and how it chooses its port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BindSpec {
    /// Bind every interface (`0.0.0.0`) on [`DEFAULT_PORT`], trying the next
    /// free port upward ([`PORT_FALLBACK_ATTEMPTS`] attempts) and then an
    /// OS-chosen ephemeral port. This is the default: phones on the local
    /// network reach the Host through whichever adapter the window shows.
    #[default]
    AllInterfaces,
    /// Bind loopback (`127.0.0.1`) on an OS-chosen ephemeral port, so tests run
    /// in-process without a fixed port or network exposure.
    Loopback,
}

/// The address and port the Host's network face actually bound.
///
/// The port can differ from [`DEFAULT_PORT`] when that port was busy. A caller
/// composes `http://<adapter-ip>:<bound-port>` for whichever adapter it shows;
/// [`BoundAddr::url`] gives the URL for the bound IP itself.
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

/// The Host core's control face: the window and tests drive the server through it.
///
/// A `Host` accepts its runtime (ADR 0005) and runs every task on it, so tests
/// run it headless and the Host window runs it on a background runtime while the
/// GPUI executor stays separate. `start` binds according to a [`BindSpec`] and
/// reports the bound address; `stop` ends the server and releases the port so
/// the same value can be started again.
pub struct Host {
    runtime: tokio::runtime::Handle,
    server: Option<RunningServer>,
}

struct RunningServer {
    bound: BoundAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Host {
    /// Creates a stopped Host that runs its tasks on `runtime`.
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self {
            runtime,
            server: None,
        }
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
        BindSpec::AllInterfaces => {
            let interface = std::net::Ipv4Addr::UNSPECIFIED;
            for port in preferred_ports() {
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
fn preferred_ports() -> impl Iterator<Item = u16> {
    (0..=PORT_FALLBACK_ATTEMPTS).filter_map(|offset| DEFAULT_PORT.checked_add(offset))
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
