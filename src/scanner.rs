use crate::{
    catalog,
    model::*,
    platform::{self, FileIdentity},
};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::SyncSender,
    },
    time::{Instant, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub enum ScanEvent {
    Project(Project),
    Resources(Vec<Resource>),
    Resource(Resource),
    Progress {
        phase: &'static str,
        current: PathBuf,
        files: u64,
    },
    Finished(ScanReport),
    Failed(String),
}

fn emit(sender: Option<&SyncSender<ScanEvent>>, event: ScanEvent) {
    if let Some(sender) = sender {
        if matches!(event, ScanEvent::Progress { .. }) {
            let _ = sender.try_send(event);
        } else {
            let _ = sender.send(event);
        }
    }
}

pub(crate) fn read_small(path: &Path) -> Option<String> {
    let metadata = platform::plain_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let file = options.open(path).ok()?;
    if platform::is_redirected(&file.metadata().ok()?) {
        return None;
    }
    let mut text = String::new();
    file.take(16 * 1024 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > 16 * 1024 * 1024 {
        None
    } else {
        Some(text)
    }
}

fn modified(metadata: &fs::Metadata) -> Option<i64> {
    metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn join_normalized(base: &Path, value: &str) -> PathBuf {
    let path = base.join(value);
    if platform::plain_metadata(&path).is_ok() {
        platform::normalized(&path)
    } else {
        path
    }
}

fn git_metadata(path: &Path) -> (Option<PathBuf>, Option<String>, Option<i64>) {
    let dotgit = path.join(".git");
    let gitdir = if platform::plain_metadata(&dotgit).is_ok_and(|m| m.is_dir()) {
        dotgit
    } else if let Some(text) = read_small(&dotgit) {
        match text.trim().strip_prefix("gitdir:") {
            Some(value) => join_normalized(path, value.trim()),
            None => return (None, None, None),
        }
    } else {
        return (None, None, None);
    };
    let common = read_small(&gitdir.join("commondir"))
        .map(|v| join_normalized(&gitdir, v.trim()))
        .unwrap_or_else(|| platform::normalized(&gitdir));
    let branch = read_small(&gitdir.join("HEAD")).map(|v| {
        v.trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_string)
            .unwrap_or_else(|| "detached HEAD".into())
    });
    // Like purgeit, HEAD reflog metadata is an activity signal, never last-commit proof.
    let activity = platform::plain_metadata(&gitdir.join("logs/HEAD"))
        .ok()
        .and_then(|m| modified(&m));
    (Some(common), branch, activity)
}

fn cargo_paths(value: &toml::Value, base: &Path, paths: &mut Vec<PathBuf>) {
    if let Some(table) = value.as_table() {
        for (key, value) in table {
            if matches!(
                key.as_str(),
                "dependencies" | "dev-dependencies" | "build-dependencies"
            ) {
                if let Some(dependencies) = value.as_table() {
                    for dependency in dependencies.values() {
                        if let Some(path) = dependency.get("path").and_then(toml::Value::as_str) {
                            paths.push(join_normalized(base, path));
                        }
                    }
                }
            } else if key == "target"
                && let Some(targets) = value.as_table()
            {
                for target in targets.values() {
                    cargo_paths(target, base, paths);
                }
            }
        }
    }
}

fn detect_project(path: &Path, entries: &[String]) -> Option<Project> {
    let has = |marker: &str| entries.iter().any(|e| e == marker);
    let mut ecosystems = vec![];
    let mut markers = vec![];
    for (ecosystem, names) in [
        ("Rust", &["Cargo.toml"][..]),
        ("Node.js", &["package.json"][..]),
        (
            "Python",
            &[
                "pyproject.toml",
                "requirements.txt",
                "setup.py",
                "setup.cfg",
                "Pipfile",
            ][..],
        ),
        (
            "Gradle",
            &[
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
            ][..],
        ),
    ] {
        let found: Vec<String> = names
            .iter()
            .filter(|name| has(name))
            .map(|name| name.to_string())
            .collect();
        if !found.is_empty() {
            ecosystems.push(ecosystem.to_string());
            markers.extend(found);
        }
    }
    if ecosystems.is_empty() && !has(".git") {
        return None;
    }
    if ecosystems.is_empty() {
        ecosystems.push("Git".into());
    }
    let mut name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .to_string();
    let mut dependencies = vec![];
    let mut workspace_patterns = vec![];
    let mut notices = vec![];
    if has("Cargo.toml") {
        match read_small(&path.join("Cargo.toml")).and_then(|v| v.parse::<toml::Value>().ok()) {
            Some(value) => {
                if let Some(package) = value.get("package").and_then(|v| v.get("name")).and_then(toml::Value::as_str) { name = package.into(); }
                cargo_paths(&value, path, &mut dependencies);
                if let Some(members) = value.get("workspace").and_then(|v| v.get("members")).and_then(toml::Value::as_array) {
                    workspace_patterns.extend(members.iter().filter_map(toml::Value::as_str).map(str::to_string));
                }
                if let Some(excludes) = value.get("workspace").and_then(|v| v.get("exclude")).and_then(toml::Value::as_array) {
                    workspace_patterns.extend(excludes.iter().filter_map(toml::Value::as_str).map(|s| format!("!{s}")));
                }
            }
            None => notices.push("Cargo.toml недоступен или не разобран; тип установлен по маркеру, настройки неизвестны".into()),
        }
    }
    if has("package.json") {
        match read_small(&path.join("package.json"))
            .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
        {
            Some(value) => {
                if let Some(package) = value.get("name").and_then(serde_json::Value::as_str) {
                    name = package.into();
                }
                if let Some(members) = value.get("workspaces").and_then(|v| {
                    v.as_array()
                        .or_else(|| v.get("packages").and_then(serde_json::Value::as_array))
                }) {
                    workspace_patterns.extend(
                        members
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_string),
                    );
                }
                for section in ["dependencies", "devDependencies", "optionalDependencies"] {
                    if let Some(deps) = value.get(section).and_then(serde_json::Value::as_object) {
                        for val in deps.values().filter_map(serde_json::Value::as_str) {
                            if let Some(relative) = val
                                .strip_prefix("file:")
                                .or_else(|| val.strip_prefix("link:"))
                            {
                                dependencies.push(join_normalized(path, relative));
                            }
                        }
                    }
                }
            }
            None => notices
                .push("package.json недоступен или не разобран; зависимости неизвестны".into()),
        }
    }
    if ecosystems.iter().any(|e| e == "Gradle") {
        notices.push("Gradle scripts не выполняются: нестандартные пути outputs и динамические зависимости не определены".into());
        for filename in ["settings.gradle", "settings.gradle.kts"] {
            if let Some(text) = read_small(&path.join(filename)) {
                for line in text
                    .lines()
                    .map(str::trim)
                    .filter(|l| l.starts_with("include(") || l.starts_with("include "))
                {
                    for (i, part) in line.split(['\'', '"']).enumerate() {
                        if i % 2 == 1 && part.starts_with(':') {
                            workspace_patterns.push(part.trim_start_matches(':').replace(':', "/"));
                        }
                    }
                }
            }
        }
    }
    let (git_common_dir, branch, git_activity) = git_metadata(path);
    let mut project = Project {
        id: platform::stable_id(path),
        name,
        path: path.into(),
        ecosystems,
        markers,
        git_common_dir,
        branch,
        git_activity,
        workspace: None,
        workspace_patterns,
        dependencies,
        source: Measurement::default(),
        notices,
    };
    crate::analysis::prepare(&mut project);
    Some(project)
}

fn cargo_output(project: &Project) -> (PathBuf, String) {
    if let Some(path) = std::env::var_os("CARGO_TARGET_DIR").filter(|p| Path::new(p).is_absolute())
    {
        return (
            PathBuf::from(path),
            "CARGO_TARGET_DIR текущего процесса; окружение прошлых сборок неизвестно".into(),
        );
    }
    // Cargo resolves paths in .cargo/config.toml relative to the parent of .cargo.
    for ancestor in project.path.ancestors() {
        for name in ["config", "config.toml"] {
            if let Some(value) = read_small(&ancestor.join(".cargo").join(name))
                .and_then(|v| v.parse::<toml::Value>().ok())
                && let Some(path) = value
                    .get("build")
                    .and_then(|v| v.get("target-dir"))
                    .and_then(toml::Value::as_str)
            {
                return (
                    join_normalized(ancestor, path),
                    format!(
                        "build.target-dir из {}",
                        ancestor.join(".cargo").join(name).display()
                    ),
                );
            }
        }
    }
    (
        project.path.join("target"),
        "Cargo.toml рядом с target; шаблон CleanSys proj-rust / Kondo".into(),
    )
}

fn add_resource(resources: &mut Vec<Resource>, resource: Resource) {
    if let Some(existing) = resources.iter_mut().find(|r| r.id == resource.id) {
        for owner in resource.owners {
            if !existing.owners.contains(&owner) {
                existing.owners.push(owner);
            }
        }
        for consumer in resource.potential_consumers {
            if !existing.potential_consumers.contains(&consumer) {
                existing.potential_consumers.push(consumer);
            }
        }
    } else {
        resources.push(resource);
    }
}

fn in_scope(path: &Path, roots: &[PathBuf], caches: &[PathBuf], excluded: &[PathBuf]) -> bool {
    !excluded.iter().any(|p| path.starts_with(p))
        && roots.iter().chain(caches).any(|p| path.starts_with(p))
}

fn resources_for_project(
    project: &Project,
    rust_workspace: Option<&Path>,
    report: &mut ScanReport,
    roots: &[PathBuf],
    caches: &[PathBuf],
    excluded: &[PathBuf],
) {
    for rule in catalog::ARTIFACTS
        .iter()
        .filter(|r| project.ecosystems.iter().any(|e| e == r.ecosystem))
    {
        let (mut raw, mut evidence) = if rule.ecosystem == "Rust" {
            cargo_output(project)
        } else {
            (
                project.path.join(rule.name),
                format!(
                    "Маркеры {} рядом с {}; правило upstream адаптировано для инвентаризации",
                    project.markers.join(", "),
                    rule.name
                ),
            )
        };
        if rule.ecosystem == "Rust"
            && raw == project.path.join("target")
            && let Some(workspace) = rust_workspace
        {
            raw = workspace.join("target");
            evidence = "Общий output объявленного Cargo workspace; один физический ресурс для нескольких пакетов".into();
        }
        if rule.ecosystem == "Gradle"
            && rule.name == "build"
            && let Some((custom, why)) = crate::analysis::output_override(project)
        {
            raw = custom;
            evidence = why;
        }
        if raw.symlink_metadata().is_err() {
            continue;
        }
        if let Some(marker) = rule.inside_marker
            && !platform::plain_metadata(&raw.join(marker)).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let resolved = platform::resolve_directory(&raw);
        let plain = resolved.is_ok();
        let path = resolved.unwrap_or_else(|_| raw.clone());
        if raw != path && fs::symlink_metadata(&raw).is_ok_and(|m| platform::is_redirected(&m)) {
            report.analysis.edges.push(Relation {
                from: project.id.clone(),
                to: platform::stable_id(&path),
                kind: "Путь сборки через ссылку".into(),
                evidence: format!("{} → {}", raw.display(), path.display()),
                source: raw.clone(),
                ..Default::default()
            });
        }
        let allowed = plain && in_scope(&path, roots, caches, excluded);
        add_resource(
            &mut report.resources,
            Resource {
                id: if plain {
                    platform::stable_id(&path)
                } else {
                    format!("path:{}", path.display())
                },
                name: rule.name.into(),
                ecosystem: rule.ecosystem.into(),
                path,
                kind: rule.kind,
                owners: vec![project.id.clone()],
                potential_consumers: vec![],
                protection_scope: vec![],
                evidence: if allowed {
                    evidence
                } else {
                    format!(
                        "{evidence}. Не измеряется: ссылка, исключение или путь вне разрешённой области"
                    )
                },
                source_url: rule.source.into(),
                in_scope: allowed,
                measurement: Measurement::default(),
            },
        );
    }
}

fn relate_projects(projects: &mut [Project]) {
    for index in 0..projects.len() {
        let parent = projects
            .iter()
            .filter(|parent| {
                parent.path != projects[index].path
                    && projects[index].path.starts_with(&parent.path)
            })
            .filter(|parent| {
                let relative = projects[index]
                    .path
                    .strip_prefix(&parent.path)
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .replace('\\', "/");
                let include = parent
                    .workspace_patterns
                    .iter()
                    .filter(|p| !p.starts_with('!'))
                    .any(|p| {
                        glob::Pattern::new(p.trim_end_matches('/')).is_ok_and(|g| {
                            g.matches_with(
                                &relative,
                                glob::MatchOptions {
                                    case_sensitive: true,
                                    require_literal_separator: true,
                                    require_literal_leading_dot: false,
                                },
                            )
                        })
                    });
                let exclude = parent
                    .workspace_patterns
                    .iter()
                    .filter_map(|p| p.strip_prefix('!'))
                    .any(|p| {
                        glob::Pattern::new(p).is_ok_and(|g| {
                            g.matches_with(
                                &relative,
                                glob::MatchOptions {
                                    case_sensitive: true,
                                    require_literal_separator: true,
                                    require_literal_leading_dot: false,
                                },
                            )
                        })
                    });
                include && !exclude
            })
            .max_by_key(|p| p.path.components().count())
            .map(|p| p.id.clone());
        projects[index].workspace = parent;
    }
}

enum Job {
    Source(usize),
    Resource(usize),
}
enum JobResult {
    Source(usize, Measurement),
    Resource(usize, Measurement),
}

struct Metrics {
    files: AtomicU64,
    unique_bytes: AtomicU64,
    unknown: AtomicU64,
    identities: Mutex<HashSet<FileIdentity>>,
}

fn measure(
    path: &Path,
    source: bool,
    excluded: &[PathBuf],
    boundaries: &HashSet<PathBuf>,
    cancel: &AtomicBool,
    metrics: &Metrics,
    sender: Option<&SyncSender<ScanEvent>>,
) -> Measurement {
    let mut result = Measurement {
        complete: true,
        measured: true,
        measured_at: now(),
        ..Default::default()
    };
    if platform::plain_metadata(path).is_err() {
        result.complete = false;
        result.errors = 1;
        return result;
    }
    let mut walker = walkdir::WalkDir::new(path).follow_links(false).into_iter();
    let mut last_update = Instant::now();
    while let Some(entry) = walker.next() {
        if cancel.load(Ordering::Relaxed) {
            result.complete = false;
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                result.errors += 1;
                result.complete = false;
                continue;
            }
        };
        let current = entry.path().to_path_buf();
        if excluded.iter().any(|p| current.starts_with(p))
            || (current != path && boundaries.contains(&current))
            || (source
                && current != path
                && current
                    .file_name()
                    .is_some_and(|n| catalog::skip_discovery(&n.to_string_lossy())))
        {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        let metadata = match fs::symlink_metadata(&current) {
            Ok(m) => m,
            Err(_) => {
                result.errors += 1;
                result.complete = false;
                continue;
            }
        };
        if platform::is_redirected(&metadata) || platform::is_placeholder(&metadata) {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            if result.issues.len() < 100 {
                result.issues.push(Coverage { path: current.clone(), reason: "Ссылка / облачный placeholder внутри измеряемого дерева: размер цели не включён".into(), incomplete: true });
            }
            if !source
                && !platform::is_placeholder(&metadata)
                && result.links.len() < 100
                && let Ok(target) = platform::resolve_directory(&current)
            {
                result.links.push(Relation {
                    from: platform::stable_id(path),
                    to: platform::stable_id(&target),
                    kind: "Ссылка внутри ресурса".into(),
                    evidence: target.display().to_string(),
                    source: current.clone(),
                    ..Default::default()
                });
            }
            result.skipped += 1;
            result.complete = false;
            continue;
        }
        if metadata.is_file() {
            result.logical_bytes = result.logical_bytes.saturating_add(metadata.len());
            result.files += 1;
            metrics.files.fetch_add(1, Ordering::Relaxed);
            result.last_modified = result.last_modified.max(modified(&metadata));
            if !source {
                crate::analysis::add_part(
                    &mut result.parts,
                    current.strip_prefix(path).unwrap_or(&current),
                    metadata.len(),
                );
                if let Some(identity) = platform::identity(&current) {
                    if metrics
                        .identities
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(identity)
                    {
                        metrics
                            .unique_bytes
                            .fetch_add(metadata.len(), Ordering::Relaxed);
                    }
                } else {
                    metrics
                        .unique_bytes
                        .fetch_add(metadata.len(), Ordering::Relaxed);
                    metrics.unknown.fetch_add(1, Ordering::Relaxed);
                }
                if result.review_paths.len() < 8
                    && current
                        .file_name()
                        .is_some_and(|n| catalog::review_name(&n.to_string_lossy()))
                {
                    result
                        .review_paths
                        .push(current.strip_prefix(path).unwrap_or(&current).into());
                }
            }
        }
        if last_update.elapsed().as_millis() >= 250 {
            emit(
                sender,
                ScanEvent::Progress {
                    phase: "Измерение",
                    current,
                    files: metrics.files.load(Ordering::Relaxed),
                },
            );
            last_update = Instant::now();
        }
    }
    result
}

fn effective_settings(settings: &Settings) -> Settings {
    let mut effective = settings.clone();
    for cache in catalog::available_caches() {
        if !effective.caches.iter().any(|c| c.path == cache.path) {
            effective.caches.push(cache);
        }
    }
    for cache in &mut effective.caches {
        if settings.roots.iter().any(|r| cache.path.starts_with(r)) {
            cache.enabled = true;
        }
    }
    effective
}

pub fn scope_signature(settings: &Settings) -> String {
    let settings = effective_settings(settings);
    let mut roots = vec![];
    for p in &settings.roots {
        if platform::local_path(p) && platform::plain_metadata(p).is_ok_and(|m| m.is_dir()) {
            let p = platform::normalized(p);
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    let caches: Vec<_> = settings
        .caches
        .iter()
        .filter(|c| c.enabled)
        .map(|c| platform::normalized(&c.path))
        .collect();
    let excluded: Vec<_> = settings
        .excluded
        .iter()
        .map(|p| platform::normalized(p))
        .collect();
    serde_json::to_string(&(roots, caches, excluded, 5u32)).unwrap_or_default()
}

pub fn scan(
    settings: &Settings,
    cancel: Arc<AtomicBool>,
    sender: Option<&SyncSender<ScanEvent>>,
) -> ScanReport {
    let started = Instant::now();
    let mut report = ScanReport::default();
    if let Err(error) = settings.validate() {
        report.warnings.push(error);
        report.finished = now();
        return report;
    }
    let effective = effective_settings(settings);
    let settings = &effective;
    let mut roots = vec![];
    let mut queue = VecDeque::new();
    let excluded: Vec<PathBuf> = settings
        .excluded
        .iter()
        .map(|p| platform::normalized(p))
        .collect();
    for root in &settings.roots {
        if !platform::local_path(root) {
            report.warnings.push(format!(
                "{}: сетевой/неподдержанный путь пропущен",
                root.display()
            ));
            continue;
        }
        match platform::plain_metadata(root) {
            Ok(metadata) if metadata.is_dir() => {
                let root = platform::normalized(root);
                if !roots.contains(&root) {
                    roots.push(root.clone());
                    queue.push_back((root, 0));
                }
            }
            _ => report.warnings.push(format!(
                "{}: папка недоступна, ссылка или placeholder",
                root.display()
            )),
        }
    }
    let caches: Vec<PathBuf> = settings
        .caches
        .iter()
        .filter(|c| c.enabled)
        .map(|c| platform::normalized(&c.path))
        .collect();
    report.scope = serde_json::to_string(&(roots.clone(), caches.clone(), excluded.clone(), 5u32))
        .unwrap_or_default();
    let mut discovered_caches = vec![];
    let mut output_boundaries = HashSet::new();
    let mut project_by_path = std::collections::HashMap::new();
    let mut seen = HashSet::new();
    let mut last_progress = Instant::now();
    while let Some((root, _)) = queue.pop_front() {
        let mut walker = walkdir::WalkDir::new(&root).follow_links(false).into_iter();
        while let Some(entry) = walker.next() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    let p = e.path().unwrap_or(&root);
                    report.record_coverage(p, &format!("Нет доступа: {e}"), true);
                    continue;
                }
            };
            if entry.file_type().is_file() {
                continue;
            }
            let path = entry.path().to_path_buf();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    report.record_coverage(&path, &e.to_string(), true);
                    continue;
                }
            };
            if !metadata.is_dir() && !platform::is_redirected(&metadata) {
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if excluded.iter().any(|p| path.starts_with(p)) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.record_coverage(&path, "Исключение пользователя", false);
                continue;
            }
            if platform::is_placeholder(&metadata) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.record_coverage(
                    &path,
                    "Облачный placeholder: содержимое не загружалось",
                    true,
                );
                continue;
            }
            if platform::is_redirected(&metadata) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                match platform::resolve_directory(&path) {
                    Ok(target) if in_scope(&target, &roots, &caches, &excluded) => {
                        report.record_coverage(
                            &path,
                            &format!("Ссылка → {}; цель проверяется один раз", target.display()),
                            false,
                        );
                        report.analysis.edges.push(Relation {
                            from: format!("path:{}", path.display()),
                            to: platform::stable_id(&target),
                            kind: "Ссылка файловой системы".into(),
                            evidence: target.display().to_string(),
                            source: path,
                            ..Default::default()
                        });
                        queue.push_back((target, 0));
                    }
                    Ok(target) => report.record_coverage(
                        &path,
                        &format!("Цель вне выбранной области: {}", target.display()),
                        true,
                    ),
                    Err(e) => {
                        report.record_coverage(&path, &format!("Ссылка не разрешена: {e}"), true)
                    }
                }
                continue;
            }
            let Some(id) = platform::identity(&path) else {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.record_coverage(
                    &path,
                    "Нет физического ID: пропуск для предотвращения циклов",
                    true,
                );
                continue;
            };
            if !seen.insert(id) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.analysis.repeated += 1;
                continue;
            }
            report.analysis.directories += 1;
            if path != root
                && (matches!(
                    name.as_ref(),
                    ".git"
                        | ".svn"
                        | ".hg"
                        | ".idea"
                        | ".vs"
                        | "$Recycle.Bin"
                        | "System Volume Information"
                ) || crate::analysis::private_tree(&path))
            {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.record_coverage(
                    &path,
                    "Служебное/пользовательское состояние: исключено из поиска проектов",
                    false,
                );
                continue;
            }
            if let Some(cache) = catalog::discover_cache(&path) {
                discovered_caches.push(cache);
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.record_coverage(
                    &path,
                    "Распознано хранилище инструмента: измеряется отдельно",
                    false,
                );
                continue;
            }
            if output_boundaries.contains(&path) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            }
            if caches.contains(&path) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                report.record_coverage(&path, "Кэш измеряется отдельно", false);
                continue;
            }
            let markers: Vec<String> = match fs::read_dir(&path) {
                Ok(entries) => entries
                    .filter_map(Result::ok)
                    .filter_map(|e| {
                        let name = e.file_name();
                        let name = name.to_string_lossy();
                        matches!(
                            name.as_ref(),
                            "Cargo.toml"
                                | "package.json"
                                | "pyproject.toml"
                                | "requirements.txt"
                                | "setup.py"
                                | "setup.cfg"
                                | "Pipfile"
                                | "build.gradle"
                                | "build.gradle.kts"
                                | "settings.gradle"
                                | "settings.gradle.kts"
                                | ".git"
                                | "pnpm-workspace.yaml"
                        )
                        .then(|| name.to_string())
                    })
                    .collect(),
                Err(e) => {
                    if entry.file_type().is_dir() {
                        walker.skip_current_dir();
                    }
                    report.record_coverage(&path, &format!("Нет доступа: {e}"), true);
                    continue;
                }
            };
            if let Some(project) = detect_project(&path, &markers) {
                if project.ecosystems.iter().any(|e| e == "Rust") {
                    output_boundaries.insert(platform::normalized(&cargo_output(&project).0));
                }
                if let Some((output, _)) = crate::analysis::output_override(&project) {
                    output_boundaries.insert(platform::normalized(&output));
                }
                project_by_path.insert(project.path.clone(), report.projects.len());
                emit(sender, ScanEvent::Project(project.clone()));
                report.projects.push(project);
            }
            let parent = path
                .ancestors()
                .skip(1)
                .find_map(|p| project_by_path.get(p).map(|i| &report.projects[*i]));
            let rule = catalog::ARTIFACTS.iter().find(|r| {
                r.name == name
                    && parent.is_some_and(|p| p.ecosystems.iter().any(|e| e == r.ecosystem))
                    && r.inside_marker.is_none_or(|m| path.join(m).is_file())
            });
            let orphan = name == "node_modules"
                || path.join("pyvenv.cfg").is_file()
                || (name == "target" && path.join(".rustc_info.json").is_file());
            if orphan
                && (rule.is_none()
                    || !parent.is_some_and(|p| path.parent() == Some(p.path.as_path())))
            {
                add_resource(&mut report.resources, Resource { id: platform::stable_id(&path), path: path.clone(), name: name.to_string(), ecosystem: "Не определена".into(), kind: ResourceKind::Unverified, owners: vec![], potential_consumers: vec![], protection_scope: vec![], evidence: "Характерная структура хранилища; проект-владелец не установлен. Требуется ручная связь.".into(), source_url: catalog::KONDO.into(), in_scope: true, measurement: Measurement::default() });
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
            } else if let Some(rule) = rule {
                if rule.name == "__pycache__" {
                    let owner = parent.unwrap().id.clone();
                    add_resource(
                        &mut report.resources,
                        Resource {
                            id: platform::stable_id(&path),
                            path: path.clone(),
                            name: rule.name.into(),
                            ecosystem: rule.ecosystem.into(),
                            kind: rule.kind,
                            owners: vec![owner],
                            potential_consumers: vec![],
                            protection_scope: vec![],
                            evidence: "Python bytecode под ближайшим проектом; purgeit pythonRules"
                                .into(),
                            source_url: rule.source.into(),
                            in_scope: true,
                            measurement: Measurement::default(),
                        },
                    );
                    if entry.file_type().is_dir() {
                        walker.skip_current_dir();
                    }
                } else if parent.is_some_and(|p| path.parent() == Some(p.path.as_path()))
                    && entry.file_type().is_dir()
                {
                    walker.skip_current_dir();
                }
            }
            if last_progress.elapsed().as_millis() >= 200 {
                emit(
                    sender,
                    ScanEvent::Progress {
                        phase: "Полный поиск проектов",
                        current: path,
                        files: report.analysis.directories,
                    },
                );
                last_progress = Instant::now();
            }
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
    }
    relate_projects(&mut report.projects);
    crate::project_context::resolve_members(&mut report.projects);
    // A Cargo workspace's members use the workspace output unless an explicit config overrides it.
    for project in report.projects.clone() {
        let workspace = project
            .workspace
            .as_ref()
            .and_then(|id| report.projects.iter().find(|p| &p.id == id))
            .filter(|p| p.ecosystems.iter().any(|e| e == "Rust"))
            .map(|p| p.path.clone());
        resources_for_project(
            &project,
            workspace.as_deref(),
            &mut report,
            &roots,
            &caches,
            &excluded,
        );
    }
    for cache in settings
        .caches
        .iter()
        .filter(|c| c.enabled)
        .chain(discovered_caches.iter())
    {
        if !platform::local_path(&cache.path) {
            warn(
                &mut report,
                format!("{}: неподдержанный источник кэша", cache.path.display()),
            );
            continue;
        }
        let plain = platform::plain_metadata(&cache.path).is_ok_and(|m| m.is_dir());
        let path = if plain {
            platform::normalized(&cache.path)
        } else {
            cache.path.clone()
        };
        let allowed = plain && in_scope(&path, &roots, &caches, &excluded);
        if !allowed {
            warn(
                &mut report,
                format!(
                    "{}: кэш недоступен, исключён или перенаправлен",
                    cache.path.display()
                ),
            );
        }
        add_resource(
            &mut report.resources,
            Resource {
                id: if plain {
                    platform::stable_id(&path)
                } else {
                    format!("path:{}", path.display())
                },
                path,
                name: cache.name.clone(),
                ecosystem: cache.ecosystem.clone(),
                kind: if cache.verified_role {
                    ResourceKind::SharedCache
                } else {
                    ResourceKind::Unverified
                },
                owners: vec![],
                potential_consumers: vec![],
                protection_scope: vec![],
                evidence: cache.explanation.clone(),
                source_url: cache.source_url.clone(),
                in_scope: allowed,
                measurement: Measurement::default(),
            },
        );
    }
    // Nested bytecode caches are associated with the nearest recognized Python project.
    // Discovery intentionally prunes their contents; measuring happens in the worker pool.
    for project in &report.projects {
        emit(sender, ScanEvent::Project(project.clone()));
    }
    for resource in &mut report.resources {
        resource.protection_scope = report
            .projects
            .iter()
            .filter(|project| resource.path.starts_with(&project.path))
            .map(|project| project.id.clone())
            .collect();
    }
    emit(sender, ScanEvent::Resources(report.resources.clone()));
    let mut jobs = vec![];
    for i in 0..report.projects.len() {
        jobs.push(Job::Source(i));
    }
    for (i, resource) in report.resources.iter().enumerate() {
        if resource.in_scope {
            jobs.push(Job::Resource(i));
        }
    }
    let boundaries: HashSet<PathBuf> = report
        .projects
        .iter()
        .map(|p| p.path.clone())
        .chain(report.resources.iter().map(|r| r.path.clone()))
        .collect();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(vec![]);
    let metrics = Metrics {
        files: AtomicU64::new(0),
        unique_bytes: AtomicU64::new(0),
        unknown: AtomicU64::new(0),
        identities: Mutex::new(HashSet::new()),
    };
    std::thread::scope(|scope| {
        for _ in 0..settings.workers {
            let report = &report;
            let jobs = &jobs;
            let results = &results;
            let metrics = &metrics;
            let next = &next;
            let cancel = &cancel;
            let excluded = &excluded;
            let boundaries = &boundaries;
            scope.spawn(move || {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else {
                        break;
                    };
                    let (path, source) = match job {
                        Job::Source(i) => (&report.projects[*i].path, true),
                        Job::Resource(i) => (&report.resources[*i].path, false),
                    };
                    emit(
                        sender,
                        ScanEvent::Progress {
                            phase: "Измерение",
                            current: path.clone(),
                            files: metrics.files.load(Ordering::Relaxed),
                        },
                    );
                    let measurement =
                        measure(path, source, excluded, boundaries, cancel, metrics, sender);
                    let result = match job {
                        Job::Source(i) => {
                            let mut project = report.projects[*i].clone();
                            project.source = measurement.clone();
                            emit(sender, ScanEvent::Project(project));
                            JobResult::Source(*i, measurement)
                        }
                        Job::Resource(i) => {
                            let mut resource = report.resources[*i].clone();
                            resource.measurement = measurement.clone();
                            emit(sender, ScanEvent::Resource(resource));
                            JobResult::Resource(*i, measurement)
                        }
                    };
                    results
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(result);
                }
            });
        }
    });
    for result in results.into_inner().unwrap_or_else(|e| e.into_inner()) {
        match result {
            JobResult::Source(i, value) => report.projects[i].source = value,
            JobResult::Resource(i, value) => report.resources[i].measurement = value,
        }
    }
    emit(
        sender,
        ScanEvent::Progress {
            phase: "Связи, lockfile и Git",
            current: PathBuf::new(),
            files: metrics.files.load(Ordering::Relaxed),
        },
    );
    crate::analysis::enrich(&mut report, settings, &cancel);
    emit(
        sender,
        ScanEvent::Progress {
            phase: "Git-файлы, зависимости и процессы",
            current: PathBuf::new(),
            files: metrics.files.load(Ordering::Relaxed),
        },
    );
    crate::readiness::audit_with_progress(&mut report, &cancel, |path, phase| {
        emit(
            sender,
            ScanEvent::Progress {
                phase,
                current: path.into(),
                files: metrics.files.load(Ordering::Relaxed),
            },
        );
    });
    report.visited_files = metrics.files.load(Ordering::Relaxed);
    report.unique_resource_bytes = metrics.unique_bytes.load(Ordering::Relaxed);
    report.identity_unknown = metrics.unknown.load(Ordering::Relaxed);
    report.cancelled = cancel.load(Ordering::Relaxed);
    report.finished = now();
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

