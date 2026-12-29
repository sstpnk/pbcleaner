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

fn read_small(path: &Path) -> Option<String> {
    let metadata = platform::plain_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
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
    file.take(1024 * 1024 + 1).read_to_string(&mut text).ok()?;
    if text.len() > 1024 * 1024 {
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
            } else if key == "workspace" {
                cargo_paths(value, base, paths);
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
    Some(Project {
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
    })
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
        if raw.symlink_metadata().is_err() {
            continue;
        }
        if let Some(marker) = rule.inside_marker
            && !platform::plain_metadata(&raw.join(marker)).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let plain = platform::plain_metadata(&raw).is_ok_and(|m| m.is_dir());
        let path = if plain {
            platform::normalized(&raw)
        } else {
            raw.clone()
        };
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
    boundaries: &[PathBuf],
    cancel: &AtomicBool,
    metrics: &Metrics,
    sender: Option<&SyncSender<ScanEvent>>,
) -> Measurement {
    let mut result = Measurement {
        complete: true,
        measured: true,
        ..Default::default()
    };
    if platform::plain_metadata(path).is_err() {
        result.complete = false;
        result.errors = 1;
        return result;
    }
    let mut stack = vec![(path.to_path_buf(), 0usize)];
    let mut last_update = Instant::now();
    while let Some((current, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            result.complete = false;
            break;
        }
        if excluded.iter().any(|p| current.starts_with(p))
            || (current != path && boundaries.contains(&current))
        {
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
        } else if metadata.is_dir() {
            if source && depth > 64 {
                result.skipped += 1;
                result.complete = false;
                continue;
            }
            if source
                && current != path
                && current
                    .file_name()
                    .is_some_and(|name| catalog::skip_discovery(&name.to_string_lossy()))
            {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries {
                    match entry {
                        Ok(e) => stack.push((e.path(), depth + 1)),
                        Err(_) => {
                            result.errors += 1;
                            result.complete = false;
                        }
                    }
                }
            } else {
                result.errors += 1;
                result.complete = false;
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
    report.scope = serde_json::to_string(&(
        roots.clone(),
        caches.clone(),
        excluded.clone(),
        settings.max_depth,
        1u32,
    ))
    .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut last_progress = Instant::now();
    while let Some((path, depth)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if excluded.iter().any(|p| path.starts_with(p)) {
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                warn(&mut report, format!("{}: нет доступа", path.display()));
                continue;
            }
        };
        if platform::is_redirected(&metadata) || platform::is_placeholder(&metadata) {
            warn(
                &mut report,
                format!("{}: ссылка/placeholder пропущены", path.display()),
            );
            continue;
        }
        let id = platform::stable_id(&path);
        if !seen.insert(id) {
            continue;
        }
        let listing = match fs::read_dir(&path) {
            Ok(l) => l,
            Err(_) => {
                warn(
                    &mut report,
                    format!("{}: невозможно прочитать папку", path.display()),
                );
                continue;
            }
        };
        let mut children = vec![];
        let mut names = vec![];
        for entry in listing {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            match entry {
                Ok(entry) => {
                    let name = entry.file_name().to_string_lossy().to_string();
                    names.push(name.clone());
                    if entry
                        .file_type()
                        .is_ok_and(|t| t.is_dir() || t.is_symlink())
                        && !catalog::skip_discovery(&name)
                    {
                        children.push(entry.path());
                    }
                }
                Err(_) => warn(
                    &mut report,
                    format!("{}: частичное перечисление", path.display()),
                ),
            }
        }
        if let Some(project) = detect_project(&path, &names) {
            emit(sender, ScanEvent::Project(project.clone()));
            report.projects.push(project);
        }
        let local_project = report.projects.iter().find(|p| p.path == path);
        children.retain(|child| {
            let name = child.file_name().unwrap_or_default().to_string_lossy();
            !local_project.is_some_and(|project| {
                catalog::ARTIFACTS.iter().any(|rule| {
                    rule.name == name
                        && project.ecosystems.iter().any(|e| e == rule.ecosystem)
                        && rule.inside_marker.is_none_or(|m| {
                            platform::plain_metadata(&child.join(m)).is_ok_and(|m| m.is_file())
                        })
                })
            })
        });
        if names.iter().any(|n| n == "__pycache__")
            && let Some(owner) = report
                .projects
                .iter()
                .filter(|p| path.starts_with(&p.path) && p.ecosystems.iter().any(|e| e == "Python"))
                .max_by_key(|p| p.path.components().count())
                .map(|p| p.id.clone())
        {
            let raw = path.join("__pycache__");
            let plain = platform::plain_metadata(&raw).is_ok_and(|m| m.is_dir());
            let actual = if plain {
                platform::normalized(&raw)
            } else {
                raw
            };
            let resource = Resource {
                id: platform::stable_id(&actual),
                name: "__pycache__".into(),
                path: actual.clone(),
                ecosystem: "Python".into(),
                kind: ResourceKind::Bytecode,
                owners: vec![owner],
                potential_consumers: vec![],
                protection_scope: vec![],
                evidence: "Python bytecode под ближайшим проектом Python; purgeit pythonRules"
                    .into(),
                source_url: catalog::PYTHON.into(),
                in_scope: plain && in_scope(&actual, &roots, &caches, &excluded),
                measurement: Measurement::default(),
            };
            add_resource(&mut report.resources, resource);
            children.retain(|p| p.file_name().is_none_or(|n| n != "__pycache__"));
        }
        if depth < settings.max_depth {
            for child in children {
                queue.push_back((child, depth + 1));
            }
        } else if !children.is_empty() {
            warn(
                &mut report,
                format!(
                    "{}: достигнута глубина {}",
                    path.display(),
                    settings.max_depth
                ),
            );
        }
        if last_progress.elapsed().as_millis() >= 200 {
            emit(
                sender,
                ScanEvent::Progress {
                    phase: "Поиск проектов",
                    current: path,
                    files: 0,
                },
            );
            last_progress = Instant::now();
        }
    }
    relate_projects(&mut report.projects);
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
    for cache in settings.caches.iter().filter(|c| c.enabled) {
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
                potential_consumers: report
                    .projects
                    .iter()
                    .filter(|p| p.ecosystems.contains(&cache.ecosystem))
                    .map(|p| p.id.clone())
                    .collect(),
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
    let boundaries: Vec<PathBuf> = report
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
    report.visited_files = metrics.files.load(Ordering::Relaxed);
    report.unique_resource_bytes = metrics.unique_bytes.load(Ordering::Relaxed);
    report.identity_unknown = metrics.unknown.load(Ordering::Relaxed);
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
