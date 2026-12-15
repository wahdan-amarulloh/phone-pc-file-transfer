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

/// Every regular file under `root`, recursively. Used to observe that the
/// Receive Folder holds no new Partial — a filesystem fact, not an internal
/// layout.
fn files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else if path.is_file() {
            found.push(path);
        }
    }
    found
}

/// The `root_id` of the only Shared Folder, read from `GET /api/roots`.
async fn shared_root_id(host: &TestHost) -> String {
    let body: Value = host
        .client()
        .get(format!("{}/api/roots", host.url()))
        .send()
        .await
        .expect("GET /api/roots reaches the Host")
        .json()
        .await
        .expect("the roots body is JSON");
    body["roots"][0]["root_id"]
        .as_str()
        .expect("the Shared Folder is listed with a root_id")
        .to_string()
}

/// The names of one level of `path`, as `GET /api/list` reports them.
async fn list_names(host: &TestHost, root_id: &str, path: &str) -> (u16, Vec<String>) {
    let response = host
        .client()
        .get(format!("{}/api/list/{root_id}", host.url()))
        .query(&[("path", path)])
        .send()
        .await
        .expect("GET /api/list reaches the Host");
    let status = response.status().as_u16();
    let body: Value = response.json().await.expect("the list body is JSON");
    let names = body["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| entry["name"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    (status, names)
}

/// `GET /api/files/{root_id}/{path}`, unread, so a test can assert its status.
async fn get_file(host: &TestHost, root_id: &str, path: &str) -> reqwest::Response {
    host.client()
        .get(format!("{}/api/files/{root_id}/{path}", host.url()))
        .send()
        .await
        .expect("GET /api/files reaches the Host")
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
    let before = files_under(host.receive_folder()).len();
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

    // No second Partial and no second Transfer row: the resume added no file to
    // the Receive Folder, and the query still names exactly the one Partial.
    assert_eq!(
        files_under(host.receive_folder()).len(),
        before,
        "a resume creates no second Partial"
    );
    assert_eq!(host.transfers().len(), 1, "no second Transfer row");
    let (status, query) = resume_query(&host, "clip.mp4", 123, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"]["transfer_id"], *transfer_id,
        "the one Partial still matches after the resume"
    );

    host.stop().await;
}

#[tokio::test]
async fn changing_any_identity_field_starts_a_fresh_transfer() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let base_name = "clip.mp4";
    let base_path = Some("/storage/emulated/0/DCIM/clip.mp4");
    let base_folder = Some("Phone backups");
    let (status, first) = post_receive(
        &host,
        &receive_body(base_name, 123, 1730000000000, base_path, base_folder),
    )
    .await;
    assert_eq!(status, 201, "the first open is fresh");
    let first_id = first["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // Each changed identity differs from the Partial on disk in exactly one of
    // the six fields, so it is a fresh Transfer (201, a new id) and the resume
    // query for the changed identity finds no match *before* the fresh open
    // creates its own Partial.
    let changed_identities = [
        // A change of the source name.
        (
            "other.mp4",
            123u64,
            1730000000000u64,
            base_path,
            base_folder,
        ),
        // A change of the source path.
        (
            base_name,
            123,
            1730000000000,
            Some("/storage/emulated/0/Movies/clip.mp4"),
            base_folder,
        ),
        // Dropping the recorded source_path is a change too.
        (base_name, 123, 1730000000000, None, base_folder),
        // A change of the size.
        (base_name, 124, 1730000000000, base_path, base_folder),
        // A change of the modified time.
        (base_name, 123, 1730000000001, base_path, base_folder),
        // A change of the destination folder.
        (
            base_name,
            123,
            1730000000000,
            base_path,
            Some("Phone backups/2026"),
        ),
    ];
    for (name, size, modified_ms, source_path, folder) in changed_identities {
        let (status, query) =
            resume_query(&host, name, size, modified_ms, source_path, folder).await;
        assert_eq!(
            status, 200,
            "the query for a changed identity still answers"
        );
        assert_eq!(
            query["match"],
            Value::Null,
            "the changed identity {name:?} in {folder:?} matches no Partial"
        );

        let (status, changed) = post_receive(
            &host,
            &receive_body(name, size, modified_ms, source_path, folder),
        )
        .await;
        assert_eq!(
            status, 201,
            "the changed identity {name:?} in {folder:?} is a fresh Transfer"
        );
        assert_ne!(
            changed["transfer_id"], first_id,
            "a changed identity mints a new transfer_id"
        );
        assert_eq!(
            changed["final_folder"],
            folder.unwrap_or(""),
            "the response echoes the normalized destination folder"
        );

        // Now the changed identity is its own Partial, and the query names only
        // that one.
        let (status, query) =
            resume_query(&host, name, size, modified_ms, source_path, folder).await;
        assert_eq!(status, 200, "the query still answers");
        assert_eq!(query["match"]["transfer_id"], changed["transfer_id"]);
    }

    // A change of the Device: a second Companion App pairs with its own id.
    let (second_id, _token) = pair_companion(&host, "Pixel 7").await;
    assert_ne!(second_id, device_id, "a second Device has its own id");

    // The other Device's Session sees no Partial for the same identity.
    let (status, query) =
        resume_query(&host, base_name, 123, 1730000000000, base_path, base_folder).await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"],
        Value::Null,
        "the first Device's Partial never matches the second Device"
    );

    let (status, changed) = post_receive(
        &host,
        &receive_body(base_name, 123, 1730000000000, base_path, base_folder),
    )
    .await;
    assert_eq!(status, 201, "a changed Device is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);

    // The resume query under the new Session's Device matches the new Device's
    // own Partial — never the first Device's.
    let (status, query) =
        resume_query(&host, base_name, 123, 1730000000000, base_path, base_folder).await;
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

#[tokio::test]
async fn a_folder_that_escapes_the_receive_folder_is_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // A link inside the Receive Folder pointing outside it (a junction on
    // Windows, a symlink on Unix).
    let outside = tempfile::TempDir::new().expect("the outside folder should exist");
    harness::create_dir_link(&host.receive_folder().join("escape"), outside.path());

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

    // A name carrying a separator, no name at all, or a Windows drive/root
    // prefix never escapes the destination: it is not a single plain file name.
    for bad in [
        "nested/clip.mp4",
        "nested\\clip.mp4",
        "",
        ".",
        "..",
        "C:evil.txt",
        "C:..\\evil.txt",
    ] {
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
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "a refused name writes nothing, got: {:?}",
        files_under(host.receive_folder())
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
async fn a_corrupt_partial_record_is_ignored_and_the_host_keeps_serving() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, first) = post_receive(&host, &receive_body("first.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "the first open is fresh");
    let first_id = first["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // Deliberate internals fixture (issue #113 review): unlike the rest of
    // this suite, this test mutates and asserts on the internal `.json`
    // sidecar layout — the files under the Receive Folder carrying the
    // sidecars — to simulate a crash mid-write. The behavior asserted (a
    // corrupt record is a non-match, the Host keeps serving) is external; the
    // mutation itself is not.

    // Overwrite every document the Host stored for its Partials with a
    // truncated, unreadable one — what a crash mid-write or a stray hand could
    // leave behind.
    let records: Vec<std::path::PathBuf> = files_under(host.receive_folder())
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    assert!(
        !records.is_empty(),
        "the fresh Partial left a Host document behind"
    );
    for record in &records {
        std::fs::write(record, "{ truncated").expect("the record should be overwritten");
    }

    // The corrupt Partial is no longer a match, and the Host answers instead of
    // crashing.
    let (status, body) = resume_query(&host, "first.mp4", 10, 5, None, None).await;
    assert_eq!(status, 200, "a corrupt Partial never fails the query");
    assert_eq!(
        body["match"],
        Value::Null,
        "a corrupt Partial is ignored as a non-match"
    );

    // A re-send with that identity starts over as a fresh Transfer.
    let (status, restarted) =
        post_receive(&host, &receive_body("first.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "a corrupt Partial is not resumed");
    assert_ne!(restarted["transfer_id"], first_id);

    // A second, healthy Partial alongside still matches after the corruption.
    let (status, second) =
        post_receive(&host, &receive_body("second.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "the Host keeps serving after a corrupt record");
    let (status, body) = resume_query(&host, "second.mp4", 10, 5, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["match"]["transfer_id"], second["transfer_id"],
        "the healthy Partial still matches"
    );

    host.stop().await;
}

#[tokio::test]
async fn the_partials_store_is_not_client_reachable() {
    let mut host = TestHost::new();
    let shared = host.shared_folder().join("Shared");
    std::fs::create_dir_all(&shared).expect("the Shared Folder should exist");
    host.add_shared_folder(&shared)
        .expect("adding the Shared Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    pair_companion(&host, "Pixel 6a").await;
    let root_id = shared_root_id(&host).await;

    // The default Receive Folder is <first Shared Folder>/Received, so the
    // Host's own Partial store sits under a folder a Device can list.
    let (status, _fresh) = post_receive(&host, &receive_body("clip.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201);
    let receive = host
        .configured_receive_folder()
        .expect("the Host has a Receive Folder");

    // The one entry the fresh Partial created beside the files is the Host's
    // store; discover its name rather than assuming it.
    let entries: Vec<String> = std::fs::read_dir(&receive)
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "the fresh Partial created one Host-owned folder: {entries:?}"
    );
    let store = entries[0].clone();

    // A user's own file next to it is unaffected.
    std::fs::write(receive.join("note.txt"), "hi").expect("the file should be written");

    // The store never appears in a listing.
    let (status, names) = list_names(&host, &root_id, "Received").await;
    assert_eq!(status, 200);
    assert_eq!(
        names,
        vec!["note.txt".to_string()],
        "the Partial store is not listed"
    );
    assert!(
        !names.contains(&store),
        "the Host's Partial store is never listed"
    );

    // Its contents cannot be downloaded even when a file is really there.
    let probe = receive.join(&store).join("probe.txt");
    std::fs::write(&probe, "secret").expect("the probe file should be written");
    assert!(probe.is_file(), "the probe file exists on disk");
    let response = get_file(&host, &root_id, &format!("Received/{store}/probe.txt")).await;
    assert_eq!(
        response.status().as_u16(),
        404,
        "a path inside the Partial store is not served"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    // The store's folder itself is not listable either.
    let (status, _names) = list_names(&host, &root_id, &format!("Received/{store}")).await;
    assert_eq!(status, 404, "the Partial store is not a listable folder");

    // A normal file in the same folder downloads.
    let response = get_file(&host, &root_id, "Received/note.txt").await;
    assert_eq!(
        response.status().as_u16(),
        200,
        "other files are unaffected"
    );
    assert_eq!(response.text().await.expect("the body reads"), "hi");

    host.stop().await;
}

#[tokio::test]
async fn an_alias_to_the_partials_store_is_hidden_and_refused() {
    let mut host = TestHost::new();
    let shared = host.shared_folder().join("Shared");
    std::fs::create_dir_all(&shared).expect("the Shared Folder should exist");
    host.add_shared_folder(&shared)
        .expect("adding the Shared Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    pair_companion(&host, "Pixel 6a").await;
    let root_id = shared_root_id(&host).await;

    // A fresh Partial creates the Host's own store under the Receive Folder.
    let (status, _fresh) = post_receive(&host, &receive_body("clip.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201);
    let receive = host
        .configured_receive_folder()
        .expect("the Host has a Receive Folder");
    let store = std::fs::read_dir(&receive)
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .next()
        .expect("the fresh Partial created the Host's store folder");
    let probe = receive.join(&store).join("probe.txt");
    std::fs::write(&probe, "secret").expect("the probe file should be written");

    // A Device-created link whose own name is not the reserved one, but which
    // resolves into the store. A canonical-path check must catch it; the name
    // alone does not (issue #113).
    harness::create_dir_link(&receive.join("photos"), &receive.join(&store));
    std::fs::write(receive.join("note.txt"), "hi").expect("the file should be written");

    // The store is hidden and so is the alias, while normal entries list.
    let (status, names) = list_names(&host, &root_id, "Received").await;
    assert_eq!(status, 200);
    assert_eq!(
        names,
        vec!["note.txt".to_string()],
        "the alias into the Partial store is not listed"
    );

    // The alias is not a listable folder either.
    let (status, names) = list_names(&host, &root_id, "Received/photos").await;
    assert_eq!(
        status, 404,
        "a folder that resolves into the Partial store is not listable: {names:?}"
    );

    // Nor does the alias serve a file that really is in the store.
    let response = get_file(&host, &root_id, "Received/photos/probe.txt").await;
    assert_eq!(
        response.status().as_u16(),
        404,
        "a path through an alias into the Partial store is not served"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    // A sibling normal file is unaffected.
    let response = get_file(&host, &root_id, "Received/note.txt").await;
    assert_eq!(
        response.status().as_u16(),
        200,
        "other files are unaffected"
    );
    assert_eq!(response.text().await.expect("the body reads"), "hi");

    host.stop().await;
}

#[tokio::test]
async fn the_partials_store_name_is_not_a_file_name() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // The store's name is Host-internal; accepting it as a final name would
    // collide with the store folder at finalize (issue #113). Windows folds
    // file names case-insensitively and strips trailing dots and spaces, so
    // every spelling that names the same folder — `.HOST-PARTIALS`,
    // `.host-partials.`, `.host-partials ` — is refused, compared the same way
    // the final-name assignment folds.
    for name in [
        ".host-partials",
        ".HOST-PARTIALS",
        ".host-partials.",
        ".host-partials ",
    ] {
        let (status, body) = post_receive(&host, &receive_body(name, 10, 5, None, None)).await;
        assert_eq!(
            status, 400,
            "the reserved store name {name:?} is not a file name"
        );
        assert_eq!(error_code(&body), "invalid_request");

        let (status, body) = resume_query(&host, name, 10, 5, None, None).await;
        assert_eq!(
            status, 400,
            "the resume query refuses the reserved name {name:?}"
        );
        assert_eq!(error_code(&body), "invalid_request");
    }

    // Nothing was created or half-created: a normal name still opens fresh.
    let (status, _fresh) = post_receive(&host, &receive_body("clip.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "an ordinary name is still accepted");

    host.stop().await;
}

#[tokio::test]
async fn the_partials_store_is_not_a_destination_folder() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // The Host's own Partial store is never a destination, on either route and
    // under any casing, at any depth (issue #113). Windows strips a component's
    // trailing dots and spaces when it names the folder, so `.host-partials.`
    // and `.host-partials ` name the store too — and the store does not exist
    // yet here, so a `create` would be the request that makes it.
    for folder in [
        ".host-partials",
        ".HOST-PARTIALS",
        "nested/.host-partials",
        ".host-partials.",
        ".host-partials ",
        "new/.host-partials.",
    ] {
        let (status, body) =
            post_receive(&host, &receive_body("clip.mp4", 10, 5, None, Some(folder))).await;
        assert_eq!(
            status, 400,
            "the Partial store {folder:?} is not a destination folder"
        );
        assert_eq!(error_code(&body), "invalid_path");

        let (status, body) = resume_query(&host, "clip.mp4", 10, 5, None, Some(folder)).await;
        assert_eq!(
            status, 400,
            "the resume query refuses the Partial store {folder:?}"
        );
        assert_eq!(error_code(&body), "invalid_path");
    }

    // Nothing was created or half-created by the refused requests — and in
    // particular the create path never made the store itself: the Receive
    // Folder holds no entry at all.
    assert!(
        host.transfers().is_empty(),
        "refused destinations open no Transfer, got: {:?}",
        host.transfers()
    );
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "a refused destination writes nothing, got: {:?}",
        files_under(host.receive_folder())
    );
    let entries: Vec<String> = std::fs::read_dir(host.receive_folder())
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "a refused destination creates no folder, not even the store: {entries:?}"
    );

    // A destination that resolves into the store through a Device-created link
    // is refused on its canonical path, not on its own name (issue #113).
    let (status, _fresh) = post_receive(&host, &receive_body("first.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "the store itself is created by a normal open");
    let store = std::fs::read_dir(host.receive_folder())
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(".host-partials")
        })
        .expect("a normal open created the Partial store")
        .path();
    harness::create_dir_link(&host.receive_folder().join("photos"), &store);

    for folder in ["photos", "photos/deeper"] {
        let (status, body) =
            post_receive(&host, &receive_body("clip.mp4", 10, 5, None, Some(folder))).await;
        assert_eq!(
            status, 400,
            "the alias {folder:?} into the store is refused"
        );
        assert_eq!(error_code(&body), "invalid_path");

        let (status, body) = resume_query(&host, "clip.mp4", 10, 5, None, Some(folder)).await;
        assert_eq!(status, 400, "the resume query refuses the alias {folder:?}");
        assert_eq!(error_code(&body), "invalid_path");
    }

    host.stop().await;
}

#[tokio::test]
async fn a_folder_that_is_an_existing_file_is_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    std::fs::write(host.receive_folder().join("note.txt"), b"hi")
        .expect("the existing file should be written");

    // A destination whose existing component is a file, not a folder, is not a
    // folder the Host can create into (issue #113).
    for folder in ["note.txt", "note.txt/sub"] {
        let (status, body) =
            post_receive(&host, &receive_body("clip.mp4", 10, 5, None, Some(folder))).await;
        assert_eq!(status, 400, "the file component {folder:?} is refused");
        assert_eq!(error_code(&body), "invalid_path");

        let (status, body) = resume_query(&host, "clip.mp4", 10, 5, None, Some(folder)).await;
        assert_eq!(status, 400, "the resume query refuses the file {folder:?}");
        assert_eq!(error_code(&body), "invalid_path");
    }

    // The existing file is untouched and nothing was opened or created.
    assert_eq!(
        std::fs::read(host.receive_folder().join("note.txt")).expect("the file survives"),
        b"hi",
        "the existing file is untouched"
    );
    assert!(
        host.transfers().is_empty(),
        "refused destinations open no Transfer, got: {:?}",
        host.transfers()
    );
    assert_eq!(
        files_under(host.receive_folder()).len(),
        1,
        "only the pre-existing file is there, got: {:?}",
        files_under(host.receive_folder())
    );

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
