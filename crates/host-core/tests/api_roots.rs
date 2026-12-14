//! Seam 1: the live Shared Folder list on the network face and `GET /api/roots`
//! (issue #89), driven in-process through cookie-jar HTTP clients and the
//! control face. Assertions are on status codes, headers and JSON bodies, never
//! on the Host's internals.

mod harness;

use std::collections::BTreeMap;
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

/// Fetches `GET /api/roots` with the given client.
async fn get_roots(host: &TestHost, client: &reqwest::Client) -> reqwest::Response {
    client
        .get(format!("{}/api/roots", host.url()))
        .send()
        .await
        .expect("GET /api/roots reaches the Host")
}

/// Creates a named folder under `base` and returns its path.
fn named_folder(base: &Path, name: &str) -> PathBuf {
    let folder = base.join(name);
    std::fs::create_dir_all(&folder).expect("the Shared Folder should be created");
    folder
}

/// The `name` of every root, in the order the response lists them.
fn root_names(body: &Value) -> Vec<String> {
    body["roots"]
        .as_array()
        .expect("the roots response carries an array")
        .iter()
        .map(|root| {
            root["name"]
                .as_str()
                .expect("each root carries a name")
                .to_string()
        })
        .collect()
}

/// Maps each root's `name` to its `root_id`.
fn root_ids(body: &Value) -> BTreeMap<String, String> {
    body["roots"]
        .as_array()
        .expect("the roots response carries an array")
        .iter()
        .map(|root| {
            (
                root["name"]
                    .as_str()
                    .expect("each root carries a name")
                    .to_string(),
                root["root_id"]
                    .as_str()
                    .expect("each root carries a root_id")
                    .to_string(),
            )
        })
        .collect()
}

/// Whether `id` is a URL-safe opaque token: non-empty and only the unreserved
/// characters (letters, digits, `-`, `_`).
fn is_url_safe(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[tokio::test]
async fn roots_without_a_session_are_401_session_required() {
    let mut host = TestHost::new();
    host.start().await;

    let response = get_roots(&host, host.client()).await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "GET /api/roots needs a live Session"
    );
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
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
async fn roots_lists_shared_folders_with_stable_ids_and_names_in_add_order() {
    let mut host = TestHost::new();
    let photos = named_folder(host.shared_folder(), "Photos");
    let shared = named_folder(host.shared_folder(), "Shared");
    host.add_shared_folder(&photos)
        .expect("adding the first Shared Folder should persist");
    host.add_shared_folder(&shared)
        .expect("adding the second Shared Folder should persist");

    host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;

    let response = get_roots(&host, host.client()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "GET /api/roots carries Cache-Control: no-store"
    );

    let body = body_json(response).await;
    assert_eq!(
        root_names(&body),
        vec!["Photos".to_string(), "Shared".to_string()],
        "the roots are the Shared Folders in the order they were added"
    );

    let ids = root_ids(&body);
    let photos_id = &ids["Photos"];
    let shared_id = &ids["Shared"];
    assert!(
        is_url_safe(photos_id) && is_url_safe(shared_id),
        "root ids are URL-safe, got: {ids:?}"
    );
    assert_ne!(
        photos_id, shared_id,
        "two different folders get different root ids"
    );
    for id in [photos_id, shared_id] {
        assert!(
            !id.contains(&photos.display().to_string())
                && !id.contains(&shared.display().to_string()),
            "a root id must not leak the folder's path, got: {id}"
        );
        assert!(
            !id.to_lowercase().contains("photos") && !id.to_lowercase().contains("shared"),
            "a root id must not leak the folder's name, got: {id}"
        );
    }

    host.stop().await;
}

#[tokio::test]
async fn a_folder_keeps_its_root_id_across_a_restart_and_a_fresh_host() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let base = TempDir::new().expect("the Shared Folders' parent should exist");
    let first = named_folder(base.path(), "First");
    let second = named_folder(base.path(), "Second");

    let mut host = TestHost::over_app_data(app_data.path());
    host.add_shared_folder(&first)
        .expect("adding the first Shared Folder should persist");
    host.add_shared_folder(&second)
        .expect("adding the second Shared Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;
    let before = root_ids(&body_json(get_roots(&host, host.client()).await).await);

    // A Stop → Start cycle over the same Host keeps the ids.
    host.stop().await;
    host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;
    let after_cycle = root_ids(&body_json(get_roots(&host, host.client()).await).await);
    assert_eq!(
        before, after_cycle,
        "a Stop → Start cycle hands back the same root ids"
    );

    // A fresh Host over the same app-data folder keeps them too.
    host.stop().await;
    drop(host);
    let mut fresh = TestHost::over_app_data(app_data.path());
    fresh.start().await;
    fresh.set_approval_required(false);
    pair(&fresh, fresh.client()).await;
    let after_relaunch = root_ids(&body_json(get_roots(&fresh, fresh.client()).await).await);
    assert_eq!(
        before, after_relaunch,
        "a fresh Host over the same app-data hands back the same root ids"
    );
    assert_ne!(
        before["First"], before["Second"],
        "two different folders get different root ids"
    );

    fresh.stop().await;
}

#[tokio::test]
async fn adding_and_removing_shared_folders_while_running_is_reflected_at_once() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;

    let empty = body_json(get_roots(&host, host.client()).await).await;
    assert!(
        root_names(&empty).is_empty(),
        "a fresh Host lists no Shared Folders"
    );

    let added = named_folder(host.shared_folder(), "Added");
    host.add_shared_folder(&added)
        .expect("adding a Shared Folder while running should persist");
    let one = body_json(get_roots(&host, host.client()).await).await;
    assert_eq!(
        root_names(&one),
        vec!["Added".to_string()],
        "the network face reads the live list, not a copy taken at Start"
    );

    let later = named_folder(host.shared_folder(), "Later");
    host.add_shared_folder(&later)
        .expect("adding a second Shared Folder while running should persist");
    let two = body_json(get_roots(&host, host.client()).await).await;
    assert_eq!(
        root_names(&two),
        vec!["Added".to_string(), "Later".to_string()],
        "a second add appends to the live list in order"
    );

    host.remove_shared_folder(&added)
        .expect("removing a Shared Folder while running should persist");
    let after_remove = body_json(get_roots(&host, host.client()).await).await;
    assert_eq!(
        root_names(&after_remove),
        vec!["Later".to_string()],
        "a removal while running drops the folder from the next response"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_failed_save_leaves_the_served_roots_unchanged() {
    let mut host = TestHost::new();
    host.start().await;
    host.set_approval_required(false);
    pair(&host, host.client()).await;

    let before = body_json(get_roots(&host, host.client()).await).await;
    assert!(
        root_names(&before).is_empty(),
        "a fresh Host lists no Shared Folders"
    );

    // Make the next save fail: the settings path is now a directory, so the
    // atomic rename over it fails (the same way tests/settings.rs provokes it).
    let file = host.app_data().join("settings.json");
    if file.exists() {
        std::fs::remove_file(&file).expect("remove the settings file");
    }
    std::fs::create_dir(&file).expect("replace it with a directory");

    let added = named_folder(host.shared_folder(), "Added");
    assert!(
        host.add_shared_folder(&added).is_err(),
        "saving onto a directory fails"
    );

    assert!(
        host.shared_folders().is_empty(),
        "the failed save leaves the setting unchanged too"
    );
    let after = body_json(get_roots(&host, host.client()).await).await;
    assert_eq!(
        root_names(&after),
        root_names(&before),
        "the failed save leaves the served list as it was"
    );

    host.stop().await;
}
