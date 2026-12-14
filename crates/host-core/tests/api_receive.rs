//! Seam 1: Device→Host receive (issue #113, docs/host-api.md §6.1–§6.3): the
//! resume query and the open route, the persistent Partial and its sidecar, and
//! the control face's `device_to_host` Transfer rows. Driven in-process through
//! the cookie-jar HTTP client and the control face on an ephemeral port with
//! temporary folders. Assertions are on status codes, JSON payloads and bytes on
//! disk — never on the sidecar's filename or internal layout.

mod harness;

use harness::TestHost;
use serde_json::Value;

/// Pairs a Companion App Device through `POST /api/pair` (Approval off) and
/// returns its `device_id` and the one-time `device_token` (docs/host-api.md
/// §4.2). The session cookie lands in the client's jar.
async fn pair_companion(host: &TestHost, device_name: &str) -> (String, String) {
    let response = host
        .client()
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_name": device_name,
            "model": device_name,
        }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(
        response.status().as_u16(),
        200,
        "the Companion App pairs immediately with Approval off"
    );
    let body: Value = response.json().await.expect("the pair body is JSON");
    let device_id = body["device"]["device_id"]
        .as_str()
        .expect("the pair body carries a device_id")
        .to_string();
    let device_token = body["device_token"]
        .as_str()
        .expect("a new Companion Device is minted a device_token")
        .to_string();
    (device_id, device_token)
}

/// The JSON body of `POST /api/receive` (docs/host-api.md §6.3) for the given
/// identity; `source_path` and `folder` are optional.
fn receive_body(
    name: &str,
    size: u64,
    modified_ms: u64,
    source_path: Option<&str>,
    folder: Option<&str>,
) -> Value {
    let mut body = serde_json::json!({
        "name": name,
        "size": size,
        "modified_ms": modified_ms,
    });
    if let Some(source_path) = source_path {
        body["source_path"] = serde_json::Value::String(source_path.to_string());
    }
    if let Some(folder) = folder {
        body["folder"] = serde_json::Value::String(folder.to_string());
    }
    body
}

/// Sends `POST /api/receive` with the cookie jar's Session.
async fn post_receive(host: &TestHost, body: &Value) -> (u16, Value) {
    let response = host
        .client()
        .post(format!("{}/api/receive", host.url()))
        .json(body)
        .send()
        .await
        .expect("POST /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the receive body is JSON");
    (status, json)
}

/// Percent-encodes one query value the way the contract's examples spell them
/// (`%20` for a space), so the Host's literal-`+` path rule is respected.
fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Sends `GET /api/receive/resume` with the cookie jar's Session.
async fn resume_query(
    host: &TestHost,
    name: &str,
    size: u64,
    modified_ms: u64,
    source_path: Option<&str>,
    folder: Option<&str>,
) -> (u16, Value) {
    let mut query = format!(
        "name={}&size={size}&modified_ms={modified_ms}",
        encode_component(name)
    );
    if let Some(source_path) = source_path {
        query.push_str(&format!("&source_path={}", encode_component(source_path)));
    }
    if let Some(folder) = folder {
        query.push_str(&format!("&folder={}", encode_component(folder)));
    }
    let response = host
        .client()
        .get(format!("{}/api/receive/resume?{query}", host.url()))
        .send()
        .await
        .expect("GET /api/receive/resume reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the resume body is JSON");
    (status, json)
}

/// The error code of a contract error envelope.
fn error_code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

