use game_runtime::voile::{self, Install, engine_patch};
use serde_json::json;
use std::{fs, path::Path, process::Command};

const SUPPORTED: &str = "v26.3.0-27.beta1";
const NEWER: &str = "v26.3.0-28.beta2";

fn release(root: &Path, version: &str) {
    let runtime = root.join(version);
    fs::create_dir_all(runtime.join("bin")).unwrap();
    fs::write(runtime.join("bin/wine"), "wine").unwrap();
    fs::write(runtime.join("runtime.json"), json!({"version":version}).to_string()).unwrap();
}

#[test]
fn the_feed_and_beta_setting_do_not_choose_the_cli_runtime() {
    voile::require_engine_patch();
    let library = tempfile::tempdir().unwrap();
    let root = &library.path().join("Voile");
    release(root, NEWER);
    assert_eq!(voile::release().version, SUPPORTED);
    assert_eq!(voile::runtime(root), None);
    assert_eq!(voile::inspect(root).installed.as_deref(), Some(NEWER));
    assert!(!voile::inspect(root).host_features);
    release(root, SUPPORTED);
    assert_eq!(voile::runtime(root), Some(root.join(SUPPORTED)));
    let offer = |version| json!({"version":version,"contract":1,"url":"unused","size":1,"sha256":"unused"});
    let latest = "v26.3.0-29";
    release(root, latest);
    let feed = json!({"format":1,"releases":[offer(latest)],"prereleases":[offer(NEWER)]});
    fs::write(root.join("feed.json"), feed.to_string()).unwrap();
    for take in [true, false] {
        voile::take_prereleases(root, take).unwrap();
        assert_eq!(voile::available_but_unsupported(root), [latest, NEWER]);
        assert_eq!(voile::installed_release(root).as_deref(), Some(SUPPORTED));
        assert_eq!(voile::linux_runtime(root), Some(root.join(SUPPORTED).join("linux")));
    }
    let development = root.join("current/linux");
    for path in ["engine/fexdarwin-run", "wine/bin/wine"] {
        let file = development.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "development").unwrap();
    }
    assert!(voile::is_development(root));
    assert_eq!(voile::linux_runtime(root).as_ref(), Some(&development));
    assert_eq!(engine_patch::apply(&development).unwrap().0, engine_patch::Keyboard::Us);
    assert!(!voile::inspect(root).host_features);
}

#[test]
fn unknown_and_foreign_files_never_start_or_offer_host_features() {
    voile::require_engine_patch();
    let library = tempfile::tempdir().unwrap();
    let root = &library.path().join("Voile");
    for version in [NEWER, SUPPORTED] {
        release(root, version);
        let linux = root.join(version).join("linux");
        fs::create_dir_all(linux.join("engine")).unwrap();
        fs::write(linux.join("engine/wsd"), "foreign").unwrap();
        let refused = engine_patch::apply(&linux).unwrap_err();
        assert_eq!(refused.action.name(), "repair");
        assert!(!voile::inspect(root).host_features);
    }
}

#[tokio::test]
#[ignore = "needs OBELISK_NEWER_RUNTIME and OBELISK_PATCH_ARCHIVE on APFS"]
async fn a_start_replaces_only_an_idle_library_and_requires_the_current_patch() {
    voile::require_engine_patch();
    let library = tempfile::tempdir().unwrap();
    let root = &library.path().join("Voile");
    fs::create_dir(root).unwrap();
    let source = std::env::var_os("OBELISK_NEWER_RUNTIME").unwrap();
    assert!(Command::new("cp").arg("-cR").arg(source).arg(root.join(NEWER)).status().unwrap().success());
    assert_eq!(voile::unsupported_installation(root).as_deref(), Some(NEWER));
    let archive = std::env::var_os("OBELISK_PATCH_ARCHIVE").unwrap();
    let install = Install::new();
    let run = || install.run(root, Some(Path::new(&archive)));
    engine_patch::provision(library.path()).unwrap();
    let lock = fs::File::create(library.path().join("Voile.locks/library.lock")).unwrap();
    lock.lock_shared().unwrap();
    assert_eq!(run().await, Err(voile::Failure::InUse));
    assert!(!root.join(SUPPORTED).exists());
    lock.unlock().unwrap();
    let destination = run().await.unwrap();
    assert_eq!(destination, root.join(SUPPORTED));
    let linux = destination.join("linux");
    assert!(!voile::inspect(root).host_features);
    lock.lock_shared().unwrap();
    assert_eq!(engine_patch::apply(&linux).unwrap_err().action.name(), "repair");
    lock.unlock().unwrap();
    let (_, pin) = engine_patch::apply(&linux).unwrap();
    let status = voile::inspect(root);
    assert!(status.host_features);
    assert!(status.files.unwrap().iter().all(|(_, state)| *state == "ours"));
    drop(pin);
    lock.lock().unwrap();
    assert!(!voile::inspect(root).host_features);
    lock.unlock().unwrap();
    voile::remove_replaced(root);
    assert!(!root.join(NEWER).exists());
    fs::write(linux.join("engine/wsd"), "foreign").unwrap();
    assert!(!voile::inspect(root).host_features);
    assert_eq!(engine_patch::apply(&linux).unwrap_err().action.name(), "repair");
}
