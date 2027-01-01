//! Evidence graph and read-only analysis. Rule provenance is retained on every resource.
use crate::{model::*, platform, scanner::read_small};
use base64::Engine;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const INTERMEDIATE: &str = "Промежуточные файлы";
pub const INCREMENTAL: &str = "Инкрементальная сборка";
pub const FINAL: &str = "Готовые артефакты";
pub const SENSITIVE: &str = "Требует сохранения / проверки";
pub const OTHER: &str = "Остальное содержимое";

pub(crate) fn gradle_without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quote = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == q {
                quote = None;
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(next) = chars.next() {
                if next == '\n' {
                    out.push('\n');
                }
                if next == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

pub fn add_part(parts: &mut Vec<ResourcePart>, relative: &Path, size: u64) {
    let text = relative
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let components: Vec<_> = text.split('/').collect();
    let ext = relative
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let class = if crate::catalog::review_name(
        relative
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .as_ref(),
    ) && !matches!(ext.as_str(), "apk" | "aab" | "msix")
    {
        SENSITIVE
    } else if matches!(
        ext.as_str(),
        "apk" | "aab" | "exe" | "msi" | "msix" | "appx" | "dmg" | "ipa"
    ) || components.contains(&"outputs")
        || components.contains(&"distributions")
    {
        FINAL
    } else if components
        .iter()
        .any(|c| matches!(*c, "incremental" | ".fingerprint" | "cache" | "caches"))
    {
        INCREMENTAL
    } else if components
        .iter()
        .any(|c| matches!(*c, "intermediates" | "generated" | "tmp" | "deps" | "build"))
        || matches!(ext.as_str(), "o" | "obj" | "rmeta" | "rlib" | "pch")
    {
        INTERMEDIATE
    } else {
        OTHER
    };
    let index = parts
        .iter()
        .position(|p| p.class == class)
        .unwrap_or_else(|| {
            parts.push(ResourcePart {
                class: class.into(),
                ..Default::default()
            });
            parts.len() - 1
        });
    let part = &mut parts[index];
    part.bytes = part.bytes.saturating_add(size);
    part.files += 1;
    if part.examples.len() < 3 {
        part.examples.push(relative.into());
    }
}

pub fn private_tree(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if name == "mod" && parent == "pkg" && path.join("cache/download").is_dir() {
        return true;
    }
    if parent == ".rustup" && name == "toolchains" {
        return true;
    }
    // Narrow user-state boundaries, never blanket AppData/Users exclusions.
    matches!(
        (parent.as_str(), name.as_str()),
        (
            ".codex",
            "sessions" | "memories" | "attachments" | "plugins" | "runtimes" | "archived_sessions"
        ) | (".claude", "projects" | "todos" | "plugins")
            | ("cursor" | "code", "user")
    ) || matches!(
        name.as_str(),
        "windows" | "windows.old" | "$windows.~bt" | "program files" | "program files (x86)"
    ) && path.parent().is_some_and(|p| p.parent().is_none())
}

pub fn prepare(project: &mut Project) {
    crate::project_context::prepare_cargo(project);
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?:project|includeBuild)\s*\(\s*["']([^"'$]+)["']"#).unwrap()
    });
    for file in [
        "build.gradle.kts",
        "build.gradle",
        "settings.gradle.kts",
        "settings.gradle",
    ] {
        if let Some(text) = read_small(&project.path.join(file)) {
            let text = gradle_without_comments(&text);
            for c in RE.captures_iter(&text) {
                let base = project
                    .path
                    .ancestors()
                    .find(|p| {
                        p.join("settings.gradle.kts").is_file()
                            || p.join("settings.gradle").is_file()
                    })
                    .unwrap_or(&project.path);
                let value = if c[1].starts_with(':') {
                    c[1].trim_start_matches(':').replace(':', "/")
                } else {
                    c[1].into()
                };
                project
                    .dependencies
                    .push(platform::normalized(&base.join(value)));
            }
        }
    }
    if let Some(value) = read_small(&project.path.join("pnpm-workspace.yaml"))
        .and_then(|s| serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&s).ok())
        && let Some(members) = value.get("packages").and_then(|v| v.as_sequence())
    {
        project.workspace_patterns = members
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect();
    }
    if let Some(value) =
        read_small(&project.path.join("pyproject.toml")).and_then(|s| s.parse::<toml::Value>().ok())
    {
        if let Some(name) = value
            .get("project")
            .and_then(|v| v.get("name"))
            .and_then(toml::Value::as_str)
        {
            project.name = name.into();
        }
        if let Some(uv) = value.get("tool").and_then(|v| v.get("uv")) {
            if let Some(members) = uv
                .get("workspace")
                .and_then(|v| v.get("members"))
                .and_then(toml::Value::as_array)
            {
                project.workspace_patterns.extend(
                    members
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .map(str::to_string),
                );
            }
            if let Some(sources) = uv.get("sources").and_then(toml::Value::as_table) {
                for source in sources.values() {
                    if let Some(p) = source.get("path").and_then(toml::Value::as_str) {
                        project
                            .dependencies
                            .push(platform::normalized(&project.path.join(p)));
                    }
                }
            }
        }
    }
}