/// A started Host with the temporary Receive Folder set through the control
/// face and Approval off, so Companion Devices pair immediately.
async fn started_host() -> TestHost {
    let mut host = TestHost::new();
    let folder = host.receive_folder().to_path_buf();
    host.set_receive_folder(Some(&folder))
        .expect("setting the Receive Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    host
}

/// The one Transfer row the control face reports, failing with all rows when
/// there is not exactly one.
fn only_transfer(host: &TestHost) -> host_core::TransferRecord {
    let transfers = host.transfers();
    assert_eq!(
        transfers.len(),
        1,
        "the control face reports exactly one Transfer, got: {transfers:?}"
    );
    transfers.into_iter().next().expect("one Transfer row")
}

#[tokio::test]
async fn both_receive_routes_require_a_live_session() {
    let host = started_host().await;
    let bare = reqwest::Client::new();

    let resume = bare
        .get(format!("{}/api/receive/resume", host.url()))
        .query(&[
            ("name", "a.bin".to_string()),
            ("size", "1".to_string()),
            ("modified_ms", "2".to_string()),
        ])
        .send()
        .await
        .expect("the resume query reaches the Host");
    assert_eq!(resume.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = resume.json().await.expect("the error body is JSON");
    assert_eq!(
        error_code(&body),
        "session_required",
        "the body carries the contract's error code"
    );

    let open = bare
        .post(format!("{}/api/receive", host.url()))
        .json(&receive_body("a.bin", 1, 2, None, None))
        .send()
        .await
        .expect("the open request reaches the Host");
    assert_eq!(open.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = open.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "session_required");
}

#[tokio::test]
async fn a_fresh_transfer_is_201_with_the_full_transfer_object() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let (status, body) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201, "a fresh Transfer is 201");
    assert!(
        body["transfer_id"].as_str().is_some(),
        "the response mints a transfer_id: {body}"
    );
    assert_eq!(body["direction"], "device_to_host");
    assert_eq!(body["name"], "clip.mp4");
    assert_eq!(body["final_name"], "clip.mp4");
    assert_eq!(body["size"], 123);
    assert_eq!(body["bytes"], 0, "a fresh Partial holds no bytes");
    assert_eq!(body["state"], "running");
    assert_eq!(body["reason"], Value::Null);
    assert_eq!(body["device_id"], device_id);
    assert_eq!(body["folder_transfer_id"], Value::Null);
    assert_eq!(body["final_folder"], "", "absent folder is the root");
    assert_eq!(body["poll_after_ms"], Value::Null, "the queue is #12");
    assert!(
        body["created_ms"].as_u64().is_some(),
        "the response carries created_ms: {body}"
    );

    let transfer = only_transfer(&host);
    assert_eq!(
        transfer.transfer_id,
        body["transfer_id"].as_str().expect("a transfer_id"),
        "the opened Transfer is in the control face's list"
    );
    assert_eq!(transfer.direction, "device_to_host");
    assert_eq!(transfer.name, "clip.mp4");
    assert_eq!(transfer.size, 123);
    assert_eq!(transfer.bytes, 0);
    assert_eq!(transfer.state, "running");
    assert_eq!(transfer.reason, None);
    assert_eq!(transfer.device_id, device_id);

    host.stop().await;
}

#[tokio::test]
async fn a_resume_query_without_a_partial_answers_null() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, body) = resume_query(&host, "gone.mp4", 10, 5, None, None).await;
    assert_eq!(status, 200, "no match is not an error");
    assert_eq!(body["match"], Value::Null, "no Partial matches");

    host.stop().await;
}

#[tokio::test]
async fn a_second_post_with_the_same_identity_resumes() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (fresh_status, fresh) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(fresh_status, 201);
    let transfer_id = fresh["transfer_id"].as_str().expect("a transfer_id");
    let final_name = fresh["final_name"].as_str().expect("a final_name");

    // The resume query finds the Partial the fresh open created.
    let (status, body) = resume_query(&host, "clip.mp4", 123, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["match"]["transfer_id"], *transfer_id,
        "the query answers the same transfer_id"
    );
    assert_eq!(body["match"]["bytes"], 0);
    assert_eq!(body["match"]["final_name"], *final_name);

    // The second POST with all six identity fields equal resumes.
    let (status, resumed) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 200, "a resumed Partial is 200");
    assert_eq!(
        resumed["transfer_id"], *transfer_id,
        "the resume keeps the same transfer_id"
    );
    assert_eq!(resumed["final_name"], *final_name);
    assert_eq!(resumed["bytes"], 0);
    assert_eq!(resumed["state"], "running");

    // No second Partial and no second Transfer row.
    assert_eq!(host.transfers().len(), 1, "no second Transfer row");

    host.stop().await;
}

