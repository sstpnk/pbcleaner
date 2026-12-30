use pbcleaner::{analysis, catalog, model::*, platform, scanner, storage::Store};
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
fn scan(root: &Path) -> ScanReport {
    scanner::scan(
        &Settings {
            roots: vec![root.into()],
            max_depth: 1,
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        None,
    )
}
fn cache(root: &Path, eco: &str) -> CacheLocation {
    CacheLocation {
        name: "Fixture".into(),
        path: root.into(),
        ecosystem: eco.into(),
        explanation: "fixture".into(),
        verified_role: true,
        enabled: true,
        source_url: catalog::DEVELOPER.into(),
    }
}

#[test]
fn deep_projects_are_found_even_with_legacy_depth_one_and_sources_are_not_capped() {
    let d = tempfile::tempdir().unwrap();
    let mut deep = d.path().to_path_buf();
    for _ in 0..75 {
        deep.push("a");
    }
    write(&deep, "package.json", r#"{"name":"deep"}"#);
    write(&deep, "node_modules/a", [1; 19]);
    let r = scan(d.path());
    assert_eq!(r.projects.len(), 1);
    assert_eq!(r.unique_resource_bytes, 19);
    assert!(r.projects[0].source.complete);
    assert!(!r.warnings.iter().any(|w| w.contains("глубин")));
}

#[test]
fn pnpm_workspace_local_graph_and_reverse_impact_are_real() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", r#"{"name":"mono"}"#);
    write(
        d.path(),
        "pnpm-workspace.yaml",
        "packages:\n  - 'packages/*'\n  - '!packages/excluded'\n",
    );
    write(
        d.path(),
        "packages/lib/package.json",
        r#"{"name":"@fixture/lib"}"#,
    );
    write(
        d.path(),
        "packages/app/package.json",
        r#"{"name":"app","dependencies":{"@fixture/lib":"workspace:*"}}"#,
    );
    write(d.path(), "packages/lib/node_modules/installed", [0; 31]);
    write(
        d.path(),
        "packages/excluded/package.json",
        r#"{"name":"excluded"}"#,
    );
    let r = scan(d.path());
    let lib = r
        .projects
        .iter()
        .find(|p| p.name == "@fixture/lib")
        .unwrap();
    let app = r.projects.iter().find(|p| p.name == "app").unwrap();
    assert_eq!(r.analysis.groups.len(), 2);
    assert!(lib.workspace.is_some());
    assert!(
        r.projects
            .iter()
            .find(|p| p.name == "excluded")
            .unwrap()
            .workspace
            .is_none()
    );
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.from == app.id && e.to == lib.id && e.kind == "Локальная зависимость")
    );
    assert!(analysis::affected(&r, &r.resources[0]).contains(&app.id));
}

#[test]
fn npm_content_integrity_links_only_the_matching_project() {
    use base64::Engine;
    let d = tempfile::tempdir().unwrap();
    let digest = [7u8; 64];
    let encoded = base64::engine::general_purpose::STANDARD.encode(digest);
    let hex = "07".repeat(64);
    let cache_dir = d.path().join("npm");
    write(
        &cache_dir,
        &format!("content-v2/sha512/07/07/{}", &hex[4..]),
        [9; 12],
    );
    write(d.path(), "yes/package.json", r#"{"name":"yes"}"#);
    write(
        d.path(),
        "yes/package-lock.json",
        format!(
            r#"{{"lockfileVersion":3,"packages":{{"node_modules/lib":{{"version":"1.0.0","integrity":"sha512-{encoded}"}}}}}}"#
        ),
    );
    write(d.path(), "no/package.json", r#"{"name":"no"}"#);
    let settings = Settings {
        roots: vec![d.path().join("yes"), d.path().join("no")],
        caches: vec![cache(&cache_dir, "Node.js")],
        ..Default::default()
    };
    let r = scanner::scan(&settings, Arc::new(AtomicBool::new(false)), None);
    let resource = &r.resources[0];
    let yes = r.projects.iter().find(|p| p.name == "yes").unwrap();
    assert_eq!(resource.potential_consumers, vec![yes.id.clone()]);
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.from == yes.id && e.to == resource.id && e.matches == 1)
    );
}