pub fn output_override(project: &Project) -> Option<(PathBuf, String)> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?m)^\s*(?:buildDir\s*=\s*(?:file\s*\()?|layout\.buildDirectory\.set\(file\()\s*["']([^"'$]+)["']"#).unwrap()
    });
    for file in ["build.gradle.kts", "build.gradle"] {
        let Some(text) = read_small(&project.path.join(file)) else {
            continue;
        };
        let text = gradle_without_comments(&text);
        if let Some(c) = RE.captures(&text) {
            return Some((
                project.path.join(&c[1]),
                format!("Литерал пути buildDir из {file}; Gradle не выполнялся"),
            ));
        }
    }
    None
}

fn edge(
    report: &mut ScanReport,
    from: &str,
    to: &str,
    kind: &str,
    evidence: &str,
    source: PathBuf,
) {
    if from != to
        && !report
            .analysis
            .edges
            .iter()
            .any(|e| e.from == from && e.to == to && e.kind == kind)
    {
        report.analysis.edges.push(Relation {
            from: from.into(),
            to: to.into(),
            kind: kind.into(),
            evidence: evidence.into(),
            source,
            ..Default::default()
        });
    }
}

fn repo_root<'a>(p: &'a Project, projects: &'a [Project]) -> &'a Project {
    projects
        .iter()
        .filter(|a| a.git_common_dir.is_some() && p.path.starts_with(&a.path))
        .max_by_key(|a| a.path.components().count())
        .unwrap_or(p)
}

fn logical_root<'a>(p: &'a Project, projects: &'a [Project]) -> &'a Project {
    let repo = repo_root(p, projects);
    if repo.git_common_dir.is_some() {
        return repo;
    }
    let mut root = p;
    let mut seen = BTreeSet::new();
    while let Some(parent) = root
        .workspace
        .as_ref()
        .and_then(|id| projects.iter().find(|x| &x.id == id))
    {
        if !seen.insert(parent.id.clone()) {
            break;
        }
        root = parent;
    }
    projects
        .iter()
        .filter(|a| root.path.starts_with(&a.path) && a.git_common_dir.is_none())
        .filter(|a| {
            !a.workspace_patterns
                .iter()
                .filter_map(|s| s.strip_prefix('!'))
                .any(|pattern| {
                    let relative = root
                        .path
                        .strip_prefix(&a.path)
                        .unwrap_or(Path::new(""))
                        .to_string_lossy()
                        .replace('\\', "/");
                    glob::Pattern::new(pattern).is_ok_and(|g| g.matches(&relative))
                })
        })
        .min_by_key(|a| a.path.components().count())
        .unwrap_or(root)
}

#[derive(Clone, Debug)]
struct Package {
    name: String,
    version: String,
    registry: String,
    integrity: String,
}

