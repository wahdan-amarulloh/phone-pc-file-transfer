//! Seam 1: path safety and `GET /api/list/{root_id}` (issue #90), driven
//! in-process through a cookie-jar HTTP client and the control face.
//! Assertions are on status codes, headers and JSON bodies, never on the Host's
//! internals.

mod harness;

use std::path::{Path, PathBuf};

use harness::TestHost;
use reqwest::header::CACHE_CONTROL;
use reqwest::StatusCode;
use serde_json::Value;
use tempfile::TempDir;

/// Reads the JSON body of a response, failing with the text on a bad payload.
async fn body_json(response: reqwest::Response) -> Value {
    response
        .json()
        .await
        .expect("the response body is JSON (docs/host-api.md)")
}

/// Pairs a Web Client and returns the response.
async fn pair(host: &TestHost, client: &reqwest::Client) -> reqwest::Response {
    client
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host")
}

/// The `root_id` of the Shared Folder named `name`, read from `GET /api/roots`
/// the way a client would.
async fn root_id_for(host: &TestHost, client: &reqwest::Client, name: &str) -> String {
    let response = client
        .get(format!("{}/api/roots", host.url()))
        .send()
        .await
        .expect("GET /api/roots reaches the Host");
    let body = body_json(response).await;
    body["roots"]
        .as_array()
        .expect("the roots response carries an array")
        .iter()
        .find(|root| root["name"] == name)
        .unwrap_or_else(|| panic!("the Shared Folder {name:?} is listed"))["root_id"]
        .as_str()
        .expect("each root carries a root_id")
        .to_string()
}

/// Fetches `GET /api/list/{root_id}` with an optional raw (already
/// percent-encoded) `path` query value.
async fn get_list(
    host: &TestHost,
    client: &reqwest::Client,
    root_id: &str,
    path: Option<&str>,
) -> reqwest::Response {
    let mut url = format!("{}/api/list/{root_id}", host.url());
    if let Some(path) = path {
        url.push_str("?path=");
        url.push_str(path);
    }
    client
        .get(url)
        .send()
        .await
        .expect("GET /api/list reaches the Host")
}

/// A started Host with a named Shared Folder `Shared`, paired and with Approval
/// off, plus the folder's path and `root_id`.
struct Fixture {
    host: TestHost,
    root: PathBuf,
    root_id: String,
}

impl Fixture {
    async fn start() -> Self {
        let mut host = TestHost::new();
        let root = host.shared_folder().join("Shared");
        std::fs::create_dir_all(&root).expect("the Shared Folder should be created");
        host.add_shared_folder(&root)
            .expect("adding the Shared Folder should persist");
        host.start().await;
        host.set_approval_required(false);
        pair(&host, host.client()).await;
        let root_id = root_id_for(&host, host.client(), "Shared").await;
        Self {
            host,
            root,
            root_id,
        }
    }

    async fn list(&self, path: Option<&str>) -> reqwest::Response {
        get_list(&self.host, self.host.client(), &self.root_id, path).await
    }
}

/// Writes `contents` to `path`, creating parent folders.
fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the file's parent folder should exist");
    }
    std::fs::write(path, contents).expect("the file should be written");
}

/// Creates a directory link at `link` pointing at `target`: a symlink on Unix,
/// a junction on Windows (the platform's real link fixture).
fn create_dir_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("the symlink should be created");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .status()
            .expect("mklink /J should run");
        assert!(status.success(), "mklink /J should create the junction");
    }
}

/// The `name` of every entry, in the order the response lists them.
fn entry_names(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .expect("the listing carries an entries array")
        .iter()
        .map(|entry| {
            entry["name"]
                .as_str()
                .expect("each entry carries a name")
                .to_string()
        })
        .collect()
}

/// The entry named `name` in a listing body.
fn entry<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["entries"]
        .as_array()
        .expect("the listing carries an entries array")
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("the listing carries the entry {name:?}: {body}"))
}

