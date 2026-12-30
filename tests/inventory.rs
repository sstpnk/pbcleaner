use pbcleaner::{catalog, model::*, platform, scanner, storage::Store};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

fn write(root: &Path, path: &str, data: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, data).unwrap();
    path
}

fn inventory(root: &Path) -> ScanReport {
    scanner::scan(
        &Settings {
            roots: vec![root.into()],
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        None,
    )
}

#[test]
fn marker_gates_build_outputs_and_source_activity_excludes_them() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "rust/Cargo.toml",
        "[package]\nname='alpha'\nversion='0.1.0'\n",
    );
    write(
        dir.path(),
        "rust/.cargo/config.toml",
        "[build]\ntarget-dir='target'\n",
    );
    let source = write(dir.path(), "rust/src/main.rs", "fn main() {}\n");
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    for path in [
        source,
        dir.path().join("rust/Cargo.toml"),
        dir.path().join("rust/.cargo/config.toml"),
    ] {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past))
            .unwrap();
    }
    write(dir.path(), "rust/target/debug/artifact", vec![3; 8192]);
    write(
        dir.path(),
        "not-a-project/build/important.txt",
        b"user document",
    );
    write(
        dir.path(),
        "not-a-project/target/important.txt",
        b"also user data",
    );
    let report = inventory(dir.path());
    assert_eq!(report.projects.len(), 1);
    assert_eq!(report.resources.len(), 1);
    assert_eq!(report.resources[0].measurement.logical_bytes, 8192);
    assert_eq!(report.projects[0].source.last_modified, Some(1_600_000_000));
    assert!(report.resources[0].source_url.contains("cleansys"));
    assert_eq!(
        fs::read(dir.path().join("not-a-project/build/important.txt")).unwrap(),
        b"user document"
    );
}

#[test]
fn venv_needs_internal_marker_and_nested_bytecode_is_attributed() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "py/pyproject.toml",
        "[project]\nname='python-example'\n",
    );
    write(dir.path(), "py/.venv/pyvenv.cfg", "home = C:/Python\n");
    write(dir.path(), "py/.venv/Lib/package.py", "a=1");
    write(dir.path(), "py/venv/handwritten.txt", "keep me");
    write(dir.path(), "py/src/sub/__pycache__/module.pyc", vec![1; 45]);
    let report = inventory(dir.path());
    assert!(
        report
            .resources
            .iter()
            .any(|r| r.path.ends_with(".venv") && r.kind == ResourceKind::Dependencies)
    );
    assert!(!report.resources.iter().any(|r| r.path.ends_with("venv")));
    assert!(
        report
            .resources
            .iter()
            .any(|r| r.kind == ResourceKind::Bytecode
                && r.measurement.logical_bytes == 45
                && r.owners == vec![report.projects[0].id.clone()])
    );
}

#[test]
fn cargo_workspace_shares_one_output_and_protection_propagates() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['crates/*']\n",
    );
    write(
        dir.path(),
        ".cargo/config.toml",
        "[build]\ntarget-dir='target'\n",
    );
    write(
        dir.path(),
        "crates/child/Cargo.toml",
        "[package]\nname='child'\nversion='0.1.0'\n",
    );
    write(dir.path(), "target/cache", vec![2; 300]);
    let report = inventory(dir.path());
    assert_eq!(report.projects.len(), 2);
    assert_eq!(report.resources.len(), 1);
    assert_eq!(report.resources[0].owners.len(), 2);
    let child = report.projects.iter().find(|p| p.name == "child").unwrap();
    assert!(child.workspace.is_some());
    let mut settings = Settings::default();
    settings.protected.insert(child.id.clone());
    assert!(report.resources[0].protected(&settings));
    assert_eq!(report.unique_resource_bytes, 300);
}

#[test]
fn external_cargo_output_is_explained_but_not_walked_without_scope() {
    let dir = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname='external-output'\nversion='0.1.0'\n",
    );
    let config = format!(
        "[build]\ntarget-dir = {}\n",
        toml::Value::String(external.path().display().to_string())
    );
    write(dir.path(), ".cargo/config.toml", config);
    write(external.path(), "valuable.file", vec![5; 512]);
    let report = inventory(dir.path());
    assert_eq!(report.resources.len(), 1);
    assert!(!report.resources[0].in_scope);
    assert!(!report.resources[0].measurement.measured);
    assert_eq!(report.unique_resource_bytes, 0);
}