fn lock_packages(project: &Project) -> (LockState, Vec<Package>) {
    let mut state = LockState {
        project: project.id.clone(),
        message: "Lockfile не найден. Восстановление версий не подтверждено.".into(),
        ..Default::default()
    };
    let mut packages = vec![];
    for file in [
        "Cargo.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "uv.lock",
        "requirements.txt",
        "gradle.lockfile",
    ] {
        let path = project.path.join(file);
        if !path.exists() {
            continue;
        }
        state.path = path.clone();
        let Some(text) = read_small(&path) else {
            state.message =
                "Файл недоступен, перенаправлен или больше лимита метаданных (16 МиБ).".into();
            return (state, packages);
        };
        let parsed = match file {
            "Cargo.lock" | "uv.lock" => text
                .parse::<toml::Value>()
                .ok()
                .and_then(|v| v.get("package").and_then(toml::Value::as_array).cloned())
                .map(|items| {
                    for p in items {
                        if let (Some(name), Some(version)) = (
                            p.get("name").and_then(toml::Value::as_str),
                            p.get("version").and_then(toml::Value::as_str),
                        ) {
                            packages.push(Package {
                                name: name.into(),
                                version: version.into(),
                                registry: p
                                    .get("source")
                                    .and_then(toml::Value::as_str)
                                    .unwrap_or("")
                                    .into(),
                                integrity: String::new(),
                            });
                        }
                    }
                })
                .is_some(),
            "package-lock.json" => serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .map(|value| {
                    fn collect(value: &serde_json::Value, packages: &mut Vec<Package>) {
                        if let Some(deps) = value.get("dependencies").and_then(|v| v.as_object()) {
                            for (name, p) in deps {
                                if let Some(version) = p.get("version").and_then(|v| v.as_str()) {
                                    packages.push(Package {
                                        name: name.clone(),
                                        version: version.into(),
                                        registry: String::new(),
                                        integrity: p
                                            .get("integrity")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .into(),
                                    });
                                }
                                collect(p, packages);
                            }
                        }
                    }
                    if let Some(items) = value.get("packages").and_then(|v| v.as_object()) {
                        for (key, p) in items {
                            if key.is_empty()
                                || p.get("link").and_then(|v| v.as_bool()) == Some(true)
                            {
                                continue;
                            }
                            if let Some(version) = p.get("version").and_then(|v| v.as_str()) {
                                packages.push(Package {
                                    name: key.rsplit("node_modules/").next().unwrap_or(key).into(),
                                    version: version.into(),
                                    registry: String::new(),
                                    integrity: p
                                        .get("integrity")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .into(),
                                });
                            }
                        }
                    } else {
                        collect(&value, &mut packages);
                    }
                })
                .is_some(),
            "pnpm-lock.yaml" => serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text)
                .ok()
                .map(|value| {
                    if let Some(items) = value.get("packages").and_then(|v| v.as_mapping()) {
                        for (key, p) in items {
                            if let Some(key) = key.as_str() {
                                let key = key.trim_start_matches('/');
                                if let Some((name, version)) =
                                    key.rsplit_once('@').or_else(|| key.rsplit_once('/'))
                                {
                                    packages.push(Package {
                                        name: name.into(),
                                        version: version
                                            .split('(')
                                            .next()
                                            .unwrap_or(version)
                                            .into(),
                                        registry: String::new(),
                                        integrity: p
                                            .get("resolution")
                                            .and_then(|v| v.get("integrity"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .into(),
                                    });
                                }
                            }
                        }
                    }
                })
                .is_some(),
            "requirements.txt" => {
                for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
                    if let Some((name, version)) = line.split_once("==") {
                        let version = version.split([';', ' ']).next().unwrap_or("");
                        if !name.is_empty() && !version.is_empty() {
                            packages.push(Package {
                                name: name.trim().into(),
                                version: version.into(),
                                registry: String::new(),
                                integrity: String::new(),
                            });
                        }
                    }
                }
                state.message = "Только точные pins из requirements; транзитивные зависимости и полнота не подтверждены.".into();
                true
            }
            "gradle.lockfile" => {
                for line in text.lines().filter(|l| !l.starts_with('#')) {
                    let coordinate = line.split('=').next().unwrap_or("");
                    let c: Vec<_> = coordinate.split(':').collect();
                    if c.len() == 3 {
                        packages.push(Package {
                            name: format!("{}:{}", c[0], c[1]),
                            version: c[2].into(),
                            registry: String::new(),
                            integrity: String::new(),
                        });
                    }
                }
                true
            }
            _ => false,
        };
        state.parsed = parsed;
        state.packages = packages.len();
        if file != "requirements.txt" {
            state.message = if parsed { "Версии прочитаны. Наличие lockfile не доказывает актуальность, доступ к реестру или восстановление offline." } else { "Формат lockfile не разобран; зависимости неизвестны." }.into();
        }
        return (state, packages);
    }
    static COORD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
                r#"(?:implementation|api|compileOnly|runtimeOnly|testImplementation|androidTestImplementation|classpath|kapt|ksp|annotationProcessor)\s*\(?\s*["']([a-zA-Z0-9_.-]+):([a-zA-Z0-9_.-]+):([a-zA-Z0-9_.-]+)["']"#,
            )
            .unwrap()
    });
    for file in ["build.gradle.kts", "build.gradle"] {
        if let Some(text) = read_small(&project.path.join(file)) {
            for c in COORD.captures_iter(&gradle_without_comments(&text)) {
                packages.push(Package {
                    name: format!("{}:{}", &c[1], &c[2]),
                    version: c[3].into(),
                    registry: String::new(),
                    integrity: String::new(),
                });
            }
            if !packages.is_empty() {
                state.path = project.path.join(file);
                state.parsed = true;
                state.packages = packages.len();
                state.message = "Только литералы координат Gradle; lockfile отсутствует, транзитивный граф и динамический код неизвестны.".into();
                break;
            }
        }
    }
    let catalog = crate::project_context::gradle_catalog_packages(project);
    if let Some((_, _, source)) = catalog.first() {
        if packages.is_empty() {
            state.path = source.clone();
        }
        packages.extend(catalog.into_iter().map(|(name, version, _)| Package {
            name,
            version,
            registry: String::new(),
            integrity: String::new(),
        }));
        state.parsed = true;
        state.packages = packages.len();
        state.message = "Статические объявления Gradle и использованные aliases/bundles version catalog; resolved graph и транзитивные версии неизвестны.".into();
    }
    (state, packages)
}

