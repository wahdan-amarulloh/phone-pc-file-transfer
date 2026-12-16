//! Seam 1: `Host::stop` aborts active Transfers and keeps resumable Partials
//! (issue #130, docs/host-api.md §6.1–§6.5, §8.2, §8.3).
//!
//! The tests drive a real Host in-process on an ephemeral port with temporary
//! Shared and Receive Folders: raw TCP downloads from `/api/files`, receives
//! through `POST /api/receive` plus partially written `PUT`s, and `GET
//! /api/events` feed streams parsed one SSE block at a time. Assertions are on
//! status codes, bodies, bytes on disk and feed payloads — never on the Host's
//! internals.
//!
//! Offers are still backlog (#23, #48–#50): `docs/host-api.md` §8.2's `offers`
//! array is always empty, so there is nothing for a Stop to end and this suite
//! adds no Offer store, route or persisted state.

mod harness;

use std::time::Duration;

use harness::{
    file_holding, files_under, pair_companion, payload, post_receive, post_receive_with, put_at,
    receive_body, resume_query, Fixture, SseReader, TestHost,
};
use serde_json::Value;
use tokio::io::AsyncReadExt;

/// The size of the downloaded file: large enough that the Host cannot finish
/// writing it into kernel socket buffers while the test reads only part of it,
/// so an in-flight download is observably `running` with partial `bytes`.
const DOWNLOAD_SIZE: usize = 8 * 1024 * 1024;
/// How many body bytes the test reads before pausing on the connection.
const PARTIAL_READ: usize = 16 * 1024;
/// The quiet window the test observes after a Stop to catch bytes or events
/// that arrive late.
const QUIET: Duration = Duration::from_millis(300);

// ---- the tests --------------------------------------------------------------

/// Issue #130, criterion 1: a Stop aborts a running `host_to_device` download.
/// The in-flight response ends before its promised bytes, no byte of it arrives
/// afterwards, and the Transfer row's byte count never advances again (the row
/// is gone from the control face for good).
#[tokio::test]
async fn stop_aborts_a_running_download_and_counts_no_more_bytes() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);

    // Start the download, read part of it, and observe the running row.
    let mut raw = fixture.raw_get("big.bin", None).await;
    assert_eq!(raw.status, 200, "a full download is 200");
    assert_eq!(
        raw.content_length, DOWNLOAD_SIZE as u64,
        "the download promises the whole file, so the abort is measured against it"
    );
    let mut prefix = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut prefix)
        .await
        .expect("the body starts");
    assert_eq!(
        &prefix[..],
        &contents[..PARTIAL_READ],
        "the body is the file's bytes"
    );
    let transfers = fixture.host.transfers();
    assert_eq!(
        transfers.len(),
        1,
        "the running download is one Transfer row"
    );
    assert_eq!(transfers[0].state, "running");

    fixture.host.stop().await;

    // The aborted response ends before its promised bytes...
    let mut received = PARTIAL_READ as u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(2), raw.stream.read(&mut chunk)).await;
        match read {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(count)) => received += count as u64,
        }
    }
    assert!(
        received < raw.content_length,
        "an aborted download ends before its promised bytes: \
         received {received} of {}",
        raw.content_length
    );

    // ...and counts no more bytes afterwards: the connection stays ended
    // through a quiet window.
    tokio::time::sleep(QUIET).await;
    match tokio::time::timeout(QUIET, raw.stream.read(&mut chunk)).await {
        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => {}
        Ok(Ok(count)) => panic!("{count} more bytes arrived after the Stop"),
    }

    // The control face reports no Transfers — the aborted row's byte count
    // cannot advance — and none reappear.
    assert!(
        fixture.host.transfers().is_empty(),
        "the aborted Transfer is gone from the control face"
    );
    tokio::time::sleep(QUIET).await;
    assert!(
        fixture.host.transfers().is_empty(),
        "the aborted Transfer does not reappear, got: {:?}",
        fixture.host.transfers()
    );
}

