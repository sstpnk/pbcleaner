use pbcleaner::{
    analysis, insights, model::*, platform, project_context, readiness, scanner, storage::Store,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

fn write(root: &Path, path: &str, data: impl AsRef<[u8]>) -> PathBuf {
    let p = root.join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, data).unwrap();
    p
}
fn scan(root: &Path) -> ScanReport {
    scanner::scan(
        &Settings {
            roots: vec![root.into()],
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        None,
    )
}
fn git(root: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cargo_inheritance_uses_workspace_root_alias_and_target_sections_only() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['crates/*']\n[workspace.dependencies.renamed]\npackage='real-lib'\npath='crates/lib'\n[workspace.dependencies.unused]\npath='not-consumed'\n",
    );
    write(
        d.path(),
        "crates/app/Cargo.toml",
        "[package]\nname='app'\nversion='1.0.0'\n[target.'cfg(windows)'.dependencies]\nrenamed.workspace=true\n[package.metadata.dependencies.fake]\nworkspace=true\n",
    );
    write(
        d.path(),
        "crates/lib/Cargo.toml",
        "[package]\nname='real-lib'\nversion='1.0.0'\n",
    );
    let r = scan(d.path());
    let app = r.projects.iter().find(|p| p.name == "app").unwrap();
    let lib = r.projects.iter().find(|p| p.name == "real-lib").unwrap();
    assert_eq!(app.dependencies, vec![lib.path.clone()]);
    assert!(
        r.projects
            .iter()
            .find(|p| p.path == platform::normalized(d.path()))
            .unwrap()
            .dependencies
            .is_empty()
    );
    assert!(r.analysis.edges.iter().any(|e| e.from == app.id
        && e.to == lib.id
        && e.kind == "Наследование зависимости Cargo"
        && e.source.ends_with("Cargo.toml")));
}

#[test]
fn explicit_external_cargo_member_uses_the_declared_workspace_output() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "ws/Cargo.toml",
        "[workspace]\nmembers=['../external']\n",
    );
    write(
        d.path(),
        "external/Cargo.toml",
        "[package]\nname='external'\nversion='1.0.0'\nworkspace='../ws'\n",
    );
    write(d.path(), "ws/target/debug/deps/cache.rlib", [1; 51]);
    let r = scan(d.path());
    let child = r.projects.iter().find(|p| p.name == "external").unwrap();
    assert!(child.workspace.is_some());
    assert_eq!(r.resources.len(), 1);
    assert_eq!(r.resources[0].owners.len(), 2);
    assert_eq!(r.unique_resource_bytes, 51);
}

#[test]
fn gradle_catalog_resolves_used_aliases_bundles_versions_and_ignores_unused_dynamic_entries() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "settings.gradle.kts", "include(\":app\")");
    write(
        d.path(),
        "gradle/libs.versions.toml",
        "[versions]\nstable='1.2.3'\n[libraries]\nfirst-lib={module='org.example:first',version.ref='stable'}\nsecond={group='org.example',name='second',version='2.0'}\nunused='org.example:unused:9.0'\ndynamic='org.example:dynamic:1.+'\n[bundles]\nall-used=['second']\n",
    );
    write(
        d.path(),
        "app/build.gradle.kts",
        "dependencies {\nimplementation(libs.first.lib)\napi(libs.bundles.all.used)\n// implementation(libs.unused)\nimplementation(libs.dynamic)\n}\n",
    );
    let r = scan(d.path());
    let p = r.projects.iter().find(|p| p.path.ends_with("app")).unwrap();
    let packages = project_context::gradle_catalog_packages(p);
    assert_eq!(packages.len(), 2);
    assert!(
        packages
            .iter()
            .any(|(m, v, _)| m == "org.example:first" && v == "1.2.3")
    );
    assert!(packages.iter().any(|(m, _, _)| m == "org.example:second"));
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.from == p.id && e.kind == "Версионный каталог Gradle" && e.matches == 2)
    );
}