fn python_name(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '.'], "-")
}

fn python_cache_index(resource: &Resource, cancel: &AtomicBool) -> BTreeSet<(String, String)> {
    let mut result = BTreeSet::new();
    if resource.ecosystem != "Python"
        || resource.kind != ResourceKind::SharedCache
        || !resource.in_scope
    {
        return result;
    }
    let mut walker = walkdir::WalkDir::new(&resource.path)
        .follow_links(false)
        .into_iter();
    while let Some(entry) = walker.next() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        if platform::is_redirected(&meta) || platform::is_placeholder(&meta) {
            if meta.is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name.ends_with(".whl") {
            let c: Vec<_> = name.split('-').collect();
            if c.len() >= 5 {
                result.insert((python_name(c[0]), c[1].into()));
            }
        } else if name == "METADATA"
            && entry
                .path()
                .parent()
                .is_some_and(|p| p.extension().is_some_and(|e| e == "dist-info"))
            && let Some(text) = read_small(entry.path())
        {
            let name = text.lines().find_map(|s| s.strip_prefix("Name: "));
            let version = text.lines().find_map(|s| s.strip_prefix("Version: "));
            if let (Some(name), Some(version)) = (name, version) {
                result.insert((python_name(name), version.into()));
            }
        }
    }
    result
}

fn installed_links(report: &mut ScanReport, project: &Project, cancel: &AtomicBool) {
    let mut paths = vec![];
    if let Ok(entries) = fs::read_dir(project.path.join("node_modules")) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with('@')
                && platform::plain_metadata(&entry.path()).is_ok()
                && let Ok(scope) = fs::read_dir(entry.path())
            {
                paths.extend(scope.flatten().map(|e| e.path()));
            } else {
                paths.push(entry.path());
            }
        }
    }
    for venv in [".venv", "venv"] {
        let root = project.path.join(venv);
        if !present(&root.join("pyvenv.cfg")) {
            continue;
        }
        let mut bases = vec![root.join("Lib/site-packages")];
        if let Ok(libs) = fs::read_dir(root.join("lib")) {
            bases.extend(libs.flatten().map(|e| e.path().join("site-packages")));
        }
        for base in bases {
            if !platform::plain_metadata(&base).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            if let Ok(entries) = fs::read_dir(base) {
                for entry in entries.flatten() {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if entry.path().extension().is_some_and(|e| e == "dist-info")
                        && let Some(text) = read_small(&entry.path().join("direct_url.json"))
                        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                        && let Some(url) = value
                            .get("url")
                            .and_then(|v| v.as_str())
                            .and_then(|s| url::Url::parse(s).ok())
                        && let Ok(target) = url.to_file_path()
                    {
                        let target = platform::normalized(&target);
                        let id = report
                            .projects
                            .iter()
                            .find(|p| p.path == target)
                            .map(|p| p.id.clone())
                            .unwrap_or_else(|| format!("path:{}", target.display()));
                        edge(
                            report,
                            &project.id,
                            &id,
                            "Локальная зависимость",
                            "Установленный Python пакет: direct_url.json file URL",
                            entry.path().join("direct_url.json"),
                        );
                    }
                }
            }
        }
    }
    for path in paths {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if path
            .symlink_metadata()
            .is_ok_and(|m| platform::is_redirected(&m))
            && let Ok(target) = platform::resolve_directory(&path)
        {
            let id = report
                .projects
                .iter()
                .find(|p| p.path == target)
                .map(|p| p.id.clone());
            if let Some(id) = id {
                edge(
                    report,
                    &project.id,
                    &id,
                    "Локальная зависимость",
                    "Физическая ссылка установленного node_modules на проект",
                    path,
                );
            }
        }
    }
}

fn safe_component(s: &str) -> bool {
    !s.is_empty() && !s.contains(['/', '\\', ':']) && s != "." && s != ".."
}
fn present(path: &Path) -> bool {
    platform::plain_metadata(path).is_ok()
}

