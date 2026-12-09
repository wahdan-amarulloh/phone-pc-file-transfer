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

/// The Host core's control face: the window and tests drive the server through it.
///
/// A `Host` owns its runtime task. `start` binds an ephemeral port and reports
/// the bound URL; `stop` ends the server and releases the port so the same value
/// can be started again on a new ephemeral port.
#[derive(Default)]
pub struct Host {
    server: Option<RunningServer>,
}

struct RunningServer {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Host {
    /// Creates a stopped Host.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts the network face on an ephemeral port and reports the Host URL.
    ///
    /// Calling `start` while already running returns the current URL without
    /// binding a second listener.
    pub async fn start(&mut self) -> std::io::Result<String> {
        if let Some(server) = &self.server {
            return Ok(server.url.clone());
        }

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let app = router();

        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("http://{addr}");
        self.server = Some(RunningServer {
            url: url.clone(),
            task,
        });
        Ok(url)
    }

    /// Stops the network face, releasing the port it was bound to.
    pub async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.task.abort();
            let _ = server.task.await;
        }
    }
}

fn router() -> HttpRouter {
    use axum::routing::get;

    async fn placeholder_page() -> axum::response::Html<&'static str> {
        axum::response::Html(PLACEHOLDER_PAGE)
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
        let mut host = Host::new();
        let url = host.start().await.expect("the Host should start");
        assert!(
            url.starts_with("http://"),
            "Start reports the Host URL, got: {url}"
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

        host.stop().await;
    }

    #[tokio::test]
    async fn stop_releases_the_port_and_start_binds_a_new_ephemeral_port() {
        let mut host = Host::new();

        let first_url = host.start().await.expect("the Host should start");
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
        let second_url = host
            .start()
            .await
            .expect("the Host should start again after Stop");
        assert_ne!(
            first_url, second_url,
            "Start after Stop binds a new ephemeral port"
        );
        let response = http_get(&second_url, "/")
            .await
            .expect("GET / reaches the restarted Host");
        assert!(response.starts_with("HTTP/1.1 200"));

        host.stop().await;
    }
}
