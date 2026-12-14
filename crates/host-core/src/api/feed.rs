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
//! Byte ticks are coalesced to at most one event per Transfer per configured
//! interval. The last tick for a Transfer is forced out just before that
//! Transfer's state-change event, so the client always sees the final byte
//! count before the row settles. Both timings default to the contract's
//! 250 ms / 15 s and can be shortened through the control face so a seam-1
//! test does not wait out the real keepalive.

use std::collections::HashMap;
use std::pin::Pin;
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
    /// drains, plus the keepalive interval to tick at.
    ///
    /// Any existing connection for the same Session is ended (`Close`), so the
    /// new stream replaces the old one (issue #117).
    pub(crate) fn register(
        &self,
        session_token: &str,
        device_id: &str,
    ) -> (mpsc::UnboundedReceiver<FeedMessage>, Duration) {
        let (sender, receiver) = mpsc::unbounded_channel();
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
        (receiver, inner.keepalive_interval)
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

    /// Ends every stream and forgets every tick clock (issue #117): a Stop
    /// drops the Run State's Transfer rows and Sessions, so no subscriber or
    /// coalescing entry may outlive it.
    pub(crate) fn clear(&self) {
        let mut inner = self.lock();
        for (_, subscriber) in inner.subscribers.drain() {
            let _ = subscriber.sender.send(FeedMessage::Close);
        }
        inner.progress.clear();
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

/// The body of one `GET /api/events` response: the opening `retry` + `snapshot`
/// chunk, then the queued `transfer`/`progress` frames, with a `: keepalive`
/// comment whenever the stream has been idle for the configured interval
/// (issue #117).
struct FeedStream {
    receiver: mpsc::UnboundedReceiver<FeedMessage>,
    keepalive: tokio::time::Interval,
    /// The opening `retry: 3000` + `snapshot` bytes, emitted on the first poll.
    opening: Option<Bytes>,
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

/// Builds the stream body for a newly registered Session: `retry: 3000`, one
/// `snapshot` event, then the queued deltas and keepalives (issue #117).
pub(crate) fn stream(
    receiver: mpsc::UnboundedReceiver<FeedMessage>,
    keepalive: Duration,
    snapshot: &[TransferView],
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