#[test]
fn plain_manifest_root_groups_vendor_and_examples_without_pretending_they_are_working_copies() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "settings.gradle.kts", "include(\":app\")");
    write(d.path(), "app/build.gradle.kts", "// fixture");
    write(
        d.path(),
        "jni/third_party/vendor/Cargo.toml",
        "[package]\nname='vendor'\nversion='1.0.0'\n",
    );
    write(
        d.path(),
        "examples/demo/package.json",
        r#"{"name":"example"}"#,
    );
    let r = scan(d.path());
    assert_eq!(r.analysis.groups.len(), 1);
    let vendor = r.projects.iter().find(|p| p.name == "vendor").unwrap();
    let example = r.projects.iter().find(|p| p.name == "example").unwrap();
    assert_eq!(
        project_context::role(&r, &Settings::default(), &vendor.id),
        ProjectRole::Vendored
    );
    assert_eq!(
        project_context::role(&r, &Settings::default(), &example.id),
        ProjectRole::Example
    );
    let mut settings = Settings::default();
    settings
        .project_roles
        .insert(example.id.clone(), ProjectRole::Working);
    assert_eq!(
        project_context::role(&r, &settings, &example.id),
        ProjectRole::Working
    );
}

#[test]
fn tracked_files_inside_build_outputs_are_explicitly_excluded() {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init"]);
    write(d.path(), "build.gradle.kts", "// fixture");
    write(d.path(), "build/intermediates/authored.txt", "keep");
    git(
        d.path(),
        &[
            "add",
            "build.gradle.kts",
            "build/intermediates/authored.txt",
        ],
    );
    let r = scan(d.path());
    let resource = &r.resources[0];
    let audit = r
        .analysis
        .audits
        .iter()
        .find(|a| a.resource == resource.id)
        .unwrap();
    assert!(audit.git_checked);
    assert_eq!(audit.tracked_count, 1);
    assert_eq!(
        readiness::evaluate(
            &r,
            resource,
            &Settings::default(),
            Some(&insights::selected_classes(resource))
        )
        .level,
        Readiness::Excluded
    );
}

#[test]
fn python_record_detects_modified_installed_file_without_rewriting_it() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "pyproject.toml", "[project]\nname='python'\n");
    write(d.path(), ".venv/pyvenv.cfg", "home=python");
    let expected =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(b"original"));
    write(d.path(), ".venv/Lib/site-packages/pkg.py", b"modified");
    write(
        d.path(),
        ".venv/Lib/site-packages/pkg-1.dist-info/RECORD",
        format!("pkg.py,sha256={expected},8\npkg-1.dist-info/RECORD,,\n"),
    );
    let r = scan(d.path());
    let venv = r
        .resources
        .iter()
        .find(|r| r.kind == ResourceKind::Dependencies)
        .unwrap();
    let audit = r
        .analysis
        .audits
        .iter()
        .find(|a| a.resource == venv.id)
        .unwrap();
    assert_eq!(audit.dependency_changed, 1);
    assert_eq!(
        fs::read(d.path().join(".venv/Lib/site-packages/pkg.py")).unwrap(),
        b"modified"
    );
}

#[test]
fn node_installed_version_drift_is_an_observed_difference_not_a_clean_environment() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", "{}");
    write(
        d.path(),
        "node_modules/.package-lock.json",
        r#"{"packages":{"node_modules/example":{"version":"1.0.0"}}}"#,
    );
    write(
        d.path(),
        "node_modules/example/package.json",
        r#"{"name":"example","version":"2.0.0"}"#,
    );
    let r = scan(d.path());
    let audit = &r.analysis.audits[0];
    assert_eq!(audit.dependency_changed, 1);
    assert!(audit.dependency_unknown > 0);
}

fn assessment_fixture() -> (tempfile::TempDir, ScanReport) {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "build.gradle.kts", "// fixture");
    write(d.path(), "build/intermediates/a.obj", [1; 10]);
    write(d.path(), "build/outputs/final.apk", [1; 20]);
    let mut r = scan(d.path());
    r.analysis.processes = ProcessObservation {
        enumerated: true,
        checked_at: now(),
        ..Default::default()
    };
    r.analysis.git.clear();
    r.analysis.audits = vec![ResourceAudit {
        resource: r.resources[0].id.clone(),
        identity_matches: true,
        git_checked: true,
        checked_at: now(),
        ..Default::default()
    }];
    (d, r)
}