#[tokio::test]
async fn changing_any_identity_field_starts_a_fresh_transfer() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let base = receive_body(
        "clip.mp4",
        123,
        1730000000000,
        Some("/storage/emulated/0/DCIM/clip.mp4"),
        Some("Phone backups"),
    );
    let (status, first) = post_receive(&host, &base).await;
    assert_eq!(status, 201, "the first open is fresh");
    let first_id = first["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // A change of the source name is a fresh Transfer, and the resume query
    // for the changed identity finds no match.
    let (status, changed) = post_receive(
        &host,
        &receive_body(
            "other.mp4",
            123,
            1730000000000,
            Some("/storage/emulated/0/DCIM/clip.mp4"),
            Some("Phone backups"),
        ),
    )
    .await;
    assert_eq!(status, 201, "a changed name is a fresh Transfer");
    assert_ne!(
        changed["transfer_id"], first_id,
        "a changed name mints a new transfer_id"
    );
    let (status, query) = resume_query(
        &host,
        "other.mp4",
        123,
        1730000000000,
        Some("/storage/emulated/0/DCIM/clip.mp4"),
        Some("Phone backups"),
    )
    .await;
    assert_eq!(status, 200, "the query still answers");
    assert_eq!(query["match"]["transfer_id"], changed["transfer_id"]);

    // A change of the source path.
    let (status, changed) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            123,
            1730000000000,
            Some("/storage/emulated/0/Movies/clip.mp4"),
            Some("Phone backups"),
        ),
    )
    .await;
    assert_eq!(status, 201, "a changed source_path is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);

    // Dropping the source_path the sidecar recorded is a change too.
    let (status, changed) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, Some("Phone backups")),
    )
    .await;
    assert_eq!(
        status, 201,
        "an absent source_path differs from a present one"
    );
    assert_ne!(changed["transfer_id"], first_id);

    // A change of the size.
    let (status, changed) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            124,
            1730000000000,
            Some("/storage/emulated/0/DCIM/clip.mp4"),
            Some("Phone backups"),
        ),
    )
    .await;
    assert_eq!(status, 201, "a changed size is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);

    // A change of the modified time.
    let (status, changed) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            123,
            1730000000001,
            Some("/storage/emulated/0/DCIM/clip.mp4"),
            Some("Phone backups"),
        ),
    )
    .await;
    assert_eq!(status, 201, "a changed modified time is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);

    // A change of the destination folder.
    let (status, changed) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            123,
            1730000000000,
            Some("/storage/emulated/0/DCIM/clip.mp4"),
            Some("Phone backups/2026"),
        ),
    )
    .await;
    assert_eq!(status, 201, "a changed folder is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);
    assert_eq!(
        changed["final_folder"], "Phone backups/2026",
        "the response echoes the normalized destination folder"
    );

    // A change of the Device: a second Companion App pairs with its own id.
    let (_second_id, _second_token) = pair_companion(&host, "Pixel 7").await;
    assert_ne!(_second_id, device_id, "a second Device has its own id");
    let (status, changed) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            123,
            1730000000000,
            Some("/storage/emulated/0/DCIM/clip.mp4"),
            Some("Phone backups"),
        ),
    )
    .await;
    assert_eq!(status, 201, "a changed Device is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);

    // The resume query under the new Session's Device matches the new Device's
    // own Partial — never the first Device's.
    let (status, query) = resume_query(
        &host,
        "clip.mp4",
        123,
        1730000000000,
        Some("/storage/emulated/0/DCIM/clip.mp4"),
        Some("Phone backups"),
    )
    .await;
    assert_eq!(status, 200);
    assert_ne!(
        query["match"]["transfer_id"], first_id,
        "the other Device's Partial never matches"
    );
    assert_eq!(
        query["match"]["transfer_id"], changed["transfer_id"],
        "the query finds the changed Device's own Partial"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_missing_destination_folder_is_created_on_post() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, body) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            123,
            1730000000000,
            None,
            Some("Phone backups/2026"),
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(body["final_folder"], "Phone backups/2026");
    let destination = host.receive_folder().join("Phone backups").join("2026");
    assert!(
        destination.is_dir(),
        "the missing destination folder was created"
    );

    // The resume query for the now-existing folder finds the Partial.
    let (status, query) = resume_query(
        &host,
        "clip.mp4",
        123,
        1730000000000,
        None,
        Some("Phone backups/2026"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"]["transfer_id"], body["transfer_id"],
        "the Partial in the created folder matches"
    );

    host.stop().await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_folder_that_escapes_the_receive_folder_is_refused() {
    use tempfile::TempDir;

    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // A junction inside the Receive Folder pointing outside it.
    let outside = TempDir::new().expect("the outside folder should exist");
    let escape = host.receive_folder().join("escape");
    std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(&escape)
        .arg(outside.path())
        .output()
        .expect("mklink /J should run");

    let (status, body) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, Some("escape")),
    )
    .await;
    assert_eq!(status, 403, "a junction out of the root is refused");
    assert_eq!(error_code(&body), "outside_root");

    let (status, body) =
        resume_query(&host, "clip.mp4", 123, 1730000000000, None, Some("escape")).await;
    assert_eq!(status, 403, "the resume query refuses the escape too");
    assert_eq!(error_code(&body), "outside_root");

    host.stop().await;
}