fn cargo_cache_index(resource: &Resource) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    if resource.ecosystem != "Rust"
        || resource.kind != ResourceKind::SharedCache
        || !resource.in_scope
    {
        return result;
    }
    if let Ok(registries) = fs::read_dir(&resource.path) {
        for registry in registries.flatten() {
            if !registry
                .file_name()
                .to_string_lossy()
                .starts_with("index.crates.io-")
                || platform::plain_metadata(&registry.path()).is_err()
            {
                continue;
            }
            if let Ok(packages) = fs::read_dir(registry.path()) {
                for package in packages.flatten() {
                    let name = package.file_name().to_string_lossy().to_string();
                    if let Some(stem) = name.strip_suffix(".crate") {
                        result.insert(stem.into());
                    } else if present(&package.path().join("Cargo.toml")) {
                        result.insert(name);
                    }
                }
            }
        }
    }
    result
}

fn cache_match(resource: &Resource, package: &Package, cargo: Option<&BTreeSet<String>>) -> bool {
    let root = &resource.path;
    match resource.ecosystem.as_str() {
        "Rust"
            if matches!(
                package.registry.as_str(),
                "registry+https://github.com/rust-lang/crates.io-index"
                    | "sparse+https://index.crates.io/"
            ) =>
        {
            cargo.is_some_and(|index| {
                index.contains(&format!("{}-{}", package.name, package.version))
            })
        }
        "Node.js" => {
            for integrity in package.integrity.split_whitespace() {
                if let Some(encoded) = integrity.strip_prefix("sha512-")
                    && let Ok(digest) = base64::engine::general_purpose::STANDARD.decode(encoded)
                    && digest.len() == 64
                {
                    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
                    if present(
                        &root
                            .join("content-v2/sha512")
                            .join(&hex[..2])
                            .join(&hex[2..4])
                            .join(&hex[4..]),
                    ) {
                        return true;
                    }
                }
            }
            false
        }
        "Gradle" => {
            if let Some((group, name)) = package.name.split_once(':')
                && safe_component(group)
                && safe_component(name)
                && safe_component(&package.version)
            {
                let path = root
                    .join("modules-2/files-2.1")
                    .join(group)
                    .join(name)
                    .join(&package.version);
                if platform::plain_metadata(&path).is_ok() {
                    return walkdir::WalkDir::new(path)
                        .follow_links(false)
                        .into_iter()
                        .filter_map(Result::ok)
                        .any(|e| {
                            e.file_type().is_file()
                                && matches!(
                                    e.path().extension().and_then(|v| v.to_str()),
                                    Some("jar" | "aar")
                                )
                        });
                }
            }
            false
        }
        _ => false,
    }
}

pub(crate) fn git_executable() -> Option<PathBuf> {
    let mut candidates = vec![];
    for base in [
        std::env::var_os("ProgramFiles"),
        std::env::var_os("LOCALAPPDATA"),
    ]
    .into_iter()
    .flatten()
    {
        candidates.push(PathBuf::from(base).join("Git/cmd/git.exe"));
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for path in std::env::split_paths(&paths).filter(|p| p.is_absolute()) {
            candidates.push(path.join(if cfg!(windows) { "git.exe" } else { "git" }));
        }
    }
    candidates
        .into_iter()
        .find(|p| platform::plain_metadata(p).is_ok_and(|m| m.is_file()))
}

pub(crate) fn git_read(
    exe: &Path,
    path: &Path,
    args: &[&str],
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(exe);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.args([
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.hooksPath=",
        "-c",
        "core.pager=cat",
        "-C",
    ])
    .arg(path)
    .args(args)
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_NO_LAZY_FETCH", "1")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    )
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![];
        let _ = output.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes);
        bytes
    });
    let start = Instant::now();
    let mut failed = None;
    loop {
        if cancel.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(8) {
            let _ = child.kill();
            let _ = child.wait();
            failed = Some("Git: отмена или таймаут 8 с".to_string());
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    failed = Some("Git недоступен для этой рабочей копии".into());
                }
                break;
            }
            Err(e) => {
                failed = Some(e.to_string());
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let bytes = reader.join().unwrap_or_default();
    if let Some(error) = failed {
        return Err(error);
    }
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("Git: слишком большой ответ; состояние неизвестно".into());
    }
    Ok(bytes)
}