#[test]
fn cargo_registry_match_does_not_assign_every_rust_project() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "a/Cargo.toml",
        "[package]\nname='a'\nversion='1.0.0'\n",
    );
    write(
        d.path(),
        "a/Cargo.lock",
        "version=4\n[[package]]\nname='serde'\nversion='1.0.0'\nsource='registry+https://github.com/rust-lang/crates.io-index'\n",
    );
    write(
        d.path(),
        "b/Cargo.toml",
        "[package]\nname='b'\nversion='1.0.0'\n",
    );
    write(
        d.path(),
        ".cargo/registry/cache/index.crates.io-fixture/serde-1.0.0.crate",
        [3; 7],
    );
    let r = scan(d.path());
    let resource = r
        .resources
        .iter()
        .find(|r| r.kind == ResourceKind::SharedCache)
        .unwrap();
    assert_eq!(resource.potential_consumers.len(), 1);
    assert_eq!(r.analysis.groups.len(), 2);
}

#[test]
fn python_exact_pin_matches_wheel_and_editable_links_a_local_project() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "app/pyproject.toml", "[project]\nname='app'\n");
    write(d.path(), "app/requirements.txt", "example_pkg==1.2.3\n");
    write(d.path(), "lib/pyproject.toml", "[project]\nname='lib'\n");
    write(d.path(), "app/.venv/pyvenv.cfg", "home = python");
    let url = url::Url::from_directory_path(d.path().join("lib")).unwrap();
    write(
        d.path(),
        "app/.venv/Lib/site-packages/lib-1.dist-info/direct_url.json",
        serde_json::json!({"url":url.as_str(),"dir_info":{"editable":true}}).to_string(),
    );
    write(
        d.path(),
        "pip/Cache/wheels/abc/example_pkg-1.2.3-py3-none-any.whl",
        [1; 10],
    );
    let r = scan(d.path());
    let app = r.projects.iter().find(|p| p.name == "app").unwrap();
    let lib = r.projects.iter().find(|p| p.name == "lib").unwrap();
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.from == app.id && e.to == lib.id && e.kind == "Локальная зависимость")
    );
    assert!(r.resources.iter().any(|r| r.kind == ResourceKind::SharedCache && r.potential_consumers.contains(&app.id)));
}

#[test]
fn gradle_custom_output_and_cache_coordinates_keep_final_artifacts_separate() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "app/build.gradle.kts",
        "buildDir = file(\"../outputs\")\ndependencies { implementation(\"org.example:library:1.0\") }\n",
    );
    write(d.path(), "outputs/intermediates/class.obj", [1; 100]);
    write(d.path(), "outputs/outputs/app.apk", [1; 200]);
    write(
        d.path(),
        ".gradle/caches/modules-2/files-2.1/org.example/library/1.0/abc/library-1.0.jar",
        [1; 300],
    );
    let r = scan(d.path());
    let build = r
        .resources
        .iter()
        .find(|r| r.kind == ResourceKind::Build)
        .unwrap();
    assert_eq!(build.measurement.logical_bytes, 300);
    assert_eq!(
        build
            .measurement
            .parts
            .iter()
            .find(|p| p.class == analysis::FINAL)
            .unwrap()
            .bytes,
        200
    );
    assert_eq!(
        build
            .measurement
            .parts
            .iter()
            .find(|p| p.class == analysis::INTERMEDIATE)
            .unwrap()
            .bytes,
        100
    );
    assert!(
        r.resources
            .iter()
            .any(|r| r.kind == ResourceKind::SharedCache && r.potential_consumers.len() == 1)
    );
}