#[test]
fn hard_links_count_once_in_aggregate_but_rows_show_logical_bytes() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "package.json", r#"{"name":"hardlink-example"}"#);
    let original = write(dir.path(), "node_modules/a.bin", vec![7; 4096]);
    fs::hard_link(original, dir.path().join("node_modules/b.bin")).unwrap();
    let report = inventory(dir.path());
    assert_eq!(report.resources[0].measurement.logical_bytes, 8192);
    assert_eq!(report.unique_resource_bytes, 4096);
    assert_eq!(report.identity_unknown, 0);
}

#[test]
fn overlap_roots_and_nested_projects_do_not_duplicate_resources() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "package.json",
        r#"{"name":"mono","workspaces":["packages/*"]}"#,
    );
    write(dir.path(), "node_modules/a", vec![0; 10]);
    write(dir.path(), "packages/lib/package.json", r#"{"name":"lib"}"#);
    write(dir.path(), "packages/lib/node_modules/b", vec![0; 20]);
    let report = scanner::scan(
        &Settings {
            roots: vec![dir.path().into(), dir.path().join("packages")],
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        None,
    );
    assert_eq!(report.projects.len(), 2);
    assert_eq!(report.resources.len(), 2);
    assert_eq!(report.unique_resource_bytes, 30);
    assert!(
        report
            .projects
            .iter()
            .find(|p| p.name == "lib")
            .unwrap()
            .workspace
            .is_some()
    );
}

#[test]
fn unavailable_root_is_not_zero_size_success() {
    let dir = tempfile::tempdir().unwrap();
    let report = inventory(&dir.path().join("not-present"));
    assert!(!report.warnings.is_empty());
    assert!(report.is_partial());
}

#[test]
fn cancellation_is_explicit_and_unmeasured_is_not_complete() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "package.json", "{}");
    let report = scanner::scan(
        &Settings {
            roots: vec![dir.path().into()],
            ..Default::default()
        },
        Arc::new(AtomicBool::new(true)),
        None,
    );
    assert!(report.cancelled);
    assert!(report.is_partial());
}

#[test]
fn explicit_cache_outside_scope_is_opt_in_and_ecosystem_alone_is_not_a_link() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "repo/package.json", "{}");
    write(dir.path(), "cache/content-v2/file", vec![1; 55]);
    let mut settings = Settings {
        roots: vec![dir.path().join("repo")],
        ..Default::default()
    };
    settings.caches.push(CacheLocation {
        name: "npm".into(),
        path: dir.path().join("cache"),
        ecosystem: "Node.js".into(),
        explanation: "test cache".into(),
        verified_role: true,
        enabled: false,
        source_url: catalog::KUDU.into(),
    });
    let before = scanner::scan(&settings, Arc::new(AtomicBool::new(false)), None);
    assert!(before.resources.is_empty());
    settings.caches[0].enabled = true;
    let report = scanner::scan(&settings, Arc::new(AtomicBool::new(false)), None);
    assert_eq!(report.resources[0].measurement.logical_bytes, 55);
    assert!(report.resources[0].owners.is_empty());
    assert!(report.resources[0].potential_consumers.is_empty());
}

#[test]
fn config_protection_survives_reload_and_invalid_config_is_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().into()).unwrap();
    let mut settings = Settings::default();
    settings.protected.insert("physical-project-id".into());
    store.save_settings(&settings).unwrap();
    assert!(
        Store::read_settings(dir.path())
            .unwrap()
            .protected
            .contains("physical-project-id")
    );
    let invalid = "version = 999\nprotected=['keep']\n";
    write(dir.path(), "config.toml", invalid);
    assert!(Store::read_settings(dir.path()).is_err());
    assert_eq!(
        fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        invalid
    );
}

#[test]
fn cancelled_snapshot_never_replaces_complete_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().into()).unwrap();
    let full = ScanReport {
        started: 100,
        finished: 101,
        ..Default::default()
    };
    store.save_scan(&full).unwrap();
    store
        .save_scan(&ScanReport {
            started: 200,
            finished: 201,
            cancelled: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(store.latest().unwrap().unwrap().started, 100);
    assert_eq!(store.history().unwrap().len(), 2);
}

#[test]
fn review_signals_are_metadata_only_and_releases_are_not_called_safe() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "build.gradle.kts", "// fixture");
    write(dir.path(), "build/outputs/app.apk", vec![1; 100]);
    write(dir.path(), "build/private.keystore", b"not read by scanner");
    let report = inventory(dir.path());
    assert_eq!(report.resources[0].measurement.review_paths.len(), 2);
    assert_eq!(report.resources[0].kind, ResourceKind::Build);
}

