//! Evidence for a read-only decision. A candidate is never permission to delete.
use crate::{analysis, model::*, platform, scanner::read_small};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

fn tool(name: &str, args: &[String]) -> Option<String> {
    let name = name.trim_end_matches(".exe").to_ascii_lowercase();
    let known = matches!(
        name.as_str(),
        "cargo"
            | "rustc"
            | "rustdoc"
            | "gradle"
            | "gradlew"
            | "mvn"
            | "ninja"
            | "msbuild"
            | "cmake"
            | "cl"
            | "link"
            | "pip"
            | "uv"
            | "npm"
            | "pnpm"
            | "yarn"
            | "bun"
    );
    let hosted = matches!(name.as_str(), "java" | "node" | "python" | "python3")
        && args.iter().any(|a| {
            let a = a.to_ascii_lowercase();
            [
                "gradle", "webpack", "vite", "next", "tsc", "npm-cli", "pnpm", "pip", "build",
            ]
            .iter()
            .any(|s| a.contains(s))
        });
    (known || hosted).then_some(name)
}

/// Keep only path-bearing build options. Raw command lines/environment are never stored.
pub fn process_paths(args: &[String], cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![];
    if let Some(cwd) = cwd.filter(|p| p.is_absolute()) {
        paths.push(platform::normalized(cwd));
    }
    let flags = [
        "--out-dir",
        "--manifest-path",
        "--target-dir",
        "--project-dir",
        "--prefix",
        "--directory",
        "-C",
        "-p",
    ];
    let mut next_path = false;
    for arg in args.iter().skip(1) {
        let value = if next_path {
            next_path = false;
            Some(arg.as_str())
        } else {
            if flags.contains(&arg.as_str()) {
                next_path = true;
                continue;
            }
            arg.split_once('=')
                .filter(|(k, _)| flags.contains(k))
                .map(|(_, v)| v)
                .or_else(|| arg.strip_prefix("-Dorg.gradle.project.rootDir="))
        };
        if let Some(value) = value {
            let p = PathBuf::from(value.trim_matches('"'));
            let p = if p.is_absolute() {
                Some(p)
            } else {
                cwd.map(|c| c.join(p))
            };
            if let Some(p) = p {
                let p = if p.extension().is_some_and(|e| e == "toml") {
                    p.parent().unwrap_or(&p).into()
                } else {
                    p
                };
                if !paths.contains(&p) {
                    paths.push(platform::normalized(&p));
                }
            }
        }
    }
    paths
}

pub fn observe_processes() -> ProcessObservation {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Ok(mut system) = System::new() else {
        return ProcessObservation {
            checked_at: now(),
            ..Default::default()
        };
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );
    let mut observation = ProcessObservation {
        checked_at: now(),
        enumerated: !system.processes().is_empty(),
        ..Default::default()
    };
    for (pid, p) in system.processes() {
        if pid.as_u32() == std::process::id() {
            continue;
        }
        let args: Vec<_> = p
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        let Some(tool) = tool(&p.name().to_string_lossy(), &args) else {
            continue;
        };
        if args.is_empty() {
            observation.inaccessible += 1;
        }
        let paths = process_paths(&args, p.cwd());
        let daemon = args
            .iter()
            .any(|a| a.contains("GradleDaemon") || a.contains("KotlinCompileDaemon"));
        let active_build = !daemon
            && (tool != "cargo"
                || args.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "build"
                            | "check"
                            | "test"
                            | "run"
                            | "bench"
                            | "rustc"
                            | "rustdoc"
                            | "clippy"
                    )
                }));
        observation.processes.push(BuildActivity {
            pid: pid.as_u32(),
            tool,
            exact_path: !paths.is_empty(),
            active_build,
            paths,
        });
    }
    observation.processes.sort_by_key(|p| p.pid);
    observation
}

fn safe_file(root: &Path, base: &Path, relative: &str) -> Option<PathBuf> {
    if Path::new(relative).is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in base.join(relative).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => out.push(c.as_os_str()),
        }
    }
    if !out.starts_with(root) || platform::plain_metadata(&out).is_err() {
        return None;
    }
    Some(out)
}