#[test]
fn orphan_findings_need_manual_evidence_and_protection_propagates() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "project/package.json", r#"{"name":"real"}"#);
    write(d.path(), "lost/node_modules/a", [1; 23]);
    let first = scan(d.path());
    assert_eq!(first.resources[0].kind, ResourceKind::Unverified);
    let mut settings = Settings {
        roots: vec![d.path().into()],
        ..Default::default()
    };
    settings.bindings.push(ManualBinding {
        resource: first.resources[0].id.clone(),
        project: first.projects[0].id.clone(),
    });
    settings.protected.insert(first.projects[0].id.clone());
    let r = scanner::scan(&settings, Arc::new(AtomicBool::new(false)), None);
    assert!(r.resources[0].protected(&settings));
    assert_eq!(r.resources[0].kind, ResourceKind::Unverified);
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.kind == "Связь пользователя")
    );
}

#[test]
fn growth_uses_matching_complete_resource_samples_and_history_reopens() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", "{}");
    write(d.path(), "node_modules/file", [0; 100]);
    let old = scan(d.path());
    write(d.path(), "node_modules/file", [0; 250]);
    let new = scan(d.path());
    assert_eq!(analysis::growth(&new, &old)[0].delta, 150);
    let mut partial = new.clone();
    partial.resources[0].measurement.complete = false;
    assert!(analysis::growth(&partial, &old).is_empty());
    let mut changed_scope = new.clone();
    changed_scope.scope.push('x');
    assert!(analysis::growth(&changed_scope, &old).is_empty());
    let db = tempfile::tempdir().unwrap();
    let mut store = Store::open(db.path().into()).unwrap();
    store.save_scan(&old).unwrap();
    store.save_scan(&new).unwrap();
    let id = store.history().unwrap()[0].id;
    let restored = store.load(id).unwrap();
    let baseline = store.baseline_before(&restored, id).unwrap().unwrap();
    assert_eq!(analysis::growth(&restored, &baseline)[0].delta, 150);
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let output = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link.to_string_lossy().replace('/', "\\"))
        .arg(target.to_string_lossy().replace('/', "\\"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
#[test]
fn directory_cycle_is_bounded_by_identity_and_linked_output_is_measured_once() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "project/build.gradle.kts", "// fixture");
    write(d.path(), "physical/intermediates/class.obj", [0; 123]);
    let alias = d.path().join("project/build");
    let cycle = d.path().join("physical/loop");
    junction(&alias, &d.path().join("physical"));
    junction(&cycle, d.path());
    let r = scan(d.path());
    fs::remove_dir(&cycle).unwrap();
    fs::remove_dir(&alias).unwrap();
    assert_eq!(
        r.resources
            .iter()
            .filter(|r| r.kind == ResourceKind::Build)
            .count(),
        1
    );
    assert_eq!(r.unique_resource_bytes, 123);
    assert!(r.analysis.repeated > 0);
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.kind == "Путь сборки через ссылку")
    );
}