fn git_state(project: &Project, exe: Option<&Path>, cancel: &AtomicBool) -> GitState {
    let mut state = GitState {
        project: project.id.clone(),
        ..Default::default()
    };
    let Some(exe) = exe else {
        state.message = "Git не найден; состояние изменений неизвестно".into();
        return state;
    };
    match git_read(
        exe,
        &project.path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=all",
        ],
        cancel,
    ) {
        Ok(bytes) => {
            state.checked = true;
            let mut rename = false;
            for entry in bytes.split(|b| *b == 0).filter(|e| !e.is_empty()) {
                if rename {
                    rename = false;
                    continue;
                }
                if entry.len() < 3 {
                    continue;
                }
                if entry[0] == b'?' {
                    state.untracked += 1;
                } else {
                    if entry[0] != b' ' {
                        state.staged += 1;
                    }
                    if entry[1] != b' ' {
                        state.modified += 1;
                    }
                }
                rename = entry[..2].contains(&b'R') || entry[..2].contains(&b'C');
            }
            state.message =
                "Read-only git status; untracked — записи/каталоги, submodules не проверялись"
                    .into();
            state.commit = git_read(exe, &project.path, &["log", "-1", "--format=%ct"], cancel)
                .ok()
                .and_then(|b| String::from_utf8_lossy(&b).trim().parse().ok());
        }
        Err(e) => state.message = e,
    }
    state
}