fn digest(path: &Path, remaining: &mut u64, cancel: &AtomicBool) -> Option<[u8; 32]> {
    let before = platform::plain_metadata(path).ok()?;
    if !before.is_file() || before.len() > *remaining || before.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let mut file = options.open(path).ok()?;
    if platform::is_redirected(&file.metadata().ok()?) {
        return None;
    }
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut read = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            break;
        }
        read += n as u64;
        if read > *remaining {
            return None;
        }
        hash.update(&buffer[..n]);
    }
    *remaining = remaining.saturating_sub(read);
    let after = file.metadata().ok()?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return None;
    }
    Some(hash.finalize().into())
}

fn changed(audit: &mut ResourceAudit, message: String) {
    audit.dependency_changed += 1;
    if audit.findings.len() < 12 {
        audit.findings.push(message);
    }
}

fn dependency_audit(resource: &Resource, audit: &mut ResourceAudit, cancel: &AtomicBool) {
    if resource.kind != ResourceKind::Dependencies {
        return;
    }
    let root = &resource.path;
    if resource.ecosystem == "Node.js" {
        let lock = read_small(&root.join(".package-lock.json"))
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        if let Some(items) = lock
            .as_ref()
            .and_then(|v| v.get("packages"))
            .and_then(|v| v.as_object())
        {
            for (relative, expected) in items.iter().take(512) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let expected = expected.get("version").and_then(|v| v.as_str());
                let base = root.parent().unwrap_or(root);
                let actual = safe_file(root, base, &format!("{relative}/package.json"))
                    .and_then(|p| read_small(&p))
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                if let (Some(expected), Some(actual)) = (
                    expected,
                    actual.and_then(|v| {
                        v.get("version")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    }),
                ) {
                    audit.dependency_checked += 1;
                    if expected != actual {
                        changed(
                            audit,
                            format!(
                                "{relative}: installed metadata ожидает {expected}, package.json содержит {actual}"
                            ),
                        );
                    }
                } else {
                    audit.dependency_unknown += 1;
                }
            }
        }
        audit.dependency_unknown += 1;
        audit.findings.push("Node: сверены только версии установленных пакетов, локальные изменения остальных файлов не исключены".into());
    } else if resource.ecosystem == "Python" {
        let mut records = vec![];
        let mut bases = vec![root.join("Lib/site-packages")];
        if let Ok(entries) = fs::read_dir(root.join("lib")) {
            bases.extend(entries.flatten().map(|e| e.path().join("site-packages")));
        }
        for base in bases {
            if platform::plain_metadata(&base).is_err() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&base) {
                for entry in entries.flatten() {
                    if entry.path().extension().is_some_and(|e| e == "dist-info")
                        && platform::plain_metadata(&entry.path()).is_ok()
                    {
                        records.push((base.clone(), entry.path().join("RECORD")));
                    }
                }
            }
        }
        let mut remaining = 32 * 1024 * 1024u64;
        for (base, record) in records {
            let Some(text) = read_small(&record) else {
                audit.dependency_unknown += 1;
                continue;
            };
            for line in text.lines() {
                if cancel.load(Ordering::Relaxed) {
                    audit.dependency_unknown += 1;
                    return;
                }
                if audit.dependency_checked >= 512 || remaining == 0 {
                    audit.dependency_unknown += 1;
                    audit.findings.push("Предел проверки RECORD: 512 файлов / 32 МиБ на окружение; остальные файлы не проверены".into());
                    return;
                }
                let mut columns = line.rsplitn(3, ',');
                let _size = columns.next();
                let checksum = columns.next();
                let relative = columns.next();
                let (Some(relative), Some(checksum)) = (relative, checksum) else {
                    audit.dependency_unknown += 1;
                    continue;
                };
                let Some(encoded) = checksum.strip_prefix("sha256=") else {
                    audit.dependency_unknown += 1;
                    continue;
                };
                let relative = relative.trim_matches('"').replace("\"\"", "\"");
                let file = safe_file(root, &base, &relative);
                let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(encoded)
                    .ok();
                if let (Some(file), Some(expected)) = (file, expected) {
                    if let Some(actual) = digest(&file, &mut remaining, cancel) {
                        audit.dependency_checked += 1;
                        if expected != actual {
                            changed(
                                audit,
                                format!("{}: SHA256 не совпадает с установленным RECORD", relative),
                            );
                        }
                    } else {
                        audit.dependency_unknown += 1;
                    }
                } else {
                    audit.dependency_unknown += 1;
                }
            }
        }
        if audit.dependency_checked == 0 {
            audit.dependency_unknown += 1;
        }
        audit.findings.push("RECORD — локальная метадата установки, а не доверенный внешний эталон. Ручные файлы вне RECORD и совместное изменение RECORD не исключены".into());
    } else {
        audit.dependency_unknown += 1;
    }
}