pub fn refresh_resources(
    settings: &Settings,
    previous: &ScanReport,
    ids: &[String],
    cancel: Arc<AtomicBool>,
    sender: Option<&SyncSender<ScanEvent>>,
) -> ScanReport {
    let started = Instant::now();
    let effective = effective_settings(settings);
    let settings = &effective;
    let mut report = previous.clone();
    report.scope = scope_signature(settings);
    report.started = now();
    report.finished = 0;
    report.cancelled = false;
    report.refreshed_resources = ids.to_vec();
    let boundaries: HashSet<PathBuf> = report
        .projects
        .iter()
        .map(|p| p.path.clone())
        .chain(report.resources.iter().map(|r| r.path.clone()))
        .collect();
    let excluded: Vec<_> = settings
        .excluded
        .iter()
        .map(|p| platform::normalized(p))
        .collect();
    let metrics = Metrics {
        files: AtomicU64::new(0),
        unique_bytes: AtomicU64::new(0),
        unknown: AtomicU64::new(0),
        identities: Mutex::new(HashSet::new()),
    };
    for resource in report.resources.iter_mut().filter(|r| ids.contains(&r.id)) {
        let allowed = settings
            .roots
            .iter()
            .chain(
                settings
                    .caches
                    .iter()
                    .filter(|c| c.enabled)
                    .map(|c| &c.path),
            )
            .map(|p| platform::normalized(p))
            .any(|p| resource.path.starts_with(p));
        resource.in_scope = allowed && !excluded.iter().any(|p| resource.path.starts_with(p));
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        resource.measurement =
            if resource.in_scope && platform::stable_id(&resource.path) == resource.id {
                measure(
                    &resource.path,
                    false,
                    &excluded,
                    &boundaries,
                    &cancel,
                    &metrics,
                    sender,
                )
            } else {
                Measurement {
                    errors: 1,
                    measured: true,
                    measured_at: now(),
                    ..Default::default()
                }
            };
        emit(sender, ScanEvent::Resource(resource.clone()));
    }
    // The global unique total would require enumerating every resource again.
    report.warnings.retain(|w| !w.starts_with("Быстрый замер:"));
    report.warnings.push("Быстрый замер: обновлены только выбранные ресурсы; общий уникальный итог и граф относятся к последнему полному проходу".into());
    crate::readiness::audit_with_progress(&mut report, &cancel, |path, phase| {
        emit(
            sender,
            ScanEvent::Progress {
                phase,
                current: path.into(),
                files: metrics.files.load(Ordering::Relaxed),
            },
        );
    });
    report.cancelled = cancel.load(Ordering::Relaxed);
    report.finished = now();
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

fn warn(report: &mut ScanReport, message: String) {
    if report.warnings.len() < 200 {
        report.warnings.push(message);
    }
}
