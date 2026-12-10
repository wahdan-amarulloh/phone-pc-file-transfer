//! Settings on the Host's control face (issue #50): the persisted settings
//! store and its Rust interface, exercised in-process (seam 1) over temporary
//! app-data directories so a test never touches the real user profile.
//!
//! Assertions here are on the control face (what `Host` reports) and on the
//! observable disk state (one valid settings file, no stray temp files) —
//! never on the Host's internals or the file's exact JSON shape.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use host_core::{Host, SystemAdapters};
use tempfile::TempDir;

/// The default concurrency limit: up to 3 Transfers at once (docs/spec.md).
const DEFAULT_CONCURRENCY: u32 = 3;

/// A current-thread runtime. The settings methods on the control face are
/// synchronous, so the runtime is only the constructor's fuel and never runs a
/// task in these tests.
fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the settings test runtime should start")
}

/// Builds a stopped Host whose settings live in `app_data`.
fn host_over(handle: &tokio::runtime::Handle, app_data: &Path) -> Host {
    Host::with_app_data(handle.clone(), app_data, SystemAdapters::new())
}

/// The canonical spelling of `path`, the way the Host stores Shared Folders and
/// the Receive Folder (docs/spec.md: "Every path is canonicalized").
fn canonical(path: &Path) -> PathBuf {
    dunce::canonicalize(path).expect("the test folder exists")
}

/// A folder to share: a fresh temporary directory with a named subfolder.
fn shared_subfolder(name: &str) -> (TempDir, PathBuf) {
    let base = TempDir::new().expect("the temporary Shared Folder root should exist");
    let folder = base.path().join(name);
    std::fs::create_dir(&folder).expect("the Shared Folder should be created");
    (base, folder)
}

#[test]
fn a_host_over_a_fresh_app_data_reports_the_defaults() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let host = host_over(runtime.handle(), app_data.path());

    assert!(
        host.shared_folders().is_empty(),
        "a fresh store has no Shared Folders"
    );
    assert_eq!(
        host.concurrency(),
        DEFAULT_CONCURRENCY,
        "the concurrency limit defaults to 3"
    );
    assert!(!host.start_on_launch(), "start-on-launch defaults to off");
    assert!(
        !host.firewall_explanation_seen(),
        "the firewall explanation is unseen on a fresh store"
    );
    assert_eq!(
        host.receive_folder(),
        None,
        "no explicit Receive Folder and no Shared Folder to default from"
    );
    assert_eq!(
        host.preferred_port(),
        None,
        "no preferred port is stored, so the default port applies"
    );
    assert_eq!(
        host.selected_adapter(),
        None,
        "no selected adapter is stored, so the private-LAN default applies"
    );
}

#[test]
fn add_shared_folder_stores_its_canonical_absolute_path() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (base, folder) = shared_subfolder("photos");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    // A non-canonical spelling of the same folder: a redundant `.` component.
    let spelled = base.path().join(".").join("photos");
    host.add_shared_folder(&spelled)
        .expect("adding the Shared Folder should persist");

    assert_eq!(
        host.shared_folders(),
        vec![canonical(&folder)],
        "the stored path is the canonical absolute path"
    );
}

#[cfg(windows)]
#[test]
fn add_shared_folder_through_a_junction_stores_the_resolved_target() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (base, folder) = shared_subfolder("music");
    let junction = base.path().join("link-to-music");
    std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(&junction)
        .arg(&folder)
        .output()
        .expect("mklink /J should run");

    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());
    host.add_shared_folder(&junction)
        .expect("adding through the junction should persist");

    assert_eq!(
        host.shared_folders(),
        vec![canonical(&folder)],
        "a junctioned input stores the resolved target, not the junction"
    );
}

#[test]
fn adding_the_same_shared_folder_twice_keeps_one_entry() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (base, folder) = shared_subfolder("docs");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.add_shared_folder(&folder)
        .expect("the first add should persist");
    host.add_shared_folder(&base.path().join(".").join("docs"))
        .expect("re-adding the same folder under another spelling is a no-op");

    assert_eq!(
        host.shared_folders(),
        vec![canonical(&folder)],
        "a Shared Folder is never stored twice"
    );
}

#[test]
fn remove_shared_folder_drops_it() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (_base, folder) = shared_subfolder("videos");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.add_shared_folder(&folder)
        .expect("adding the Shared Folder should persist");
    host.remove_shared_folder(&folder)
        .expect("removing the Shared Folder should persist");

    assert!(
        host.shared_folders().is_empty(),
        "removing a Shared Folder drops it"
    );
}

#[test]
fn removing_a_shared_folder_that_no_longer_exists_still_drops_it() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (base, folder) = shared_subfolder("gone");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.add_shared_folder(&folder)
        .expect("adding the Shared Folder should persist");
    let stored = host.shared_folders()[0].clone();
    drop(base); // the Shared Folder disappears from disk

    host.remove_shared_folder(&stored)
        .expect("removing a gone Shared Folder still works");

    assert!(host.shared_folders().is_empty());
}