pub fn associated_activity(report: &ScanReport, resource: &Resource) -> Vec<BuildActivity> {
    report
        .analysis
        .processes
        .processes
        .iter()
        .filter(|p| {
            p.paths.iter().any(|path| {
                path.starts_with(&resource.path)
                    || resource.path.starts_with(path)
                    || resource
                        .owners
                        .iter()
                        .chain(&resource.potential_consumers)
                        .any(|id| {
                            report.projects.iter().any(|project| {
                                &project.id == id
                                    && (path == &project.path || path.starts_with(&project.path))
                            })
                        })
            })
        })
        .cloned()
        .collect()
}

pub fn audit(report: &mut ScanReport, cancel: &AtomicBool) {
    audit_with_progress(report, cancel, |_, _| {});
}

pub fn audit_with_progress(
    report: &mut ScanReport,
    cancel: &AtomicBool,
    mut progress: impl FnMut(&Path, &'static str),
) {
    progress(Path::new(""), "Наблюдение процессов сборки");
    report.analysis.processes = observe_processes();
    let exe = analysis::git_executable();
    let mut tracked = BTreeMap::<String, Option<Vec<PathBuf>>>::new();
    for project in report
        .projects
        .iter()
        .filter(|p| p.git_common_dir.is_some())
    {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(&project.path, "Проверка отслеживаемых Git-файлов");
        let entries = exe
            .as_deref()
            .and_then(|exe| {
                analysis::git_read(exe, &project.path, &["ls-files", "-z", "--cached"], cancel).ok()
            })
            .and_then(|bytes| {
                bytes
                    .split(|b| *b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        std::str::from_utf8(s).map(|name| {
                            let p = project.path.join(name);
                            if platform::plain_metadata(&p).is_ok() {
                                platform::normalized(&p)
                            } else {
                                p
                            }
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .ok()
            });
        tracked.insert(project.id.clone(), entries);
    }
    report.analysis.audits.clear();
    for resource in &report.resources {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(&resource.path, "Проверка установленных данных");
        let mut audit = ResourceAudit {
            resource: resource.id.clone(),
            checked_at: now(),
            identity_matches: platform::stable_id(&resource.path) == resource.id
                && platform::plain_metadata(&resource.path).is_ok(),
            ..Default::default()
        };
        let mut known_git = false;
        let mut missing_git = false;
        for project in report
            .projects
            .iter()
            .filter(|p| resource.path.starts_with(&p.path) && p.git_common_dir.is_some())
        {
            match tracked.get(&project.id).and_then(|v| v.as_ref()) {
                Some(paths) => {
                    known_git = true;
                    for path in paths.iter().filter(|p| p.starts_with(&resource.path)) {
                        audit.tracked_count += 1;
                        if audit.tracked_examples.len() < 8 {
                            audit.tracked_examples.push(path.clone());
                        }
                    }
                }
                None => missing_git = true,
            }
        }
        audit.git_checked = known_git && !missing_git;
        audit.activity = associated_activity(report, resource);
        dependency_audit(resource, &mut audit, cancel);
        report.analysis.audits.push(audit);
    }
}

pub fn evaluate(
    report: &ScanReport,
    resource: &Resource,
    settings: &Settings,
    selected: Option<&std::collections::BTreeSet<String>>,
) -> Assessment {
    let mut level = Readiness::Candidate;
    let mut reasons = vec![];
    let mut add = |severity, text: String| {
        level = level.max(severity);
        reasons.push(text);
    };
    if resource.id.starts_with("path:") {
        add(
            Readiness::Review,
            "Физический ID ресурса не установлен; одного совпадения пути недостаточно".into(),
        );
    }
    if resource.protected(settings) {
        add(
            Readiness::Excluded,
            "Есть защита связанного проекта/пакета".into(),
        );
    }
    if !resource.in_scope || !resource.measurement.measured || !resource.measurement.complete {
        add(
            Readiness::Review,
            "Ресурс вне области или измерен не полностью".into(),
        );
    }
    if resource.kind == ResourceKind::Unverified {
        add(
            Readiness::Review,
            "Назначение хранилища и владелец не подтверждены".into(),
        );
    }
    if matches!(
        resource.kind,
        ResourceKind::SharedCache | ResourceKind::Dependencies
    ) {
        add(Readiness::Review,"Общее хранилище/окружение требует отдельной стратегии; восстановимость и все потребители не доказаны".into());
    }
    if !report.refreshed_resources.is_empty() {
        add(Readiness::Review,"Быстрый замер обновил размер; граф и Git-состояние относятся к предыдущей полной проверке".into());
    }
    let included = |class: &str| selected.is_none_or(|s| s.contains(class));
    for part in &resource.measurement.parts {
        if !included(&part.class) {
            continue;
        }
        if part.class == analysis::FINAL || part.class == analysis::SENSITIVE {
            add(
                Readiness::Excluded,
                format!(
                    "{}: {} — исключено из рекомендаций очистки",
                    part.class,
                    bytes(part.bytes)
                ),
            );
        } else if part.class == analysis::OTHER && resource.kind == ResourceKind::Build {
            add(
                Readiness::Review,
                "В выборе есть содержимое с неопределённым назначением".into(),
            );
        }
    }
    if selected.is_some_and(|s| s.is_empty()) {
        add(
            Readiness::Review,
            "Части для рассмотрения не выбраны".into(),
        );
    }
    let audit = report
        .analysis
        .audits
        .iter()
        .find(|a| a.resource == resource.id);
    if let Some(audit) = audit {
        if !audit.identity_matches {
            add(
                Readiness::Excluded,
                "Физический ID изменился или путь недоступен после измерения".into(),
            );
        }
        if audit.tracked_count > 0 {
            add(
                Readiness::Excluded,
                format!(
                    "Внутри ресурса есть {} отслеживаемых Git-файлов",
                    audit.tracked_count
                ),
            );
        }
        if audit.activity.iter().any(|p| p.active_build) {
            add(
                Readiness::Excluded,
                format!(
                    "На момент проверки обнаружены связанные процессы сборки: {}",
                    audit
                        .activity
                        .iter()
                        .map(|p| format!("{} PID {}", p.tool, p.pid))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        if audit.activity.iter().any(|p| !p.active_build) {
            add(
                Readiness::Review,
                "Есть связанный инструмент / фоновый daemon, активность сборки не подтверждена"
                    .into(),
            );
        }
        if audit.dependency_changed > 0 {
            add(
                Readiness::Excluded,
                format!(
                    "Обнаружены изменения метаданных/файлов зависимостей: {}",
                    audit.dependency_changed
                ),
            );
        }
        if !audit.git_checked && resource.kind != ResourceKind::Bytecode {
            add(
                Readiness::Review,
                "Отсутствие отслеживаемых Git-файлов не подтверждено".into(),
            );
        }
        if now().saturating_sub(audit.checked_at) > 1800 {
            add(
                Readiness::Review,
                "Проверке больше 30 минут; состояние могло измениться".into(),
            );
        }
    } else {
        add(
            Readiness::Review,
            "Проверка пригодности для этого снимка отсутствует".into(),
        );
    }
    if !report.analysis.processes.enumerated {
        add(Readiness::Review, "Наблюдение процессов недоступно".into());
    } else if report
        .analysis
        .processes
        .processes
        .iter()
        .any(|p| !p.exact_path)
    {
        add(
            Readiness::Review,
            "Есть инструменты сборки без установленного пути проекта; связь с ресурсом неизвестна"
                .into(),
        );
    }
    for id in resource.owners.iter().chain(&resource.potential_consumers) {
        if let Some(p) = report.projects.iter().find(|p| &p.id == id) {
            if crate::project_context::role(report, settings, id).auxiliary() {
                add(
                    Readiness::Review,
                    format!(
                        "{}: пример/сторонний/установленный пакет, требуется отдельная оценка",
                        p.name
                    ),
                );
            }
            for git in &report.analysis.git {
                if report
                    .projects
                    .iter()
                    .any(|root| root.id == git.project && p.path.starts_with(&root.path))
                    && (!git.checked || git.modified + git.staged + git.untracked > 0)
                {
                    add(
                        Readiness::Review,
                        format!(
                            "{}: Git-состояние неизвестно или есть локальные изменения",
                            p.name
                        ),
                    );
                    break;
                }
            }
        }
    }
    if reasons.is_empty() {
        reasons.push("Поддержанные промежуточные данные; препятствий в проверенном снимке не обнаружено. Это не разрешение на удаление.".into());
    }
    reasons.sort();
    reasons.dedup();
    Assessment { level, reasons }
}