fn cache_control(response: &reqwest::Response) -> Option<&str> {
    response
        .headers()
        .get(CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn list_without_a_session_is_401_session_required() {
    let mut host = TestHost::new();
    let root = host.shared_folder().join("Shared");
    std::fs::create_dir_all(&root).expect("the Shared Folder should be created");
    host.add_shared_folder(&root)
        .expect("adding the Shared Folder should persist");
    host.start().await;

    // The Session check comes before any root lookup, so even an unknown id is
    // 401 while no cookie is held.
    let response = get_list(&host, host.client(), "root_unknown", Some("Photos")).await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "GET /api/list needs a live Session"
    );
    assert_eq!(
        cache_control(&response),
        Some("no-store"),
        "the 401 carries Cache-Control: no-store like the other JSON routes"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "a missing Session cookie is 401 session_required, got: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn list_an_unknown_root_is_404_not_found() {
    let mut fixture = Fixture::start().await;

    let response = get_list(
        &fixture.host,
        fixture.host.client(),
        "root_00000000000000000000000000000000",
        Some("Photos"),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "an unknown root_id is 404 not_found"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "not_found",
        "an unknown root_id is 404 not_found, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_the_root_top_level_folders_first_then_case_insensitive_name() {
    let mut fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.root.join("beta")).expect("the folder should be created");
    std::fs::create_dir_all(fixture.root.join("Alpha")).expect("the folder should be created");
    write_file(&fixture.root.join("zebra.txt"), "zzz");
    write_file(&fixture.root.join("apple.txt"), "hello");
    write_file(&fixture.root.join("Mango.txt"), "mango!");

    let response = fixture.list(None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        cache_control(&response),
        Some("no-store"),
        "GET /api/list carries Cache-Control: no-store"
    );
    let body = body_json(response).await;

    assert_eq!(
        body["path"], "",
        "the root listing echoes the empty path, got: {body}"
    );
    assert_eq!(
        entry_names(&body),
        vec![
            "Alpha".to_string(),
            "beta".to_string(),
            "apple.txt".to_string(),
            "Mango.txt".to_string(),
            "zebra.txt".to_string(),
        ],
        "folders come first, then case-insensitive name order, got: {body}"
    );

    for folder in ["Alpha", "beta"] {
        let entry = entry(&body, folder);
        assert_eq!(entry["kind"], "folder", "{folder} is a folder");
        assert!(entry["size"].is_null(), "a folder reports size null");
        assert!(
            entry["modified_ms"].is_u64(),
            "a folder reports modified_ms, got: {entry}"
        );
    }

    let apple = entry(&body, "apple.txt");
    assert_eq!(apple["kind"], "file", "apple.txt is a file");
    assert_eq!(apple["size"], 5, "a file reports its byte size");
    assert!(
        apple["modified_ms"].is_u64(),
        "a file reports modified_ms, got: {apple}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_a_subfolder_echoes_the_path_and_lists_one_level() {
    let mut fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.root.join("Photos/2026/Camera"))
        .expect("the nested folder should be created");
    std::fs::create_dir_all(fixture.root.join("Photos/Other"))
        .expect("the sibling folder should be created");
    write_file(&fixture.root.join("Photos/2026/IMG_0001.jpg"), "jpeg");
    write_file(
        &fixture.root.join("Photos/2026/Camera/inside.jpg"),
        "nested",
    );

    let response = fixture.list(Some("Photos/2026")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;

    assert_eq!(
        body["path"], "Photos/2026",
        "the listing echoes the requested path, got: {body}"
    );
    assert_eq!(
        entry_names(&body),
        vec!["Camera".to_string(), "IMG_0001.jpg".to_string()],
        "the listing is one level of the requested folder, got: {body}"
    );
    assert_eq!(entry(&body, "Camera")["kind"], "folder");
    assert_eq!(entry(&body, "IMG_0001.jpg")["kind"], "file");
    assert_eq!(entry(&body, "IMG_0001.jpg")["size"], 4);

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_an_empty_path_is_the_root() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("note.txt"), "hi");

    let with_param = body_json(fixture.list(Some("")).await).await;
    let without_param = body_json(fixture.list(None).await).await;

    assert_eq!(with_param["path"], "", "an empty path is the root");
    assert_eq!(
        entry_names(&with_param),
        entry_names(&without_param),
        "an empty path and no path list the same top level"
    );
    assert_eq!(entry_names(&with_param), vec!["note.txt".to_string()]);

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_percent_decodes_the_path() {
    let mut fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.root.join("My Photos/Summer 2026"))
        .expect("the folder should be created");
    write_file(
        &fixture.root.join("My Photos/Summer 2026/beach.jpg"),
        "sand",
    );

    // `%2F` is an encoded separator; `%20` is an encoded space.
    let response = fixture.list(Some("My%20Photos%2FSummer%202026")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;

    assert_eq!(
        body["path"], "My Photos/Summer 2026",
        "the listing echoes the decoded path, got: {body}"
    );
    assert_eq!(entry_names(&body), vec!["beach.jpg".to_string()]);

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_refuses_invalid_paths_with_400_invalid_path() {
    let mut fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.root.join("a/b")).expect("the folder should be created");

    // Every one of these is refused before any filesystem lookup: an empty
    // segment, a `.` or `..` segment, a backslash, a control character, bad
    // percent-encoding, and bytes that are not UTF-8 after decoding.
    for raw in [
        "a//b", "a/", "/a", ".", "..", "a/../b", "a/./b", "a%5Cb", "a%00b", "%ZZ", "%2", "%FF",
        "%2F", // a leading encoded separator yields an empty first segment
    ] {
        let response = fixture.list(Some(raw)).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "path {raw:?} is 400 invalid_path"
        );
        assert_eq!(
            cache_control(&response),
            Some("no-store"),
            "the 400 for {raw:?} carries Cache-Control: no-store"
        );
        let body = body_json(response).await;
        assert_eq!(
            body["error"]["code"], "invalid_path",
            "path {raw:?} is 400 invalid_path, got: {body}"
        );
    }

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_a_missing_folder_is_404_not_found() {
    let mut fixture = Fixture::start().await;

    let response = fixture.list(Some("DoesNotExist")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "not_found",
        "a missing folder is 404 not_found, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn list_an_escaping_link_is_403_outside_root() {
    let mut fixture = Fixture::start().await;
    let outside = TempDir::new().expect("the outside folder should exist");
    write_file(&outside.path().join("secret.txt"), "secret");
    create_dir_link(&fixture.root.join("escape"), outside.path());

    let response = fixture.list(Some("escape")).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a link that resolves outside the Shared Folder is 403 outside_root"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "outside_root",
        "a link escape is 403 outside_root, got: {body}"
    );

    // A path through the link escapes too.
    let through = fixture.list(Some("escape/secret.txt")).await;
    assert_eq!(
        through.status(),
        StatusCode::FORBIDDEN,
        "a path through an escaping link is 403 outside_root"
    );

    fixture.host.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn list_an_unreadable_folder_is_403_outside_root() {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = Fixture::start().await;
    let locked = fixture.root.join("locked");
    std::fs::create_dir_all(&locked).expect("the folder should be created");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
        .expect("the folder should be made unreadable");

    let response = fixture.list(Some("locked")).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "an unreadable folder is 403 outside_root"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "outside_root",
        "an unreadable folder is 403 outside_root, got: {body}"
    );

    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
        .expect("the folder should be readable again for cleanup");
    fixture.host.stop().await;
}

#[cfg(windows)]
#[tokio::test]
async fn list_an_unreadable_folder_is_403_outside_root() {
    use std::os::windows::fs::OpenOptionsExt;

    let mut fixture = Fixture::start().await;
    let locked = fixture.root.join("locked");
    std::fs::create_dir_all(&locked).expect("the folder should be created");

    // Hold the folder open with no sharing, so the Host cannot open it to
    // resolve or list it: an unreadable folder. `FILE_FLAG_BACKUP_SEMANTICS`
    // lets `OpenOptions` open a directory handle at all.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let exclusive = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(0)
        .open(&locked)
        .expect("the folder should open with no sharing");

    let response = fixture.list(Some("locked")).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "an unreadable folder is 403 outside_root"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "outside_root",
        "an unreadable folder is 403 outside_root, got: {body}"
    );

    drop(exclusive);
    fixture.host.stop().await;
}