/// Issue #130, criterion 2: a Stop keeps the `device_to_host` Partial — the
/// `.part` file and its sidecar — on disk, and a fresh Session after the next
/// Start resumes the receive at the held byte count rather than from zero,
/// then finalizes on a size match.
#[tokio::test]
async fn stop_keeps_the_partial_and_the_next_start_resumes_it_at_the_held_bytes() {
    let mut host = TestHost::new();
    let receive_folder = host.receive_folder().to_path_buf();
    host.set_receive_folder(Some(&receive_folder))
        .expect("setting the Receive Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    let (device_id, device_token) = pair_companion(&host, "Pixel 6a").await;

    let size = 30u64;
    let modified = 1730000000000u64;
    let all = payload(30, 5);
    let prefix = all[..12].to_vec();
    let rest = all[12..].to_vec();

    let (status, opened) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let final_name = opened["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();

    // The first 12 bytes are held; the connection is still open when the Stop
    // lands.
    let (status, body) = put_at(&host, &transfer_id, 0, &prefix).await;
    assert_eq!(status, 200);
    assert_eq!(body["bytes"], 12);

    host.stop().await;

    // The Partial survives the Stop on disk: the file holding the sent bytes
    // and its sidecar (the one other file under the Receive Folder).
    let part = file_holding(&receive_folder, &prefix)
        .expect("the Partial file holds the sent bytes after the Stop");
    let files = files_under(&receive_folder);
    assert_eq!(
        files.len(),
        2,
        "exactly the Partial and its sidecar survive the Stop, got: {files:?}"
    );
    assert!(
        files.contains(&part),
        "the held-bytes file is one of the survivors, got: {files:?}"
    );

    // A fresh Session after the next Start: the Device Token signs the same
    // Device back in.
    host.start().await;
    let response = host
        .client()
        .post(format!("{}/api/session", host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_token": device_token,
        }))
        .send()
        .await
        .expect("POST /api/session reaches the Host");
    assert_eq!(
        response.status().as_u16(),
        200,
        "the Device Token signs in on the new run"
    );
    let session: Value = response.json().await.expect("the session body is JSON");
    assert_eq!(session["device"]["device_id"], device_id);

    // The resume query reports the bytes held — not zero.
    let (status, query) = resume_query(&host, "clip.mp4", size, modified, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(query["match"]["transfer_id"], transfer_id);
    assert_eq!(
        query["match"]["bytes"], 12,
        "the resume reports the held bytes, not from zero"
    );

    // POST re-opens the Partial at the held bytes, and the PUT at the sidecar's
    // offset finishes the Transfer.
    let (status, resumed) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 200, "the Partial re-opens after the Stop");
    assert_eq!(resumed["transfer_id"], transfer_id);
    assert_eq!(resumed["bytes"], 12);
    assert_eq!(resumed["state"], "running");

    let (status, body) = put_at(&host, &transfer_id, 12, &rest).await;
    assert_eq!(status, 200, "the resumed PUT finishes: {body}");
    assert_eq!(body["state"], "done");
    assert_eq!(body["bytes"], size);

    // The Transfer succeeded only on the size match.
    let finished =
        std::fs::read(receive_folder.join(&final_name)).expect("the finished file reads");
    assert_eq!(finished, all, "the bytes survived the Stop in order");
    assert_eq!(finished.len() as u64, size, "the file's length equals size");

    host.stop().await;
}

/// Issue #130, criterion 3: an open Progress Feed stream receives
/// `session.ended` with `host_stopped` and no later `transfer` or `progress`
/// event, then the stream closes.
#[tokio::test]
async fn stop_ends_an_open_feed_with_host_stopped_and_no_later_transfer_or_progress() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);
    // The coalescing interval stays at the production default; only the 15 s
    // keepalive is shortened, so a late keepalive block cannot sit unnoticed in
    // the "no event" window.
    fixture.host.set_feed_timings(250, 50);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.host.url()).await;
    let retry = reader.expect_frame().await;
    assert_eq!(
        retry.retry.as_deref(),
        Some("3000"),
        "the stream opens with the contract's retry directive"
    );
    let _snapshot = reader.expect_frame().await;

    // The download is live on the feed: its opening `transfer` event arrives.
    let mut raw = fixture.raw_get("big.bin", None).await;
    assert_eq!(raw.status, 200);
    assert_eq!(
        raw.content_length, DOWNLOAD_SIZE as u64,
        "the download promises the whole file"
    );
    let _transfer = reader.next_event("transfer").await;
    let mut prefix = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut prefix)
        .await
        .expect("the body starts");
    assert_eq!(
        &prefix[..],
        &contents[..PARTIAL_READ],
        "the body is the file's bytes"
    );

    fixture.host.stop().await;

    // The stream carries `session.ended` with `host_stopped`...
    let ended = reader.next_event("session.ended").await;
    assert_eq!(
        ended.json()["reason"].as_str(),
        Some("host_stopped"),
        "the event names the contract's reason"
    );

    // ...and no `transfer` or `progress` event after it, then the stream
    // closes.
    let mut late = 0;
    let mut ended_seen = 0;
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = reader.next_frame().await {
            match frame.event.as_deref() {
                Some("session.ended") => ended_seen += 1,
                Some("transfer") | Some("progress") => late += 1,
                _ => {}
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the feed stream should end after host_stopped"
    );
    assert_eq!(
        late, 0,
        "no transfer or progress event follows host_stopped"
    );
    assert_eq!(ended_seen, 0, "session.ended is delivered exactly once");
}