#[test]
fn selected_parts_status_tracks_protection_final_artifacts_activity_and_staleness() {
    let (_d, mut r) = assessment_fixture();
    let settings = Settings::default();
    let parts = insights::selected_classes(&r.resources[0]);
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &settings, Some(&parts)).level,
        Readiness::Candidate
    );
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &settings, None).level,
        Readiness::Excluded
    );
    r.analysis.audits[0].activity.push(BuildActivity {
        pid: 123,
        tool: "rustc".into(),
        exact_path: true,
        active_build: true,
        ..Default::default()
    });
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &settings, Some(&parts)).level,
        Readiness::Excluded
    );
    r.analysis.audits[0].activity.clear();
    r.analysis.audits[0].checked_at = now() - 1900;
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &settings, Some(&parts)).level,
        Readiness::Review
    );
    r.analysis.audits.clear();
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &settings, Some(&parts)).level,
        Readiness::Review
    );
    r.resources[0].id = "path:opaque".into();
    r.analysis.audits = vec![ResourceAudit {
        resource: r.resources[0].id.clone(),
        identity_matches: true,
        git_checked: true,
        checked_at: now(),
        ..Default::default()
    }];
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &settings, Some(&parts)).level,
        Readiness::Review
    );
}

#[test]
fn process_path_capture_ignores_secrets_and_keeps_only_build_path_options() {
    let d = tempfile::tempdir().unwrap();
    let output = d.path().join("target");
    let args = vec![
        "rustc.exe".into(),
        "--token=private-value".into(),
        "--out-dir".into(),
        output.display().to_string(),
        "--password".into(),
        "secret".into(),
    ];
    let paths = readiness::process_paths(&args, None);
    assert_eq!(paths, vec![output]);
    assert!(!format!("{paths:?}").contains("secret"));
}

#[test]
fn timeline_has_gaps_for_missing_or_incompatible_measurements_and_does_not_zero_them() {
    let (_d, mut a) = assessment_fixture();
    a.started = 10;
    a.finished = 11;
    a.scope = "same".into();
    let id = a.resources[0].id.clone();
    let group = a.analysis.groups[0].id.clone();
    let mut b = a.clone();
    b.finished = 21;
    b.resources[0].measurement.complete = false;
    let mut c = a.clone();
    c.finished = 31;
    c.resources[0].measurement.logical_bytes += 100;
    let history = vec![
        insights::Snapshot::from_report(3, &c),
        insights::Snapshot::from_report(2, &b),
        insights::Snapshot::from_report(1, &a),
    ];
    let points = insights::series(&history, &c, Some(3), &id, false, 30);
    assert_eq!(points.len(), 3);
    assert!(points[1].value.is_none());
    assert_eq!(points[2].value.unwrap() - points[0].value.unwrap(), 100);
    c.refreshed_resources = vec!["other-resource".into()];
    let history = vec![
        insights::Snapshot::from_report(4, &c),
        insights::Snapshot::from_report(1, &a),
    ];
    assert_eq!(
        insights::series(&history, &c, Some(4), &id, false, 30).len(),
        1
    );
    assert!(
        insights::series(&history, &c, Some(4), &group, true, 30)
            .last()
            .unwrap()
            .value
            .is_none()
    );
}

#[test]
fn group_budget_counts_a_shared_output_once_and_pause_mute_survive_reload() {
    let (_d, r) = assessment_fixture();
    let group = &r.analysis.groups[0];
    let (size, complete) = insights::group_volume(&r, group);
    assert!(complete);
    assert_eq!(size, 30);
    let mut settings = Settings::default();
    settings.project_budgets.insert(group.id.clone(), 1);
    settings.alerts_paused_until = now() + 3600;
    let items = insights::recommendations(&r, &settings, &[], None);
    let item = items
        .iter()
        .find(|i| i.key.starts_with("budget:group:"))
        .unwrap();
    assert!(!insights::signal_visible(&settings, item));
    settings.alerts_paused_until = 0;
    settings.muted_signals.insert(item.key.clone());
    assert!(!insights::signal_visible(&settings, item));
    let state = tempfile::tempdir().unwrap();
    let store = Store::open(state.path().into()).unwrap();
    store.save_settings(&settings).unwrap();
    let settings = Store::read_settings(state.path()).unwrap();
    assert_eq!(settings.project_budgets[&group.id], 1);
    assert!(settings.muted_signals.contains(&item.key));
}

