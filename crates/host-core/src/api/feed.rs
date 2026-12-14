//! The Progress Feed hub behind `GET /api/events` (issue #117,
//! docs/host-api.md §8.3, ADR 0004).
//!
//! The hub is shared by the network face and the streaming download body: the
//! body publishes byte ticks and state changes, the route registers one
//! subscriber per Session, and the hub fans each event out to the subscribers
//! whose Session owns the Transfer. It carries control only, never file bytes.
//!
//! One connection per Session: registering a subscriber for a Session token
//! that already has one closes the old connection (its stream ends), so the
//! newest connection is the one that lives and it starts with its own
//! `retry` + `snapshot`. There is no `Last-Event-ID` replay; the snapshot on
//! reconnect is the recovery path.
//!
//! A Session's end delivers exactly one `session.ended` with the contract's
//! reason (`left`, `revoked`, `replaced` or `host_stopped`) to that Session's
//! stream, then ends it (issue #118, docs/host-api.md §8.3). Streams of other
//! Sessions are never touched. `Host::stop` waits for the open bodies to flush
//! `host_stopped` and close before it aborts the server.
//!
//! Byte ticks are coalesced to at most one event per Transfer per configured
//! interval. The last tick for a Transfer is forced out just before that
//! Transfer's state-change event, so the client always sees the final byte
//! count before the row settles. Both timings default to the contract's
//! 250 ms / 15 s and can be shortened through the control face so a seam-1
//! test does not wait out the real keepalive.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures_core::Stream;
use tokio::sync::mpsc;

use super::TransferView;
use crate::TransferRecord;

/// The default byte-tick coalescing interval (docs/host-api.md §8.3: at most
/// one `progress` event every 250 ms per Transfer).
pub(crate) const DEFAULT_PROGRESS_INTERVAL_MS: u64 = 250;

/// The default keepalive interval (docs/host-api.md §8.3: a `: keepalive`
/// comment every 15 s).
pub(crate) const DEFAULT_KEEPALIVE_INTERVAL_MS: u64 = 15 * 1000;

/// The `session.ended` reasons of docs/host-api.md §8.3: why a Session ended.
///
/// - `left`: the Device called `DELETE /api/session` (§4.6).
/// - `revoked`: the Host user revoked the Device (§3, "Revocation").
/// - `replaced`: a newer Session for the same Device replaced the old one (§3,
///   "Session lifetime").
/// - `host_stopped`: the Host stopped and ended every Session.
pub(crate) const REASON_LEFT: &str = "left";
pub(crate) const REASON_REVOKED: &str = "revoked";
pub(crate) const REASON_REPLACED: &str = "replaced";
pub(crate) const REASON_HOST_STOPPED: &str = "host_stopped";

/// The hub shared by the network face and the download body (issue #117).
pub(crate) type SharedFeed = Arc<FeedHub>;

/// Creates the empty feed hub a Host holds from construction to drop.
pub(crate) fn new_feed() -> SharedFeed {
    Arc::new(FeedHub::new())
}

/// A message queued for one Subscriber's SSE stream.
pub(crate) enum FeedMessage {
    /// A complete, pre-rendered SSE frame.
    Frame(Bytes),
    /// The Session's newer connection replaced this one; the stream ends.
    Close,
}

/// One open `GET /api/events` connection: the Device whose Transfers it may
/// receive, and the channel its stream drains.
struct Subscriber {
    device_id: String,
    sender: mpsc::UnboundedSender<FeedMessage>,
}

/// The coalescing clock for one Transfer's `progress` events.
struct ProgressClock {
    last_sent: Instant,
}

/// The per-Transfer coalescing state and the configured timings.
struct Inner {
    /// Keyed by the Session token, so a second connection for the same Session
    /// replaces the first (issue #117).
    subscribers: HashMap<String, Subscriber>,
    /// Keyed by `transfer_id`: when its last `progress` event went out.
    progress: HashMap<String, ProgressClock>,
    progress_interval: Duration,
    keepalive_interval: Duration,
}

/// The shared feed hub (issue #117).
pub(crate) struct FeedHub {
    inner: Mutex<Inner>,
    /// How many `GET /api/events` body streams are still open. A stream
    /// decrements it when its body drops; `Host::stop` drains it so every
    /// `host_stopped` event is flushed before the connection closes (issue
    /// #118).
    live: Arc<AtomicUsize>,
}