#[test]
fn the_receive_folder_defaults_to_a_subfolder_of_the_first_shared_folder() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (_first_base, first) = shared_subfolder("first");
    let (_second_base, second) = shared_subfolder("second");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.add_shared_folder(&first)
        .expect("the first Shared Folder should persist");
    host.add_shared_folder(&second)
        .expect("the second Shared Folder should persist");

    assert_eq!(
        host.receive_folder(),
        Some(canonical(&first).join("Received")),
        "the Receive Folder defaults to a subfolder of the first Shared Folder"
    );
}

#[test]
fn setting_the_receive_folder_explicitly_overrides_the_default() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (_first_base, first) = shared_subfolder("first");
    let (_second_base, second) = shared_subfolder("second");
    let (_rx_base, inbox) = shared_subfolder("inbox");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.add_shared_folder(&first)
        .expect("the first Shared Folder should persist");
    host.set_receive_folder(Some(&inbox))
        .expect("the explicit Receive Folder should persist");

    assert_eq!(
        host.receive_folder(),
        Some(canonical(&inbox)),
        "an explicit choice overrides the default"
    );

    host.add_shared_folder(&second)
        .expect("the second Shared Folder should persist");
    assert_eq!(
        host.receive_folder(),
        Some(canonical(&inbox)),
        "adding another Shared Folder does not pull the explicit choice back"
    );

    host.set_receive_folder(None)
        .expect("clearing the Receive Folder should persist");
    assert_eq!(
        host.receive_folder(),
        Some(canonical(&first).join("Received")),
        "clearing the choice falls back to the default again"
    );
}

#[test]
fn concurrency_and_start_on_launch_round_trip_through_the_control_face() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.set_concurrency(5)
        .expect("setting the concurrency limit should persist");
    assert_eq!(host.concurrency(), 5, "the limit round-trips");

    host.set_start_on_launch(true)
        .expect("setting start-on-launch should persist");
    assert!(host.start_on_launch(), "start-on-launch round-trips on");

    host.set_start_on_launch(false)
        .expect("clearing start-on-launch should persist");
    assert!(!host.start_on_launch(), "start-on-launch round-trips off");
}

#[test]
fn a_zero_concurrency_limit_is_rejected() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    assert!(
        host.set_concurrency(0).is_err(),
        "a concurrency limit of zero cannot run any Transfer"
    );
    assert_eq!(host.concurrency(), DEFAULT_CONCURRENCY);
}

#[test]
fn mutations_survive_a_relaunch_over_the_same_app_data() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (_first_base, first) = shared_subfolder("first");
    let (_rx_base, inbox) = shared_subfolder("inbox");
    let runtime = test_runtime();

    {
        let mut host = host_over(runtime.handle(), app_data.path());
        host.add_shared_folder(&first)
            .expect("adding the Shared Folder should persist");
        host.set_receive_folder(Some(&inbox))
            .expect("setting the Receive Folder should persist");
        host.set_concurrency(7)
            .expect("setting the concurrency limit should persist");
        host.set_start_on_launch(true)
            .expect("setting start-on-launch should persist");
    }

    let relaunched = host_over(runtime.handle(), app_data.path());
    assert_eq!(relaunched.shared_folders(), vec![canonical(&first)]);
    assert_eq!(relaunched.receive_folder(), Some(canonical(&inbox)));
    assert_eq!(relaunched.concurrency(), 7);
    assert!(relaunched.start_on_launch());
}

#[test]
fn the_preferred_port_round_trips_and_persists() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();

    {
        let mut host = host_over(runtime.handle(), app_data.path());
        host.set_preferred_port(Some(8080))
            .expect("setting the preferred port should persist");
        assert_eq!(
            host.preferred_port(),
            Some(8080),
            "the preferred port round-trips on the control face"
        );
    }

    let relaunched = host_over(runtime.handle(), app_data.path());
    assert_eq!(
        relaunched.preferred_port(),
        Some(8080),
        "a fresh launch over the same app-data sees the stored preferred port"
    );

    let mut relaunched = relaunched;
    relaunched
        .set_preferred_port(None)
        .expect("clearing the preferred port should persist");
    assert_eq!(
        relaunched.preferred_port(),
        None,
        "clearing the preferred port falls back to the default port"
    );
}

#[test]
fn a_zero_preferred_port_is_rejected() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    assert!(
        host.set_preferred_port(Some(0)).is_err(),
        "port zero is not a usable preferred port"
    );
    assert_eq!(host.preferred_port(), None);
}

#[test]
fn the_selected_adapter_round_trips_and_persists() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let selected = Ipv4Addr::new(10, 0, 0, 2);

    {
        let mut host = host_over(runtime.handle(), app_data.path());
        host.set_selected_adapter(Some(selected))
            .expect("setting the selected adapter should persist");
        assert_eq!(
            host.selected_adapter(),
            Some(selected),
            "the selected adapter round-trips on the control face"
        );
    }

    let relaunched = host_over(runtime.handle(), app_data.path());
    assert_eq!(
        relaunched.selected_adapter(),
        Some(selected),
        "a fresh launch over the same app-data sees the stored adapter identity"
    );

    let mut relaunched = relaunched;
    relaunched
        .set_selected_adapter(None)
        .expect("clearing the selected adapter should persist");
    assert_eq!(
        relaunched.selected_adapter(),
        None,
        "clearing the selected adapter falls back to the private-LAN default"
    );
}