#[test]
fn resource_refresh_updates_the_selected_size_without_claiming_a_new_full_inventory() {
    let (d, old) = assessment_fixture();
    let id = old.resources[0].id.clone();
    write(d.path(), "build/intermediates/added.obj", [2; 40]);
    let settings = Settings {
        roots: vec![d.path().into()],
        ..Default::default()
    };
    let r = scanner::refresh_resources(
        &settings,
        &old,
        std::slice::from_ref(&id),
        Arc::new(AtomicBool::new(false)),
        None,
    );
    assert_eq!(r.resources[0].measurement.logical_bytes, 70);
    assert_eq!(r.refreshed_resources, vec![id]);
    assert!(r.is_partial());
    assert_eq!(r.scope, old.scope);
    assert_eq!(r.unique_resource_bytes, old.unique_resource_bytes);
    assert_eq!(r.identity_unknown, old.identity_unknown);
    assert!(!insights::group_volume(&r, &r.analysis.groups[0]).1);
    assert_eq!(
        readiness::evaluate(
            &r,
            &r.resources[0],
            &settings,
            Some(&BTreeSet::from([analysis::INTERMEDIATE.into()]))
        )
        .level,
        Readiness::Review
    );
}

#[test]
fn refresh_respects_new_exclusions_and_does_not_report_zero_size_success() {
    let (d, old) = assessment_fixture();
    let settings = Settings {
        roots: vec![d.path().into()],
        excluded: vec![d.path().join("build")],
        ..Default::default()
    };
    let r = scanner::refresh_resources(
        &settings,
        &old,
        &[old.resources[0].id.clone()],
        Arc::new(AtomicBool::new(false)),
        None,
    );
    assert!(!r.resources[0].in_scope);
    assert!(!r.resources[0].measurement.complete);
    assert_ne!(r.scope, old.scope);
}

#[test]
fn gradle_projectdir_remap_links_external_modules_to_the_logical_project() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "root/settings.gradle.kts",
        "include(\":app\")\nproject(\":app\").projectDir = file(\"../external-app\")\n",
    );
    write(d.path(), "external-app/build.gradle.kts", "// fixture");
    let r = scan(d.path());
    let child = r
        .projects
        .iter()
        .find(|p| p.path.ends_with("external-app"))
        .unwrap();
    assert!(child.workspace.is_some());
    assert_eq!(r.analysis.groups.len(), 1);
    assert!(
        r.analysis
            .edges
            .iter()
            .any(|e| e.to == child.id && e.kind == "Путь модуля Gradle")
    );
}

#[test]
fn idle_daemon_with_a_project_path_is_unknown_activity_not_confirmed_build() {
    let (_d, mut r) = assessment_fixture();
    r.analysis.audits[0].activity.push(BuildActivity {
        pid: 77,
        tool: "java".into(),
        exact_path: true,
        active_build: false,
        ..Default::default()
    });
    let parts = insights::selected_classes(&r.resources[0]);
    assert_eq!(
        readiness::evaluate(&r, &r.resources[0], &Settings::default(), Some(&parts)).level,
        Readiness::Review
    );
}

#[test]
fn shared_cache_activity_is_linked_through_an_evidenced_consumer() {
    let (_d, mut report) = assessment_fixture();
    let owner = report.projects[0].id.clone();
    let project_path = report.projects[0].path.clone();
    let mut resource = report.resources[0].clone();
    resource.owners.clear();
    resource.potential_consumers = vec![owner];
    resource.path = PathBuf::from(if cfg!(windows) {
        r"C:\other-store"
    } else {
        "/other-store"
    });
    report.analysis.processes.processes = vec![BuildActivity {
        pid: 91,
        tool: "cargo".into(),
        paths: vec![project_path],
        exact_path: true,
        active_build: true,
    }];
    assert_eq!(readiness::associated_activity(&report, &resource).len(), 1);
    resource.potential_consumers.clear();
    assert!(readiness::associated_activity(&report, &resource).is_empty());
}