/// Issue #130, criterion 4: after a Stop the control face lists no Transfers
/// (both directions), and the next Start never resurrects a stale row — the
/// pre-Stop Session cookie is dead, so it cannot read one back either.
#[tokio::test]
async fn stop_clears_the_listing_and_a_restart_resurrects_no_rows() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);

    // A running host_to_device download...
    let mut raw = fixture.raw_get("big.bin", None).await;
    assert_eq!(raw.status, 200);
    assert_eq!(
        raw.content_length, DOWNLOAD_SIZE as u64,
        "the download promises the whole file"
    );
    let mut prefix = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut prefix)
        .await
        .expect("the body starts");
    assert_eq!(
        &prefix[..],
        &contents[..PARTIAL_READ],
        "the body is the file's bytes"
    );

    // ...and a device_to_host receive, paired as a Companion App Device on the
    // second client's jar.
    let second = fixture.host.second_client();
    let pair = second
        .post(format!("{}/api/pair", fixture.host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_name": "Pixel 7",
            "model": "Pixel 7",
        }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(pair.status().as_u16(), 200);
    let (status, opened) = post_receive_with(
        second,
        &fixture.host.url(),
        &receive_body("shot.jpg", 64, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let receive_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    assert!(!receive_id.is_empty());

    // Both rows are live before the Stop.
    let before = fixture.listed_transfers(fixture.host.client()).await;
    assert_eq!(before.len(), 1, "the download is listed, got: {before:?}");
    let control = fixture.host.transfers();
    assert_eq!(
        control.len(),
        2,
        "the control face reports both rows, got: {control:?}"
    );

    fixture.host.stop().await;

    // After the Stop: no Transfers on the control face, in either direction.
    assert!(
        fixture.host.transfers().is_empty(),
        "the control face lists no Transfers after the Stop"
    );

    // The next Start resurrects no stale row: the pre-Stop Session cookie is
    // dead, so it cannot read one back, and a fresh Web Client Session sees an
    // empty listing too.
    fixture.host.start().await;
    let stale = reqwest::Client::new()
        .get(format!("{}/api/transfers", fixture.host.url()))
        .header(reqwest::header::COOKIE, fixture.session_cookie.clone())
        .send()
        .await
        .expect("GET /api/transfers reaches the restarted Host");
    assert_eq!(
        stale.status().as_u16(),
        401,
        "the pre-Stop cookie is dead after the restart"
    );
    let stale_body: Value = stale.json().await.expect("the error body is JSON");
    assert_eq!(
        stale_body["error"]["code"].as_str(),
        Some("session_required"),
        "a dead cookie gets the contract's error code"
    );

    let response = fixture
        .host
        .client()
        .post(format!("{}/api/pair", fixture.host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the restarted Host");
    assert_eq!(response.status().as_u16(), 200);
    let listed = fixture.listed_transfers(fixture.host.client()).await;
    assert!(
        listed.is_empty(),
        "the restart lists no Transfers, got: {listed:?}"
    );
    assert!(
        fixture.host.transfers().is_empty(),
        "the control face lists no Transfers after the restart"
    );

    fixture.host.stop().await;
}