#[test]
fn real_git_status_and_worktree_grouping_do_not_mutate_index_or_working_files() {
    let d = tempfile::tempdir().unwrap();
    fn git(path: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::create_dir(d.path().join("main")).unwrap();
    let main = d.path().join("main");
    git(&main, &["init", "-b", "main"]);
    write(&main, "package.json", r#"{"name":"repo"}"#);
    git(&main, &["add", "package.json"]);
    git(
        &main,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    );
    let other = d.path().join("agent");
    git(
        &main,
        &["worktree", "add", "-b", "agent", other.to_str().unwrap()],
    );
    write(&main, "package.json", r#"{"name":"changed"}"#);
    write(&main, "untracked.txt", "keep");
    let index = fs::read(main.join(".git/index")).unwrap();
    let index_time = fs::metadata(main.join(".git/index"))
        .unwrap()
        .modified()
        .unwrap();
    let r = scan(d.path());
    assert_eq!(r.analysis.groups.len(), 1);
    assert_eq!(r.analysis.groups[0].working_copies.len(), 2);
    assert!(
        r.analysis
            .git
            .iter()
            .any(|g| g.checked && g.modified == 1 && g.untracked == 1 && g.commit.is_some())
    );
    assert_eq!(index, fs::read(main.join(".git/index")).unwrap());
    assert_eq!(
        index_time,
        fs::metadata(main.join(".git/index"))
            .unwrap()
            .modified()
            .unwrap()
    );
    assert_eq!(
        fs::read_to_string(main.join("untracked.txt")).unwrap(),
        "keep"
    );
    assert!(platform::identity(&main).is_some());
}

#[cfg(windows)]
#[test]
fn skipping_a_junction_does_not_skip_its_siblings() {
    let d = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let alias = d.path().join("aaa-junction");
    junction(&alias, outside.path());
    write(
        d.path(),
        "zzz-project/package.json",
        r#"{"name":"after-link"}"#,
    );
    write(d.path(), "zzz-project/node_modules/pkg", [1; 42]);
    let r = scan(d.path());
    fs::remove_dir(&alias).unwrap();
    assert!(r.projects.iter().any(|p| p.name == "after-link"));
    assert_eq!(r.unique_resource_bytes, 42);
    assert!(
        r.analysis
            .coverage
            .iter()
            .any(|c| c.incomplete && c.path.ends_with("aaa-junction"))
    );
}

#[test]
fn legacy_protection_ids_are_migrated_without_losing_restrictive_choices() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", "{}");
    let new = scan(d.path());
    let mut old = new.clone();
    old.schema = 1;
    old.projects[0].id = "legacy-id".into();
    let mut settings = Settings::default();
    settings.protected.insert("legacy-id".into());
    assert!(analysis::migrate_legacy_settings(&mut settings, &old, &new));
    assert!(settings.protected.contains(&new.projects[0].id));
    let db = tempfile::tempdir().unwrap();
    let mut store = Store::open(db.path().into()).unwrap();
    store.save_scan(&old).unwrap();
    store.save_scan(&ScanReport::default()).unwrap();
    settings.protected.clear();
    settings.protected.insert("legacy-id".into());
    assert!(store.migrate_settings(&mut settings, &new).unwrap());
    assert!(settings.protected.contains(&new.projects[0].id));
}

#[test]
fn commented_gradle_declarations_do_not_become_dependencies_or_outputs() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "app/build.gradle.kts",
        "/* buildDir = file(\"../fake\")\nimplementation(\"org.example:library:1.0\") */\n// implementation(project(\":lib\"))\n",
    );
    write(d.path(), "fake/file", [0; 11]);
    write(
        d.path(),
        ".gradle/caches/modules-2/files-2.1/org.example/library/1.0/abc/library.jar",
        [0; 21],
    );
    let r = scan(d.path());
    assert!(!r.resources.iter().any(|r| r.kind == ResourceKind::Build));
    assert!(r.resources.iter().all(|r| r.potential_consumers.is_empty()));
    assert!(r.projects.iter().all(|p| p.dependencies.is_empty()));
}

#[test]
fn nested_installed_packages_are_not_discovered_as_projects() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", r#"{"name":"owner"}"#);
    write(
        d.path(),
        "generated/dist/node_modules/vendor/package.json",
        r#"{"name":"vendor"}"#,
    );
    write(
        d.path(),
        "generated/dist/node_modules/vendor/node_modules/private/package.json",
        r#"{"name":"private"}"#,
    );
    let r = scan(d.path());
    assert_eq!(r.projects.len(), 1);
    assert_eq!(r.resources.len(), 1);
    assert_eq!(r.resources[0].kind, ResourceKind::Unverified);
    assert!(r.resources[0].owners.is_empty());
}
