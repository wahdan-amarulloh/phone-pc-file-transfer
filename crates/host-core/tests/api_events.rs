//! Seam 1: the Progress Feed, `GET /api/events` (issue #117,
//! docs/host-api.md §4, §8.3).
//!
//! The tests open the stream over plain HTTP with a cookie-jar client and parse
//! the Server-Sent Events frames — status, headers, event names and payloads —
//! then drive real downloads over raw TCP or the same cookie jar. Assertions are
//! on the wire, never on the Host's internals.

mod harness;

use std::time::Duration;

use harness::{Fixture, SseReader};
use serde_json::Value;
use tokio::io::AsyncReadExt;

/// A file large enough that the Host cannot finish writing it into kernel
/// socket buffers while the test reads only part of it, so a mid-stream
/// Transfer is observably `running` and a dropped connection pauses it.
const DOWNLOAD_SIZE: usize = 8 * 1024 * 1024;
/// How many body bytes are read before pausing or dropping the connection.
const PARTIAL_READ: usize = 16 * 1024;

/// Pairs a second, distinct Web Client (its own cookie jar and User-Agent) and
/// returns its Session cookie.
async fn pair_second(fixture: &Fixture) -> String {
    let response = fixture
        .host
        .second_client()
        .post(format!("{}/api/pair", fixture.host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("the second client pairs");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "the second client pairs"
    );
    response
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("pairing sets the second Session cookie")
        .to_string()
}

#[tokio::test]
async fn an_events_stream_requires_a_live_session() {
    let mut fixture = Fixture::start().await;

    // The second client never paired, so it presents no Session cookie: the
    // route is 401 `session_required` (docs/host-api.md §4, §8.3).
    let response = fixture
        .host
        .second_client()
        .get(format!("{}/api/events", fixture.url()))
        .send()
        .await
        .expect("GET /api/events reaches the Host");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "an event stream without a live Session is 401"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(
        body["error"]["code"].as_str(),
        Some("session_required"),
        "the body carries the contract's error code"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_live_session_opens_with_retry_and_one_empty_snapshot() {
    let mut fixture = Fixture::start().await;

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    assert_eq!(
        reader.status(),
        reqwest::StatusCode::OK,
        "a live Session opens the feed"
    );
    assert_eq!(
        reader.header(reqwest::header::CONTENT_TYPE).as_deref(),
        Some("text/event-stream"),
        "the feed is an SSE stream"
    );
    assert_eq!(
        reader.header(reqwest::header::CACHE_CONTROL).as_deref(),
        Some("no-store"),
        "the feed is never cached"
    );

    // The stream starts with `retry: 3000`, then exactly one snapshot event.
    let retry = reader.expect_frame().await;
    assert_eq!(
        retry.retry.as_deref(),
        Some("3000"),
        "the stream opens with the reconnect delay"
    );
    let snapshot = reader.expect_frame().await;
    assert_eq!(
        snapshot.event.as_deref(),
        Some("snapshot"),
        "the first event is the snapshot"
    );
    let body = snapshot.json();
    assert_eq!(
        body["transfers"],
        serde_json::json!([]),
        "nothing has moved yet"
    );
    assert_eq!(
        body["offers"],
        serde_json::json!([]),
        "offers stay an empty array until #23"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_snapshot_carries_the_sessions_current_non_terminal_transfers() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Pause a download mid-response: the row is non-terminal and stays visible.
    let mut raw = fixture.raw_get("big.bin", None).await;
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");
    drop(raw.stream);
    wait_for_state(&fixture, "paused").await;

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let snapshot = reader.expect_frame().await;
    assert_eq!(snapshot.event.as_deref(), Some("snapshot"));
    let body = snapshot.json();
    let transfers = body["transfers"]
        .as_array()
        .expect("the snapshot carries a transfers array");
    assert_eq!(
        transfers.len(),
        1,
        "the paused Transfer is in the snapshot, got: {body}"
    );
    assert_eq!(
        transfers[0]["state"].as_str(),
        Some("paused"),
        "the snapshot carries the current state"
    );
    assert_eq!(
        transfers[0]["reason"].as_str(),
        Some("device_offline"),
        "the paused reason is the dropped Device"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_download_emits_running_progress_and_done() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);
    // A long coalescing interval makes the two allowed ticks observable: the
    // first byte tick and the forced final tick before `done`.
    fixture.host.set_feed_timings(60_000, 60_000);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    let body = fixture.fetch(fixture.host.client(), "big.bin").await;
    assert_eq!(body.len(), DOWNLOAD_SIZE, "the whole file is served");

    // Read frames until the final `transfer` event, collecting the deltas.
    let mut transfers: Vec<Value> = Vec::new();
    let mut progress: Vec<Value> = Vec::new();
    loop {
        let frame = reader.expect_frame().await;
        match frame.event.as_deref() {
            Some("transfer") => {
                let record = frame.json()["transfer"].clone();
                let terminal = record["state"].as_str() == Some("done");
                transfers.push(record);
                if terminal {
                    break;
                }
            }
            Some("progress") => progress.push(frame.json()),
            _ => {}
        }
    }

    let running = &transfers[0];
    assert_eq!(
        running["state"].as_str(),
        Some("running"),
        "the download starts with a running event, got: {transfers:?}"
    );
    assert_eq!(
        running["direction"].as_str(),
        Some("host_to_device"),
        "the direction is the download"
    );
    assert_eq!(
        running["name"].as_str(),
        Some("big.bin"),
        "the event names the file"
    );
    let transfer_id = running["transfer_id"]
        .as_str()
        .expect("the event carries the transfer id")
        .to_string();

    assert_eq!(
        progress.len(),
        2,
        "one coalesced tick plus the forced final tick, got: {progress:?}"
    );
    let first = &progress[0];
    let last = &progress[1];
    assert_eq!(
        first["transfer_id"].as_str(),
        Some(transfer_id.as_str()),
        "the tick names the Transfer"
    );
    assert!(
        first["bytes"].as_u64().unwrap() > 0
            && first["bytes"].as_u64().unwrap() < DOWNLOAD_SIZE as u64,
        "the first tick carries the Host's streaming count so far, got: {first}"
    );
    assert_eq!(
        last["bytes"].as_u64(),
        Some(DOWNLOAD_SIZE as u64),
        "the last tick carries the Host's final byte count"
    );
    assert_eq!(
        last["size"].as_u64(),
        Some(DOWNLOAD_SIZE as u64),
        "the tick carries the size"
    );

    let done = transfers.last().expect("a final transfer event");
    assert_eq!(
        done["state"].as_str(),
        Some("done"),
        "the last byte was written"
    );
    assert_eq!(
        done["bytes"].as_u64(),
        Some(DOWNLOAD_SIZE as u64),
        "the done event carries the full byte count"
    );
    assert_eq!(
        done["transfer_id"].as_str(),
        Some(transfer_id.as_str()),
        "the done event is for the same Transfer"
    );

    // `done` leaves the HTTP listing once its final event is sent.
    assert!(
        fixture
            .listed_transfers(fixture.host.client())
            .await
            .is_empty(),
        "a done Transfer leaves the listing"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_dropped_response_pauses_and_a_range_continues_the_same_transfer() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    let range_start = PARTIAL_READ as u64;
    let range = format!("bytes={range_start}-");

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    // Start the download, then drop the connection mid-response.
    let mut raw = fixture.raw_get("big.bin", None).await;
    assert_eq!(raw.status, 200, "a full download is 200");
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");
    drop(raw.stream);

    let paused = loop {
        let record = reader.next_event("transfer").await.json()["transfer"].clone();
        if record["state"].as_str() == Some("paused") {
            break record;
        }
    };
    assert_eq!(
        paused["state"].as_str(),
        Some("paused"),
        "the dropped connection pauses the row"
    );
    assert_eq!(
        paused["reason"].as_str(),
        Some("device_offline"),
        "the pause reason is the dropped Device"
    );
    let transfer_id = paused["transfer_id"]
        .as_str()
        .expect("the paused event carries the id")
        .to_string();

    // A `Range` request for the same file and Session continues the same row.
    let mut resumed = fixture.raw_get("big.bin", Some(&range)).await;
    assert_eq!(resumed.status, 206, "the resume is 206");
    let mut tail = Vec::new();
    resumed
        .stream
        .read_to_end(&mut tail)
        .await
        .expect("the resumed tail arrives");
    assert_eq!(
        tail.len(),
        DOWNLOAD_SIZE - PARTIAL_READ,
        "the whole tail is served"
    );

    // Read until the resumed Transfer settles: it is the same id, and the
    // `running` event was emitted for the continuation.
    let mut saw_running = false;
    let done = loop {
        let frame = reader.next_event("transfer").await.json();
        let record = frame["transfer"].clone();
        assert_eq!(
            record["transfer_id"].as_str(),
            Some(transfer_id.as_str()),
            "the events stay on the same Transfer"
        );
        match record["state"].as_str() {
            Some("running") => saw_running = true,
            Some("done") => break record,
            other => panic!("unexpected state {other:?} in the resumed stream"),
        }
    };
    assert!(saw_running, "the resume emits a running event");
    assert_eq!(
        done["bytes"].as_u64(),
        Some(DOWNLOAD_SIZE as u64),
        "the resumed Transfer completes"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_source_change_mid_response_fails_and_stays_listed() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    // Read part of the body, then rewrite the source mid-response.
    let mut raw = fixture.raw_get("big.bin", None).await;
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");
    fixture.write("big.bin", &vec![b'y'; DOWNLOAD_SIZE / 4]);

    // Drain the aborted response.
    let mut received = 0u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    while received < raw.content_length {
        match raw.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => received += n as u64,
        }
    }
    assert!(
        received < raw.content_length,
        "the rewritten source aborts the response"
    );

    let failed = loop {
        let record = reader.next_event("transfer").await.json()["transfer"].clone();
        if record["state"].as_str() == Some("failed") {
            break record;
        }
    };
    assert_eq!(
        failed["state"].as_str(),
        Some("failed"),
        "the mid-response change fails the row"
    );
    assert_eq!(
        failed["reason"].as_str(),
        Some("source_changed"),
        "the failure reason is the changed source"
    );

    // A failed Transfer stays listed, unlike `done`.
    let listed = fixture.listed_transfers(fixture.host.client()).await;
    assert_eq!(
        listed.len(),
        1,
        "a failed Transfer stays listed, got: {listed:?}"
    );
    assert_eq!(
        listed[0]["state"].as_str(),
        Some("failed"),
        "the listed row is the failed one"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_second_connection_replaces_the_first() {
    let mut fixture = Fixture::start().await;

    let mut first = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = first.expect_frame().await;
    let _snapshot = first.expect_frame().await;

    // A second connection for the same Session: it gets its own retry and
    // snapshot, and the first stream ends.
    let mut second = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let retry = second.expect_frame().await;
    assert_eq!(
        retry.retry.as_deref(),
        Some("3000"),
        "the replacement stream opens with retry"
    );
    let snapshot = second.expect_frame().await;
    assert_eq!(
        snapshot.event.as_deref(),
        Some("snapshot"),
        "the replacement stream gets its own snapshot"
    );

    // The first stream is closed: reading it reaches EOF in bounded time.
    tokio::time::timeout(Duration::from_secs(3), async {
        while first.next_frame().await.is_some() {}
    })
    .await
    .expect("the replaced stream should end");

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_keepalive_comment_arrives_on_an_idle_stream() {
    let mut fixture = Fixture::start().await;
    fixture.host.set_feed_timings(250, 50);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    let keepalive = reader.expect_frame().await;
    assert_eq!(
        keepalive.comment.as_deref(),
        Some("keepalive"),
        "an idle stream ticks a keepalive comment"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn events_never_cross_sessions() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    // A short keepalive keeps the idle read bounded without long waits.
    fixture.host.set_feed_timings(250, 50);
    let _second_cookie = pair_second(&fixture).await;

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    // The second Session downloads; the first Session's stream must see none of
    // its Transfers.
    let body = fixture.fetch(fixture.host.second_client(), "big.bin").await;
    assert_eq!(body.len(), DOWNLOAD_SIZE);

    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, reader.next_frame()).await {
            Ok(Some(frame)) => match frame.event.as_deref() {
                Some("transfer") | Some("progress") => {
                    panic!("another Session's event leaked into this stream: {frame:?}")
                }
                _ => {}
            },
            _ => break,
        }
    }

    fixture.host.stop().await;
}

/// Fetches `/api/events` presenting `token` as the `host_session` cookie on a
/// bare client (no jar), so a dead Session's cookie is probed independently of
/// any cookie jar.
async fn events_with_token(fixture: &Fixture, token: &str) -> reqwest::Response {
    reqwest::Client::new()
        .get(format!("{}/api/events", fixture.url()))
        .header(reqwest::header::COOKIE, format!("host_session={token}"))
        .send()
        .await
        .expect("the bare client reaches the Host")
}

/// The `device_id` of the Session `client` holds, from `GET /api/session`.
async fn session_device_id(fixture: &Fixture, client: &reqwest::Client) -> String {
    let body = client
        .get(format!("{}/api/session", fixture.url()))
        .send()
        .await
        .expect("GET /api/session reaches the Host")
        .json::<Value>()
        .await
        .expect("the session body is JSON");
    body["device"]["device_id"]
        .as_str()
        .expect("the Session object carries its Device")
        .to_string()
}

/// Reads until a `session.ended` frame arrives, asserts its reason, then reads
/// to EOF — failing unless the stream ends and exactly one `session.ended` was
/// delivered (docs/host-api.md §8.3: the event once, then the stream closes).
async fn expect_ended_then_closed(reader: &mut SseReader, reason: &str) {
    let frame = reader.next_event("session.ended").await;
    assert_eq!(
        frame.event.as_deref(),
        Some("session.ended"),
        "the stream carries the lifecycle event"
    );
    assert_eq!(
        frame.json()["reason"].as_str(),
        Some(reason),
        "the event names the contract's reason"
    );

    let mut extra = 0;
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = reader.next_frame().await {
            if frame.event.as_deref() == Some("session.ended") {
                extra += 1;
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the stream should end after session.ended");
    assert_eq!(extra, 0, "session.ended is delivered exactly once");
}

/// Reads `reader` for `window`, failing if it ever receives a `session.ended`
/// or ends: an unrelated Session's stream must survive another Session's end.
async fn expect_no_session_ended(reader: &mut SseReader, window: Duration) {
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        match tokio::time::timeout(remaining, reader.next_frame()).await {
            Ok(Some(frame)) => assert_ne!(
                frame.event.as_deref(),
                Some("session.ended"),
                "an unrelated Session received session.ended: {frame:?}"
            ),
            Ok(None) => panic!("an unrelated Session's stream ended"),
            Err(_) => return,
        }
    }
}

#[tokio::test]
async fn delete_session_sends_left_then_closes_and_the_cookie_is_dead() {
    let mut fixture = Fixture::start().await;

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    let response = fixture
        .host
        .client()
        .delete(format!("{}/api/session", fixture.url()))
        .send()
        .await
        .expect("DELETE /api/session reaches the Host");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::NO_CONTENT,
        "ending the Session is 204"
    );

    expect_ended_then_closed(&mut reader, "left").await;

    // After the end, the now-dead cookie is 401 `session_required`.
    let response = events_with_token(&fixture, &fixture.session_cookie).await;
    assert_eq!(
        response.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "a dead cookie cannot open the feed"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(
        body["error"]["code"].as_str(),
        Some("session_required"),
        "the body carries the contract's error code"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn revoking_the_devices_control_face_sends_revoked_and_closes() {
    let mut fixture = Fixture::start().await;
    let device_id = session_device_id(&fixture, fixture.host.client()).await;

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    fixture
        .host
        .revoke_device(&device_id)
        .expect("revoking a connected Device succeeds");

    expect_ended_then_closed(&mut reader, "revoked").await;

    let response = events_with_token(&fixture, &fixture.session_cookie).await;
    assert_eq!(
        response.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "a revoked Session's cookie cannot open the feed"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_repair_sends_replaced_only_to_the_replaced_sessions_stream() {
    let mut fixture = Fixture::start().await;
    // A short keepalive keeps the "no event" reads bounded.
    fixture.host.set_feed_timings(250, 50);
    let _second_cookie = pair_second(&fixture).await;

    let mut replaced = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = replaced.expect_frame().await;
    let _snapshot = replaced.expect_frame().await;
    let mut other = SseReader::open(fixture.host.second_client(), &fixture.url()).await;
    let _retry = other.expect_frame().await;
    let _snapshot = other.expect_frame().await;

    // The same browser and address re-pairs: the old Session is replaced.
    let response = fixture
        .host
        .client()
        .post(format!("{}/api/pair", fixture.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("the re-pair reaches the Host");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "the re-pair is admitted"
    );

    expect_ended_then_closed(&mut replaced, "replaced").await;

    // The new Session's stream opens fresh and is not the ended one.
    let mut fresh = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = fresh.expect_frame().await;
    let _snapshot = fresh.expect_frame().await;

    // Revoking the second Device ends only that Session's stream.
    let second_device_id = session_device_id(&fixture, fixture.host.second_client()).await;
    fixture
        .host
        .revoke_device(&second_device_id)
        .expect("revoking the second Device succeeds");
    expect_ended_then_closed(&mut other, "revoked").await;

    expect_no_session_ended(&mut fresh, Duration::from_millis(400)).await;

    fixture.host.stop().await;
}

#[tokio::test]
async fn stop_sends_host_stopped_to_every_stream_before_it_closes() {
    let mut fixture = Fixture::start().await;
    fixture.host.set_feed_timings(250, 50);
    let _second_cookie = pair_second(&fixture).await;

    let mut first = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = first.expect_frame().await;
    let _snapshot = first.expect_frame().await;
    let mut second = SseReader::open(fixture.host.second_client(), &fixture.url()).await;
    let _retry = second.expect_frame().await;
    let _snapshot = second.expect_frame().await;

    // Stop flushes `host_stopped` to every open stream, then closes them; the
    // event is observed before the connection closes.
    fixture.host.stop().await;

    expect_ended_then_closed(&mut first, "host_stopped").await;
    expect_ended_then_closed(&mut second, "host_stopped").await;
}

#[tokio::test]
async fn a_cancelled_download_emits_one_final_transfer_event_and_leaves_the_feed() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    // A long coalescing interval keeps the byte ticks sparse, so the frames this
    // test reads are the state changes.
    fixture.host.set_feed_timings(60_000, 60_000);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    // Start the download, read part of it, then cancel it from the control face
    // mid-stream (issue #119, docs/spec.md 55).
    let mut raw = fixture.raw_get("big.bin", None).await;
    assert_eq!(raw.status, 200, "a full download is 200");
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");
    let running = fixture
        .host
        .transfers()
        .into_iter()
        .next()
        .expect("the running download is one Transfer row");
    assert_eq!(running.state, "running");
    fixture
        .host
        .cancel_transfer(&running.transfer_id)
        .expect("a running download is cancellable");

    // The aborted response ends before its promised bytes.
    let mut received = 0u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    while received < raw.content_length {
        match raw.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => received += n as u64,
        }
    }
    assert!(
        received < raw.content_length,
        "a cancelled download ends before its promised bytes"
    );

    // Exactly one final `transfer` event carries the cancelled state and the
    // cancel reason.
    let cancelled = loop {
        let record = reader.next_event("transfer").await.json()["transfer"].clone();
        match record["state"].as_str() {
            Some("cancelled") => break record,
            Some("running") => {}
            other => panic!("unexpected state {other:?} before the cancel"),
        }
    };
    assert_eq!(
        cancelled["transfer_id"].as_str(),
        Some(running.transfer_id.as_str()),
        "the final event is for the cancelled Transfer"
    );
    assert_eq!(
        cancelled["reason"].as_str(),
        Some("cancelled_by_user"),
        "the final event names the cancel reason"
    );
    assert_eq!(
        cancelled["direction"].as_str(),
        Some("host_to_device"),
        "the direction is the download"
    );
    let bytes = cancelled["bytes"]
        .as_u64()
        .expect("the event carries its byte count");
    assert!(
        bytes >= PARTIAL_READ as u64 && bytes < DOWNLOAD_SIZE as u64,
        "the event carries the bytes written so far, got {bytes}"
    );

    // Nothing follows the cancel: no `progress` tick and no second terminal
    // event for the row (docs/host-api.md §8.3, issue #119).
    let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, reader.next_frame()).await {
            Ok(Some(frame)) => match frame.event.as_deref() {
                Some("progress") => panic!("a progress tick followed the cancel: {frame:?}"),
                Some("transfer") => panic!("a second Transfer event followed: {frame:?}"),
                _ => {}
            },
            Ok(None) => panic!("the feed ended after the cancel"),
            Err(_) => break,
        }
    }

    // `cancelled` is terminal: it leaves the listing and a fresh snapshot (the
    // feed's recovery path) no longer carries it.
    assert!(
        fixture
            .listed_transfers(fixture.host.client())
            .await
            .is_empty(),
        "a cancelled Transfer leaves the listing"
    );
    let mut reopened = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reopened.expect_frame().await;
    let snapshot = reopened.expect_frame().await;
    assert_eq!(
        snapshot.event.as_deref(),
        Some("snapshot"),
        "a fresh connection opens with its snapshot"
    );
    assert_eq!(
        snapshot.json()["transfers"],
        serde_json::json!([]),
        "the cancelled row is gone from the feed"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn cancelling_a_completed_download_emits_no_cancelled_event() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    fixture.host.set_feed_timings(60_000, 60_000);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    // Complete a whole download first.
    let body = fixture.fetch(fixture.host.client(), "big.bin").await;
    assert_eq!(body.len(), DOWNLOAD_SIZE, "the whole file is served");
    let done = loop {
        let record = reader.next_event("transfer").await.json()["transfer"].clone();
        if record["state"].as_str() == Some("done") {
            break record;
        }
    };

    // Cancelling the finished Transfer is the typed closed error, and the feed
    // carries no `cancelled` event: a completed row is never changed, so a
    // cancel can never be reported over a `done` (issue #119).
    assert_eq!(
        fixture
            .host
            .cancel_transfer(done["transfer_id"].as_str().unwrap()),
        Err(host_core::TransferActionError::Closed),
        "a done Transfer is not cancellable"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, reader.next_frame()).await {
            Ok(Some(frame)) => assert_ne!(
                frame.event.as_deref(),
                Some("transfer"),
                "a refused cancel emits no Transfer event: {frame:?}"
            ),
            Ok(None) => panic!("the feed ended"),
            Err(_) => break,
        }
    }
    assert_eq!(
        fixture
            .host
            .transfers()
            .into_iter()
            .next()
            .expect("the done row")
            .state,
        "done",
        "the completed row is unchanged"
    );

    fixture.host.stop().await;
}

/// Polls the control face until the single Transfer row reaches `state`.
async fn wait_for_state(fixture: &Fixture, state: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let rows = fixture.host.transfers();
        if rows.iter().any(|row| row.state == state) {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("no Transfer reached {state}: {rows:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
