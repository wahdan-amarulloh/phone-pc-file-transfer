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
}