#[tokio::test]
async fn malformed_segments_and_names_are_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // A `..` folder segment (percent-encoded) is invalid_path on both routes.
    let (status, body) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, Some("../outside")),
    )
    .await;
    assert_eq!(status, 400, "a `..` folder segment is refused");
    assert_eq!(error_code(&body), "invalid_path");

    let (status, body) = resume_query(
        &host,
        "clip.mp4",
        123,
        1730000000000,
        None,
        Some("../outside"),
    )
    .await;
    assert_eq!(status, 400, "a `..` folder segment is refused on the query");
    assert_eq!(error_code(&body), "invalid_path");

    // A name carrying a separator never escapes the destination.
    for bad in ["nested/clip.mp4", "nested\\clip.mp4", "", ".", ".."] {
        let (status, body) =
            post_receive(&host, &receive_body(bad, 123, 1730000000000, None, None)).await;
        assert_eq!(
            status, 400,
            "the name {bad:?} is not a single plain file name"
        );
        assert_eq!(error_code(&body), "invalid_request");
    }

    // Nothing was written outside the destination, and no Transfer opened.
    assert!(
        host.transfers().is_empty(),
        "refused requests open no Transfer, got: {:?}",
        host.transfers()
    );

    host.stop().await;
}

#[tokio::test]
async fn a_malformed_body_is_invalid_request() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let response = host
        .client()
        .post(format!("{}/api/receive", host.url()))
        .header("content-type", "application/json")
        .body("{ not json")
        .send()
        .await
        .expect("the request reaches the Host");
    assert_eq!(response.status().as_u16(), 400);
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "invalid_request");

    // A missing required field is invalid_request too.
    let (status, body) = post_receive(&host, &serde_json::json!({ "name": "clip.mp4" })).await;
    assert_eq!(status, 400, "size and modified_ms are required");
    assert_eq!(error_code(&body), "invalid_request");

    host.stop().await;
}

#[tokio::test]
async fn an_existing_file_is_never_overwritten_and_a_resume_keeps_the_name() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    std::fs::write(host.receive_folder().join("holiday.jpg"), b"precious")
        .expect("the existing file should be written");

    let (status, fresh) = post_receive(
        &host,
        &receive_body("holiday.jpg", 456, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201, "the first open is fresh");
    let final_name = fresh["final_name"].as_str().expect("a final_name");
    assert_ne!(
        final_name, "holiday.jpg",
        "a collision is renamed, never overwritten"
    );

    assert_eq!(
        std::fs::read(host.receive_folder().join("holiday.jpg")).expect("the file survives"),
        b"precious",
        "the existing file is untouched"
    );

    // A resume keeps the sidecar's final name.
    let (status, resumed) = post_receive(
        &host,
        &receive_body("holiday.jpg", 456, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 200, "the same identity resumes");
    assert_eq!(
        resumed["final_name"], *final_name,
        "the resume keeps the assigned final name"
    );
    assert_eq!(resumed["transfer_id"], fresh["transfer_id"]);

    host.stop().await;
}

#[tokio::test]
async fn a_restart_over_the_same_app_data_resumes_the_partial() {
    let mut first = TestHost::new();
    let receive_folder = first.receive_folder().to_path_buf();
    first
        .set_receive_folder(Some(&receive_folder))
        .expect("setting the Receive Folder should persist");
    first.start().await;
    first.set_approval_required(false);
    let (device_id, device_token) = pair_companion(&first, "Pixel 6a").await;

    let (status, fresh) = post_receive(
        &first,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = fresh["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let final_name = fresh["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();

    first.stop().await;

    // A fresh Host over the same app-data, the same Receive Folder and the
    // same Companion Device identity re-sends with the same identity and the
    // Host answers with the bytes it holds (docs/host-api.md §6.1).
    let mut second = TestHost::over_app_data(first.app_data());
    second
        .set_receive_folder(Some(&receive_folder))
        .expect("reusing the same Receive Folder should persist");
    second.start().await;

    let response = second
        .client()
        .post(format!("{}/api/session", second.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_token": device_token,
        }))
        .send()
        .await
        .expect("POST /api/session reaches the Host");
    assert_eq!(response.status().as_u16(), 200, "the Device Token signs in");
    let session: Value = response.json().await.expect("the session body is JSON");
    assert_eq!(
        session["device"]["device_id"], device_id,
        "the Device Token restores the same Device identity"
    );

    let (status, query) = resume_query(&second, "clip.mp4", 123, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"]["transfer_id"], transfer_id,
        "the sidecar survived the restart"
    );
    assert_eq!(query["match"]["final_name"], final_name);
    assert_eq!(query["match"]["bytes"], 0);

    let (status, resumed) = post_receive(
        &second,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 200, "the Partial resumes after a restart");
    assert_eq!(resumed["transfer_id"], transfer_id);
    assert_eq!(resumed["final_name"], final_name);
    assert_eq!(resumed["bytes"], 0);

    let transfer = only_transfer(&second);
    assert_eq!(transfer.transfer_id, transfer_id);
    assert_eq!(transfer.direction, "device_to_host");
    assert_eq!(transfer.device_id, device_id);
    assert_eq!(transfer.state, "running");
    assert_eq!(transfer.bytes, 0);

    second.stop().await;
    drop(first);
}