pub fn enrich(report: &mut ScanReport, settings: &Settings, cancel: &AtomicBool) {
    for r in &report.resources {
        report.analysis.edges.extend(r.measurement.links.clone());
    }
    let projects = report.projects.clone();
    let mut groups: BTreeMap<String, ProjectGroup> = BTreeMap::new();
    for p in &projects {
        let root = logical_root(p, &projects);
        let id = root
            .git_common_dir
            .as_ref()
            .map(|d| format!("git:{}", platform::stable_id(d)))
            .unwrap_or_else(|| format!("workspace:{}", root.id));
        let group = groups.entry(id.clone()).or_insert_with(|| ProjectGroup {
            id,
            name: root.name.clone(),
            ..Default::default()
        });
        group.members.push(p.id.clone());
        if !group.working_copies.contains(&root.id) {
            group.working_copies.push(root.id.clone());
        }
        if root.id != p.id {
            edge(
                report,
                &root.id,
                &p.id,
                "Состав проекта",
                "Общая рабочая копия / объявленный workspace",
                p.path.clone(),
            );
        }
        if let Some(workspace) = &p.workspace {
            edge(
                report,
                workspace,
                &p.id,
                "Workspace",
                "Модуль соответствует объявленному шаблону workspace",
                p.path.clone(),
            );
        }
        for dependency in &p.dependencies {
            if let Some(target) = projects.iter().find(|t| t.path == *dependency) {
                edge(
                    report,
                    &p.id,
                    &target.id,
                    "Локальная зависимость",
                    "Явный path / file / link в манифесте",
                    dependency.clone(),
                );
            } else {
                edge(
                    report,
                    &p.id,
                    &format!("path:{}", dependency.display()),
                    "Внешняя локальная зависимость",
                    "Путь объявлен, проект не найден в выбранной области",
                    dependency.clone(),
                );
            }
        }
        if let Some(value) = read_small(&p.path.join("package.json"))
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        {
            for section in [
                "dependencies",
                "devDependencies",
                "optionalDependencies",
                "peerDependencies",
            ] {
                if let Some(deps) = value.get(section).and_then(|v| v.as_object()) {
                    for (name, v) in deps {
                        if v.as_str().is_some_and(|s| s.starts_with("workspace:"))
                            && let Some(target) = projects.iter().find(|t| {
                                t.name == *name && logical_root(t, &projects).id == root.id
                            })
                        {
                            edge(
                                report,
                                &p.id,
                                &target.id,
                                "Локальная зависимость",
                                "workspace: и имя пакета в том же workspace",
                                p.path.join("package.json"),
                            );
                        }
                    }
                }
            }
        }
    }
    report.analysis.groups = groups.into_values().collect();
    let exe = git_executable();
    let cache_resources: Vec<_> = report
        .resources
        .iter()
        .filter(|r| r.kind == ResourceKind::SharedCache)
        .cloned()
        .collect();
    for r in report.resources.clone() {
        for owner in &r.owners {
            edge(
                report,
                owner,
                &r.id,
                "Использует сборку / окружение",
                &r.evidence,
                r.path.clone(),
            );
        }
    }
    let cargo_indexes: BTreeMap<_, _> = cache_resources
        .iter()
        .filter(|r| r.ecosystem == "Rust")
        .map(|r| (r.id.clone(), cargo_cache_index(r)))
        .collect();
    let python_indexes: BTreeMap<_, _> = report
        .resources
        .iter()
        .filter(|r| r.ecosystem == "Python")
        .map(|r| (r.id.clone(), python_cache_index(r, cancel)))
        .collect();
    for p in projects.iter().filter(|p| p.git_common_dir.is_some()) {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        report
            .analysis
            .git
            .push(git_state(p, exe.as_deref(), cancel));
    }
    for p in &projects {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let (state, packages) = lock_packages(p);
        installed_links(report, p, cancel);
        if !state.path.as_os_str().is_empty() || p.workspace.is_none() {
            report.analysis.locks.push(state.clone());
        }
        for resource in &cache_resources {
            if resource.kind != ResourceKind::SharedCache || !resource.in_scope {
                continue;
            }
            let mut matched = vec![];
            let mut count = 0;
            for package in &packages {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if cache_match(resource, package, cargo_indexes.get(&resource.id))
                    || python_indexes.get(&resource.id).is_some_and(|index| {
                        index.contains(&(python_name(&package.name), package.version.clone()))
                    })
                {
                    count += 1;
                    if matched.len() < 8 {
                        matched.push(format!("{}@{}", package.name, package.version));
                    }
                }
            }
            if count > 0 {
                report.analysis.edges.push(Relation { from: p.id.clone(), to: resource.id.clone(), kind: "Пакеты манифеста / lockfile найдены в кэше".into(), evidence: "Совпали точная версия и структура кэша (Python: имя wheel/METADATA); это наличие данных, а не доказательство недавнего обращения или полноты offline".into(), source: state.path.clone(), matches: count, examples: matched });
                if let Some(r) = report.resources.iter_mut().find(|r| r.id == resource.id)
                    && !r.potential_consumers.contains(&p.id)
                {
                    r.potential_consumers.push(p.id.clone());
                }
            }
        }
        // pnpm records the actual shared store path in installed metadata.
        if let Some(value) = read_small(&p.path.join("node_modules/.modules.yaml"))
            .and_then(|s| serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&s).ok())
            && let Some(store) = value.get("storeDir").and_then(|v| v.as_str())
        {
            let target = platform::normalized(&p.path.join("node_modules").join(store));
            let resource = report
                .resources
                .iter()
                .find(|r| target.starts_with(&r.path))
                .map(|r| r.id.clone());
            if let Some(id) = resource {
                edge(
                    report,
                    &p.id,
                    &id,
                    "Общее хранилище pnpm",
                    "storeDir из node_modules/.modules.yaml",
                    p.path.join("node_modules/.modules.yaml"),
                );
                let r = report.resources.iter_mut().find(|r| r.id == id).unwrap();
                if !r.potential_consumers.contains(&p.id) {
                    r.potential_consumers.push(p.id.clone());
                }
            } else {
                edge(
                    report,
                    &p.id,
                    &format!("path:{}", target.display()),
                    "Хранилище вне индекса",
                    "storeDir объявлен, хранилище не измерено",
                    p.path.join("node_modules/.modules.yaml"),
                );
            }
        }
    }
    for binding in &settings.bindings {
        if report.projects.iter().any(|p| p.id == binding.project)
            && report.resources.iter().any(|r| r.id == binding.resource)
        {
            edge(
                report,
                &binding.project,
                &binding.resource,
                "Связь пользователя",
                "Указана вручную; не подтверждает восстановимость",
                PathBuf::new(),
            );
            let r = report
                .resources
                .iter_mut()
                .find(|r| r.id == binding.resource)
                .unwrap();
            if !r.potential_consumers.contains(&binding.project) {
                r.potential_consumers.push(binding.project.clone());
            }
        }
    }
    crate::project_context::finish(report);
    // Protect shared resources through owners' repository/workspace ancestors as well.
    for r in &mut report.resources {
        for owner in r.owners.iter().chain(&r.potential_consumers) {
            if let Some(p) = projects.iter().find(|p| &p.id == owner) {
                for ancestor in projects.iter().filter(|a| p.path.starts_with(&a.path)) {
                    if !r.protection_scope.contains(&ancestor.id) {
                        r.protection_scope.push(ancestor.id.clone());
                    }
                }
            }
        }
    }
}

pub fn affected(report: &ScanReport, resource: &Resource) -> BTreeSet<String> {
    let mut ids: BTreeSet<String> = resource
        .owners
        .iter()
        .chain(&resource.potential_consumers)
        .cloned()
        .collect();
    loop {
        let count = ids.len();
        for relation in &report.analysis.edges {
            if relation.kind == "Локальная зависимость" && ids.contains(&relation.to)
            {
                ids.insert(relation.from.clone());
            }
        }
        if count == ids.len() {
            break;
        }
    }
    ids
}