impl FeedHub {
    fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                subscribers: HashMap::new(),
                progress: HashMap::new(),
                progress_interval: Duration::from_millis(DEFAULT_PROGRESS_INTERVAL_MS),
                keepalive_interval: Duration::from_millis(DEFAULT_KEEPALIVE_INTERVAL_MS),
            }),
            live: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sets the test-only coalescing and keepalive timings (issue #117).
    pub(crate) fn set_timings(&self, progress_ms: u64, keepalive_ms: u64) {
        let mut inner = self.lock();
        inner.progress_interval = Duration::from_millis(progress_ms);
        inner.keepalive_interval = Duration::from_millis(keepalive_ms);
    }

    /// Registers a new stream for `session_token` and returns the receiver it
    /// drains, the keepalive interval to tick at, and the shared live-stream
    /// counter the stream decrements when its body drops (issue #118).
    ///
    /// Any existing connection for the same Session is ended (`Close`), so the
    /// new stream replaces the old one (issue #117).
    pub(crate) fn register(
        &self,
        session_token: &str,
        device_id: &str,
    ) -> (
        mpsc::UnboundedReceiver<FeedMessage>,
        Duration,
        Arc<AtomicUsize>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.live.fetch_add(1, Ordering::SeqCst);
        let mut inner = self.lock();
        if let Some(old) = inner.subscribers.insert(
            session_token.to_string(),
            Subscriber {
                device_id: device_id.to_string(),
                sender,
            },
        ) {
            let _ = old.sender.send(FeedMessage::Close);
        }
        (receiver, inner.keepalive_interval, self.live.clone())
    }

    /// Publishes a `transfer` event for `record` to every stream whose Session
    /// owns its Device (issue #117, docs/host-api.md §8.3).
    pub(crate) fn transfer(&self, record: &TransferRecord) {
        let view = TransferView::from_record(record.clone());
        let frame = transfer_frame(&view);
        self.broadcast(&record.device_id, frame);
    }

    /// Publishes a `progress` event, coalesced to at most one per configured
    /// interval per Transfer (issue #117). `force` emits regardless of the
    /// interval, which the settle points use so the last tick precedes the
    /// final `transfer` event.
    pub(crate) fn progress(
        &self,
        device_id: &str,
        transfer_id: &str,
        bytes: u64,
        size: u64,
        force: bool,
    ) {
        let now = Instant::now();
        {
            let mut inner = self.lock();
            let interval = inner.progress_interval;
            match inner.progress.get_mut(transfer_id) {
                Some(clock) => {
                    if !force && now.duration_since(clock.last_sent) < interval {
                        return;
                    }
                    clock.last_sent = now;
                }
                None => {
                    inner
                        .progress
                        .insert(transfer_id.to_string(), ProgressClock { last_sent: now });
                }
            }
        }
        self.broadcast(device_id, progress_frame(transfer_id, bytes, size));
    }

    /// Forgets the coalescing clock for a settled Transfer (issue #117): the
    /// row has left the feed after its final event, so no later tick can
    /// arrive for it.
    pub(crate) fn finish(&self, transfer_id: &str) {
        self.lock().progress.remove(transfer_id);
    }

    /// Ends the Session `session_token` (issue #118, docs/host-api.md §8.3):
    /// its open stream receives `session.ended` with `reason` and then ends. A
    /// token with no open stream is a no-op; a stream of another Session is
    /// never touched.
    pub(crate) fn session_ended(&self, session_token: &str, reason: &'static str) {
        let mut inner = self.lock();
        if let Some(subscriber) = inner.subscribers.remove(session_token) {
            end_subscriber(subscriber, reason);
        }
    }

    /// Ends the open streams of `device_id` except the one keyed by
    /// `keep_session_token` (issue #118): a revoked Device's Session, or every
    /// Session a newer one replaced. A new Session's own stream is kept, so the
    /// replacement never ends the successor; an unrelated Device's stream is
    /// never touched.
    pub(crate) fn device_sessions_ended(
        &self,
        device_id: &str,
        keep_session_token: Option<&str>,
        reason: &'static str,
    ) {
        let mut inner = self.lock();
        let ended: Vec<String> = inner
            .subscribers
            .iter()
            .filter(|(token, subscriber)| {
                subscriber.device_id == device_id && Some(token.as_str()) != keep_session_token
            })
            .map(|(token, _)| token.clone())
            .collect();
        for token in ended {
            if let Some(subscriber) = inner.subscribers.remove(&token) {
                end_subscriber(subscriber, reason);
            }
        }
    }

    /// Ends every open stream with `reason` and forgets every tick clock
    /// (issues #117, #118): a Stop drops the Run State's Sessions, so every
    /// stream receives `session.ended` and ends before the server task is
    /// aborted.
    pub(crate) fn all_sessions_ended(&self, reason: &'static str) {
        let mut inner = self.lock();
        for (_, subscriber) in inner.subscribers.drain() {
            end_subscriber(subscriber, reason);
        }
        inner.progress.clear();
    }

    /// How many stream bodies are still open. `Host::stop` polls this after
    /// [`FeedHub::all_sessions_ended`] so it aborts the server only once the
    /// `host_stopped` frames were flushed and the connections closed (issue
    /// #118).
    pub(crate) fn live_streams(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Sends `frame` to every stream subscribed for `device_id`. A receiver
    /// that has gone away is dropped, so a client disconnect never leaves a
    /// dead Subscriber behind.
    fn broadcast(&self, device_id: &str, frame: Bytes) {
        let mut inner = self.lock();
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.device_id != device_id {
                return true;
            }
            subscriber
                .sender
                .send(FeedMessage::Frame(frame.clone()))
                .is_ok()
        });
    }
}

