//! The seam-1 test harness: a Web-Client-shaped driver for the Host core.
//!
//! A `TestHost` starts the real Host core in-process on a loopback ephemeral
//! port with a temporary Shared Folder and a temporary Receive Folder (seam 1
//! in `docs/spec.md`); `start_on` may bind it elsewhere when a test needs that.
//! Its HTTP client keeps a cookie jar across requests, so the same client
//! already behaves like a Web Client and will hold the Host's session cookie
//! once Pairing and Sessions arrive. Later slices configure the folders on the
//! control face and add the `/api` routes; the tests change, the harness stays.
//!
//! Assertions in tests using this harness are on the network face (status
//! codes, headers, bodies) and on the control face's reported bound address —
//! never on the Host's internals.

use std::path::Path;

use host_core::{BindSpec, BoundAddr, Host};
use tempfile::TempDir;

/// A started-or-stopped Host plus the Web-Client-shaped HTTP client that
/// speaks to it.
pub struct TestHost {
    /// The runtime the Host runs every task on (ADR 0005).
    ///
    /// `Option` so `Drop` can move it out and shut it down without blocking,
    /// which is required because a test drops the harness inside an async
    /// context and `Runtime`'s own blocking `Drop` would panic there.
    runtime: Option<tokio::runtime::Runtime>,
    /// The temporary Shared Folder.
    shared_folder: TempDir,
    /// The temporary Receive Folder.
    receive_folder: TempDir,
    host: Host,
    /// The cookie-jar HTTP client, kept for the `TestHost`'s lifetime so the
    /// jar survives across requests and Host restarts.
    client: reqwest::Client,
    /// The bound address of the running network face, `None` while stopped.
    bound: Option<BoundAddr>,
}

impl TestHost {
    /// Creates a stopped Host with its runtime, its temporary folders and its
    /// cookie-jar HTTP client.
    pub fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("the harness runtime should start");
        let host = Host::new(runtime.handle().clone());

        let shared_folder = TempDir::new().expect("the temporary Shared Folder should exist");
        let receive_folder = TempDir::new().expect("the temporary Receive Folder should exist");

        let client = reqwest::Client::builder()
            .cookie_store(true)
            .build()
            .expect("the cookie-jar HTTP client should build");

        Self {
            runtime: Some(runtime),
            shared_folder,
            receive_folder,
            host,
            client,
            bound: None,
        }
    }

    /// Starts the Host on a loopback ephemeral port and returns its base URL.
    ///
    /// The URL is owned so a test can hold it across later immutable calls
    /// (the cookie-jar client) without staying borrowed through `start`.
    pub async fn start(&mut self) -> String {
        self.start_on(BindSpec::Loopback).await.url()
    }

    /// Starts the Host according to `bind` and returns the bound address.
    pub async fn start_on(&mut self, bind: BindSpec) -> BoundAddr {
        let bound = self.host.start(bind).await.expect("the Host should start");
        self.bound = Some(bound);
        bound
    }

    /// Stops the Host, releasing the port it was bound to.
    pub async fn stop(&mut self) {
        self.host.stop().await;
        self.bound = None;
    }

    /// The bound address of the running network face.
    ///
    /// Panics while the Host is stopped.
    pub fn bound(&self) -> BoundAddr {
        self.bound.expect("the Host is not started")
    }

    /// The base URL of the running network face.
    ///
    /// Panics while the Host is stopped.
    pub fn url(&self) -> String {
        self.bound().url()
    }

    /// The cookie-jar HTTP client, acting as a Web Client.
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// The temporary Shared Folder this Host serves from.
    pub fn shared_folder(&self) -> &Path {
        self.shared_folder.path()
    }

    /// The temporary Receive Folder this Host receives into.
    pub fn receive_folder(&self) -> &Path {
        self.receive_folder.path()
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        // A test that forgets `stop` still shuts the server down with the
        // runtime, and the temporary folders are removed by their `TempDir`s.
        // `shutdown_background` is non-blocking, so dropping inside an async
        // test context is safe; `Runtime`'s own blocking `Drop` is not.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