pub fn consequences(report: &ScanReport, resource: &Resource) -> Vec<String> {
    let ids = affected(report, resource);
    let mut context = ids.clone();
    for p in report.projects.iter().filter(|p| ids.contains(&p.id)) {
        context.insert(logical_root(p, &report.projects).id.clone());
        if let Some(workspace) = &p.workspace {
            context.insert(workspace.clone());
        }
    }
    let mut result = vec![resource.kind.impact().into()];
    if !ids.is_empty() {
        result.push(format!(
            "Затронутые проекты и локальные потребители: {}",
            report
                .projects
                .iter()
                .filter(|p| ids.contains(&p.id))
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    } else {
        result.push("Подтверждённые потребители не установлены. Это не означает, что ресурс не используется.".into());
    }
    for git in &report.analysis.git {
        if context.contains(&git.project)
            && (!git.checked || git.modified + git.staged + git.untracked > 0)
        {
            let name = report
                .projects
                .iter()
                .find(|p| p.id == git.project)
                .map(|p| p.name.as_str())
                .unwrap_or("");
            result.push(format!("{name}: {}", if git.checked { "есть незакоммиченные/неотслеживаемые изменения; повторяемость текущей сборки не подтверждена" } else { "Git-состояние неизвестно" }));
        }
    }
    for lock in &report.analysis.locks {
        if context.contains(&lock.project) {
            result.push(format!(
                "{}: {} пакетов. {}",
                if lock.path.as_os_str().is_empty() {
                    "Без lockfile".into()
                } else {
                    lock.path.display().to_string()
                },
                lock.packages,
                lock.message
            ));
        }
    }
    if matches!(
        resource.kind,
        ResourceKind::SharedCache | ResourceKind::Dependencies
    ) {
        result.push("Сеть/учётные данные могут понадобиться; вне просканированной области остаются неизвестные потребители. Время восстановления не измерялось.".into());
    }
    if resource
        .measurement
        .parts
        .iter()
        .any(|p| p.class == FINAL || p.class == SENSITIVE)
    {
        result.push("Есть готовые артефакты или данные, требующие отдельного сохранения. Они не включаются в выбор промежуточных файлов.".into());
    }
    result
}

#[derive(Clone, Debug)]
pub struct Growth {
    pub id: String,
    pub current: u64,
    pub previous: u64,
    pub delta: i128,
}

pub fn growth(current: &ScanReport, previous: &ScanReport) -> Vec<Growth> {
    if current.scope != previous.scope
        || current.schema != previous.schema
        || current.cancelled
        || previous.cancelled
    {
        return vec![];
    }
    current
        .resources
        .iter()
        .filter(|r| {
            r.measurement.measured
                && r.measurement.complete
                && (current.refreshed_resources.is_empty()
                    || current.refreshed_resources.contains(&r.id))
        })
        .filter_map(|r| {
            let p = previous
                .resources
                .iter()
                .find(|p| p.id == r.id && p.measurement.measured && p.measurement.complete)?;
            Some(Growth {
                id: r.id.clone(),
                current: r.measurement.logical_bytes,
                previous: p.measurement.logical_bytes,
                delta: r.measurement.logical_bytes as i128 - p.measurement.logical_bytes as i128,
            })
        })
        .collect()
}

/// Preserve restrictive user choices while migrating legacy 64-bit Windows IDs.
pub fn migrate_legacy_settings(
    settings: &mut Settings,
    old: &ScanReport,
    new: &ScanReport,
) -> bool {
    if old.schema != 1 {
        return false;
    }
    let mut map = BTreeMap::new();
    for p in &old.projects {
        if let Some(n) = new.projects.iter().find(|n| n.path == p.path) {
            map.insert(p.id.clone(), n.id.clone());
        }
    }
    for r in &old.resources {
        if let Some(n) = new.resources.iter().find(|n| n.path == r.path) {
            map.insert(r.id.clone(), n.id.clone());
        }
    }
    let mut changed = false;
    for id in settings.protected.clone() {
        if let Some(n) = map.get(&id)
            && *n != id
        {
            settings.protected.remove(&id);
            settings.protected.insert(n.clone());
            changed = true;
        }
    }
    for binding in &mut settings.bindings {
        if let Some(n) = map.get(&binding.resource) {
            changed |= binding.resource != *n;
            binding.resource = n.clone();
        }
        if let Some(n) = map.get(&binding.project) {
            changed |= binding.project != *n;
            binding.project = n.clone();
        }
    }
    for (id, value) in settings.resource_budgets.clone() {
        if let Some(n) = map.get(&id)
            && *n != id
        {
            settings.resource_budgets.remove(&id);
            settings.resource_budgets.insert(n.clone(), value);
            changed = true;
        }
    }
    changed
}