#[test]
fn the_firewall_explanation_flag_round_trips_and_persists() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();

    {
        let mut host = host_over(runtime.handle(), app_data.path());
        assert!(!host.firewall_explanation_seen(), "the flag starts unseen");
        host.set_firewall_explanation_seen(true)
            .expect("recording the explanation should persist");
        assert!(
            host.firewall_explanation_seen(),
            "the flag round-trips on the control face"
        );
    }

    let relaunched = host_over(runtime.handle(), app_data.path());
    assert!(
        relaunched.firewall_explanation_seen(),
        "a fresh launch over the same app-data sees the recorded flag"
    );
}

#[test]
fn deleting_the_settings_file_restores_the_defaults() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let (_first_base, first) = shared_subfolder("first");
    let runtime = test_runtime();

    {
        let mut host = host_over(runtime.handle(), app_data.path());
        host.add_shared_folder(&first)
            .expect("adding the Shared Folder should persist");
        host.set_concurrency(9)
            .expect("setting the concurrency limit should persist");
        host.set_preferred_port(Some(12345))
            .expect("setting the preferred port should persist");
        host.set_selected_adapter(Some(Ipv4Addr::new(172, 20, 10, 3)))
            .expect("setting the selected adapter should persist");
        host.set_firewall_explanation_seen(true)
            .expect("recording the explanation should persist");
    }

    std::fs::remove_file(app_data.path().join("settings.json"))
        .expect("the settings file to dissolve");

    let relaunched = host_over(runtime.handle(), app_data.path());
    assert!(relaunched.shared_folders().is_empty());
    assert_eq!(relaunched.receive_folder(), None);
    assert_eq!(relaunched.concurrency(), DEFAULT_CONCURRENCY);
    assert!(!relaunched.start_on_launch());
    assert_eq!(relaunched.preferred_port(), None);
    assert_eq!(relaunched.selected_adapter(), None);
    assert!(
        !relaunched.firewall_explanation_seen(),
        "deleting the flag makes the explanation appear on the next first Start"
    );
}

#[test]
fn a_corrupt_settings_file_restores_the_defaults_without_panicking() {
    let app_data = TempDir::new().expect("the app-data folder should exist");

    // Two corrupt shapes: broken JSON, and valid JSON of the wrong type.
    std::fs::write(app_data.path().join("settings.json"), "{ not valid json").unwrap();
    let runtime = test_runtime();
    let host = host_over(runtime.handle(), app_data.path());
    assert!(host.shared_folders().is_empty());
    assert_eq!(host.concurrency(), DEFAULT_CONCURRENCY);

    std::fs::write(
        app_data.path().join("settings.json"),
        "[\"wrong\", \"shape\"]",
    )
    .unwrap();
    let host = host_over(runtime.handle(), app_data.path());
    assert!(host.shared_folders().is_empty());
    assert_eq!(host.receive_folder(), None);
    assert_eq!(host.concurrency(), DEFAULT_CONCURRENCY);
    assert!(!host.start_on_launch());
}

#[test]
fn a_save_leaves_a_valid_file_and_no_stray_temp_file() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.set_concurrency(6)
        .expect("setting the concurrency limit should persist");
    host.set_start_on_launch(true)
        .expect("setting start-on-launch should persist");

    let entries: Vec<String> = std::fs::read_dir(app_data.path())
        .expect("the app-data folder lists")
        .map(|entry| {
            entry
                .expect("one directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec!["settings.json".to_string()],
        "a save leaves exactly one settings file and no temp/partial file"
    );

    // The file is valid: a relaunched Host restores the values from it.
    let relaunched = host_over(runtime.handle(), app_data.path());
    assert_eq!(relaunched.concurrency(), 6);
    assert!(relaunched.start_on_launch());
}

#[test]
fn a_failed_write_keeps_the_previous_values() {
    let app_data = TempDir::new().expect("the app-data folder should exist");
    let runtime = test_runtime();
    let mut host = host_over(runtime.handle(), app_data.path());

    host.set_concurrency(4)
        .expect("setting the concurrency limit should persist");

    // Make the next save fail: the settings path is now a directory, so the
    // atomic rename over it fails.
    let file = app_data.path().join("settings.json");
    std::fs::remove_file(&file).expect("remove the settings file");
    std::fs::create_dir(&file).expect("replace it with a directory");

    assert!(
        host.set_concurrency(9).is_err(),
        "saving onto a directory fails"
    );
    assert_eq!(
        host.concurrency(),
        4,
        "the previous value survives the failed write"
    );

    let entries: Vec<String> = std::fs::read_dir(app_data.path())
        .expect("the app-data folder lists")
        .map(|entry| {
            entry
                .expect("one directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec!["settings.json".to_string()],
        "no stray temp file survives the failed write"
    );
}