#[test]
fn ai_catalog_excludes_sessions_memories_and_credential_stores() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "home/.codex/cache/item", b"a");
    write(dir.path(), "home/.codex/sessions/session.jsonl", b"private");
    write(dir.path(), "home/.codex/memories/MEMORY.md", b"private");
    write(dir.path(), "roaming/Cursor/Cache/Cache_Data/file", b"c");
    write(
        dir.path(),
        "roaming/Cursor/User/workspaceStorage/history",
        b"private",
    );
    let caches: Vec<_> = catalog::cache_catalog(
        &dir.path().join("home"),
        &dir.path().join("local"),
        &dir.path().join("roaming"),
    )
    .into_iter()
    .filter(|cache| matches!(cache.ecosystem.as_str(), "Codex" | "Cursor"))
    .collect();
    assert_eq!(caches.len(), 2);
    assert!(caches.iter().all(|c| !c.enabled));
    assert!(caches.iter().all(|c| !c.path.components().any(|p| matches!(
        p.as_os_str().to_str(),
        Some("sessions" | "memories" | "User")
    ))));
}

#[cfg(windows)]
#[test]
fn junction_is_not_followed_even_when_nested_inside_a_resource() {
    let dir = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    write(dir.path(), "package.json", "{}");
    fs::create_dir(dir.path().join("node_modules")).unwrap();
    write(external.path(), "keep.txt", vec![5; 2048]);
    let link = dir.path().join("node_modules").join("link");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(external.path())
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let report = inventory(dir.path());
    fs::remove_dir(&link).unwrap();
    assert_eq!(report.resources[0].measurement.logical_bytes, 0);
    assert_eq!(report.resources[0].measurement.skipped, 1);
    assert!(!report.resources[0].measurement.complete);
    assert_eq!(
        fs::read(external.path().join("keep.txt")).unwrap().len(),
        2048
    );
    assert!(platform::identity(external.path()).is_some());
}

#[test]
fn git_worktree_common_dir_is_resolved_without_running_git() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "main/.git/HEAD", "ref: refs/heads/main\n");
    write(
        dir.path(),
        "main/.git/worktrees/agent/HEAD",
        "ref: refs/heads/feature\n",
    );
    write(dir.path(), "main/.git/worktrees/agent/commondir", "../..\n");
    write(
        dir.path(),
        "agent/.git",
        "gitdir: ../main/.git/worktrees/agent\n",
    );
    let report = inventory(dir.path());
    assert_eq!(report.projects.len(), 2);
    assert_eq!(
        report.projects[0].git_common_dir,
        report.projects[1].git_common_dir
    );
    assert!(
        report
            .projects
            .iter()
            .any(|p| p.branch.as_deref() == Some("feature"))
    );
}

#[test]
fn parent_project_protection_covers_nested_module_outputs() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "settings.gradle.kts", "include(\":app\")");
    write(dir.path(), "app/build.gradle.kts", "// fixture");
    write(dir.path(), "app/build/intermediates/file", vec![1; 100]);
    let report = inventory(dir.path());
    let parent = report
        .projects
        .iter()
        .find(|p| p.path == platform::normalized(dir.path()))
        .unwrap();
    let mut settings = Settings::default();
    settings.protected.insert(parent.id.clone());
    assert!(report.resources[0].protected(&settings));
}

#[cfg(windows)]
#[test]
fn second_writer_is_rejected_without_overwriting_settings() {
    let dir = tempfile::tempdir().unwrap();
    let first = Store::open(dir.path().into()).unwrap();
    assert!(Store::open(dir.path().into()).is_err());
    drop(first);
    assert!(Store::open(dir.path().into()).is_ok());
}

#[test]
fn cargo_metadata_is_not_mistaken_for_declared_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname='main'\nversion='0.1.0'\n[dependencies.actual]\npath='real-lib'\n[package.metadata.custom.dependencies.not_a_dependency]\npath='fake-lib'\n",
    );
    write(dir.path(), "real-lib/src/lib.rs", "// fixture");
    write(dir.path(), "fake-lib/note.txt", "user metadata");
    let report = inventory(dir.path());
    assert_eq!(
        report.projects[0].dependencies,
        vec![platform::normalized(&dir.path().join("real-lib"))]
    );
}