/// Queues `session.ended` with `reason`, then the stream's end (issue #118,
/// docs/host-api.md §8.3): the event is flushed by the body before it closes,
/// because the channel delivers the frame ahead of `Close`.
fn end_subscriber(subscriber: Subscriber, reason: &str) {
    let _ = subscriber
        .sender
        .send(FeedMessage::Frame(session_ended_frame(reason)));
    let _ = subscriber.sender.send(FeedMessage::Close);
}

/// The body of one `GET /api/events` response: the opening `retry` + `snapshot`
/// chunk, then the queued `transfer`/`progress` frames, with a `: keepalive`
/// comment whenever the stream has been idle for the configured interval
/// (issue #117).
struct FeedStream {
    receiver: mpsc::UnboundedReceiver<FeedMessage>,
    keepalive: tokio::time::Interval,
    /// The opening `retry: 3000` + `snapshot` bytes, emitted on the first poll.
    opening: Option<Bytes>,
    /// The hub's open-stream counter, decremented when this body drops
    /// (issue #118).
    live: Arc<AtomicUsize>,
}

impl Stream for FeedStream {
    type Item = Result<Bytes, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // `FeedStream` is Unpin, so the fields can be used directly.
        let this = &mut *self;
        if let Some(opening) = this.opening.take() {
            return Poll::Ready(Some(Ok(opening)));
        }
        match this.receiver.poll_recv(cx) {
            Poll::Ready(Some(FeedMessage::Frame(frame))) => {
                return Poll::Ready(Some(Ok(frame)));
            }
            // The Session's newer connection replaced this one, or it is
            // gone: end the stream (issue #117).
            Poll::Ready(Some(FeedMessage::Close)) | Poll::Ready(None) => {
                return Poll::Ready(None);
            }
            Poll::Pending => {}
        }
        match this.keepalive.poll_tick(cx) {
            Poll::Ready(_) => Poll::Ready(Some(Ok(Bytes::from_static(b": keepalive\n\n")))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for FeedStream {
    fn drop(&mut self) {
        // The response body is finished or the connection went away: the hub
        // may now count this stream as ended (issue #118).
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Builds the stream body for a newly registered Session: `retry: 3000`, one
/// `snapshot` event, then the queued deltas and keepalives (issue #117).
pub(crate) fn stream(
    receiver: mpsc::UnboundedReceiver<FeedMessage>,
    keepalive: Duration,
    snapshot: &[TransferView],
    live: Arc<AtomicUsize>,
) -> impl Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static {
    let mut opening = String::from("retry: 3000\n\n");
    opening.push_str(&String::from_utf8_lossy(&snapshot_frame(snapshot)));
    // `tokio::time::interval` rejects a zero period; a test never asks for one,
    // but a 1 ms floor keeps the hook safe.
    let keepalive = keepalive.max(Duration::from_millis(1));
    FeedStream {
        receiver,
        // Start the first keepalive one interval from now, so a freshly opened
        // stream is not immediately followed by a comment.
        keepalive: tokio::time::interval_at(tokio::time::Instant::now() + keepalive, keepalive),
        opening: Some(Bytes::from(opening)),
        live,
    }
}

/// Renders a `transfer` frame for one Transfers state change (docs/host-api.md
/// §8.3).
fn transfer_frame(view: &TransferView) -> Bytes {
    let data = serde_json::json!({ "transfer": view });
    frame("transfer", &data)
}

/// Renders a `progress` frame (docs/host-api.md §8.3).
fn progress_frame(transfer_id: &str, bytes: u64, size: u64) -> Bytes {
    let data = serde_json::json!({
        "transfer_id": transfer_id,
        "bytes": bytes,
        "size": size,
    });
    frame("progress", &data)
}

/// Renders a `session.ended` frame (docs/host-api.md §8.3, issue #118).
fn session_ended_frame(reason: &str) -> Bytes {
    let data = serde_json::json!({ "reason": reason });
    frame("session.ended", &data)
}

/// Renders the one `snapshot` event of a connection (docs/host-api.md §8.3).
/// `offers` stays an empty array until Offers land in #23 (additive, no
/// protocol bump).
fn snapshot_frame(transfers: &[TransferView]) -> Bytes {
    let data = serde_json::json!({
        "transfers": transfers,
        "offers": Vec::<serde_json::Value>::new(),
    });
    frame("snapshot", &data)
}

/// Renders one SSE frame: the event name and its JSON body on `data`, then the
/// blank line that terminates it.
fn frame(event: &str, data: &serde_json::Value) -> Bytes {
    let json = serde_json::to_string(data).expect("an SSE payload serializes");
    Bytes::from(format!("event: {event}\ndata: {json}\n\n"))
}
