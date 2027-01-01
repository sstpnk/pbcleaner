//! Static manifest interpretation; never runs a package manager or project script.
use crate::{model::*, platform, scanner::read_small};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

fn manifest(path: &Path) -> Option<toml::Value> {
    read_small(path)?.parse().ok()
}
fn path(base: &Path, value: &str) -> PathBuf {
    let p = base.join(value);
    platform::resolve_directory(&p).unwrap_or(p)
}

pub fn workspace_manifest(project: &Project) -> Option<(PathBuf, toml::Value)> {
    let value = manifest(&project.path.join("Cargo.toml"))?;
    if let Some(explicit) = value
        .get("package")
        .and_then(|v| v.get("workspace"))
        .and_then(toml::Value::as_str)
    {
        let root = path(&project.path, explicit);
        let v = manifest(&root.join("Cargo.toml"))?;
        return v.get("workspace").is_some().then_some((root, v));
    }
    for ancestor in project.path.ancestors() {
        if let Some(value) = manifest(&ancestor.join("Cargo.toml"))
            && let Some(workspace) = value.get("workspace")
        {
            let relative = project
                .path
                .strip_prefix(ancestor)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            if workspace
                .get("exclude")
                .and_then(toml::Value::as_array)
                .is_some_and(|xs| {
                    xs.iter()
                        .filter_map(toml::Value::as_str)
                        .any(|s| glob::Pattern::new(s).is_ok_and(|g| g.matches(&relative)))
                })
            {
                return None;
            }
            return Some((ancestor.into(), value));
        }
    }
    None
}

fn declarations<'a>(value: &'a toml::Value, out: &mut Vec<(&'a str, &'a toml::Value)>) {
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = value.get(key).and_then(toml::Value::as_table) {
            out.extend(deps.iter().map(|(n, v)| (n.as_str(), v)));
        }
    }
    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            declarations(target, out);
        }
    }
}

pub fn inherited_dependencies(project: &Project) -> Vec<(String, PathBuf, PathBuf)> {
    let Some(value) = manifest(&project.path.join("Cargo.toml")) else {
        return vec![];
    };
    let Some((root, workspace)) = workspace_manifest(project) else {
        return vec![];
    };
    let Some(shared) = workspace
        .get("workspace")
        .and_then(|v| v.get("dependencies"))
    else {
        return vec![];
    };
    let mut declared = vec![];
    declarations(&value, &mut declared);
    declared
        .into_iter()
        .filter(|(_, v)| v.get("workspace").and_then(toml::Value::as_bool) == Some(true))
        .filter_map(|(name, _)| {
            let dependency = shared.get(name)?;
            let relative = dependency.get("path")?.as_str()?;
            Some((name.into(), path(&root, relative), root.join("Cargo.toml")))
        })
        .collect()
}

pub fn prepare_cargo(project: &mut Project) {
    for (name, dependency, source) in inherited_dependencies(project) {
        if !project.dependencies.contains(&dependency) {
            project.dependencies.push(dependency);
        }
        project.notices.push(format!(
            "Cargo {name}: наследование workspace.dependencies из {}",
            source.display()
        ));
    }
    if let Some((root, _)) = workspace_manifest(project)
        && root != project.path
        && project.workspace.is_none()
    {
        project
            .notices
            .push(format!("Объявленный Cargo workspace: {}", root.display()));
    }
}

pub fn resolve_members(projects: &mut [Project]) {
    let parents: Vec<_> = projects
        .iter()
        .map(|p| {
            workspace_manifest(p).and_then(|(path, _)| {
                projects
                    .iter()
                    .find(|r| r.path == path && r.id != p.id)
                    .map(|r| r.id.clone())
            })
        })
        .collect();
    for (project, parent) in projects.iter_mut().zip(parents) {
        if parent.is_some() {
            project.workspace = parent;
        }
    }
    let remaps: Vec<_> = projects
        .iter()
        .flat_map(|p| {
            gradle_remaps(p)
                .into_iter()
                .map(|(target, source)| (p.id.clone(), target, source))
        })
        .collect();
    for (owner, target, source) in remaps {
        if let Some(module) = projects
            .iter_mut()
            .find(|p| p.path == target && p.id != owner)
        {
            module.workspace = Some(owner);
            module
                .notices
                .push(format!("projectDir модуля объявлен в {}", source.display()));
        }
    }
}

fn gradle_remaps(project: &Project) -> Vec<(PathBuf, PathBuf)> {
    static REMAP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"project\(\s*["'][^"']+["']\s*\)\.projectDir\s*=\s*file\(\s*["']([^"'$]+)["']"#,
        )
        .unwrap()
    });
    let mut result = vec![];
    for file in ["settings.gradle.kts", "settings.gradle"] {
        let source = project.path.join(file);
        if let Some(text) = read_small(&source) {
            for c in REMAP.captures_iter(&crate::analysis::gradle_without_comments(&text)) {
                result.push((path(&project.path, &c[1]), source.clone()));
            }
        }
    }
    result
}

fn accessor(name: &str) -> String {
    name.replace(['-', '_'], ".")
}
pub fn gradle_root(project: &Project) -> &Path {
    project
        .path
        .ancestors()
        .find(|p| p.join("settings.gradle.kts").is_file() || p.join("settings.gradle").is_file())
        .unwrap_or(&project.path)
}

/// (coordinates, version, catalog), only aliases actually referenced by dependency declarations.
pub fn gradle_catalog_packages(project: &Project) -> Vec<(String, String, PathBuf)> {
    let root = gradle_root(project);
    let catalog_path = root.join("gradle/libs.versions.toml");
    let Some(catalog) = manifest(&catalog_path) else {
        return vec![];
    };
    let Some(libraries) = catalog.get("libraries").and_then(toml::Value::as_table) else {
        return vec![];
    };
    static USE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:implementation|api|compileOnly|runtimeOnly|testImplementation|androidTestImplementation|classpath|kapt|ksp|annotationProcessor)\s*\(?\s*(?:platform\s*\(\s*)?libs\.([a-zA-Z0-9_.]+)").unwrap()
    });
    let mut aliases = BTreeSet::new();
    for file in ["build.gradle.kts", "build.gradle"] {
        let Some(text) = read_small(&project.path.join(file)) else {
            continue;
        };
        for c in USE.captures_iter(&crate::analysis::gradle_without_comments(&text)) {
            let name = &c[1];
            if let Some(bundle) = name.strip_prefix("bundles.") {
                if let Some(bundles) = catalog.get("bundles").and_then(toml::Value::as_table) {
                    for (n, values) in bundles {
                        if accessor(n) == bundle
                            && let Some(values) = values.as_array()
                        {
                            aliases.extend(
                                values.iter().filter_map(toml::Value::as_str).map(accessor),
                            );
                        }
                    }
                }
            } else {
                aliases.insert(name.to_string());
            }
        }
    }
    let mut result = vec![];
    for (alias, library) in libraries {
        if !aliases.contains(&accessor(alias)) {
            continue;
        }
        let parsed = if let Some(s) = library.as_str() {
            let c: Vec<_> = s.split(':').collect();
            (c.len() == 3).then(|| (format!("{}:{}", c[0], c[1]), c[2].to_string()))
        } else {
            let module = library
                .get("module")
                .and_then(toml::Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    Some(format!(
                        "{}:{}",
                        library.get("group")?.as_str()?,
                        library.get("name")?.as_str()?
                    ))
                });
            let v = library.get("version");
            let version = v.and_then(toml::Value::as_str).or_else(|| {
                let reference = v?.get("ref")?.as_str()?;
                catalog.get("versions")?.get(reference)?.as_str()
            });
            module.zip(version.map(str::to_string))
        };
        if let Some((module, version)) = parsed
            && !version.contains(['+', '[', ']', '(', ')', '{', '$'])
            && !version.starts_with("latest.")
        {
            result.push((module, version, catalog_path.clone()));
        }
    }
    result
}

pub fn classify(report: &ScanReport, p: &Project) -> ProjectContext {
    let installed = report.resources.iter().find(|r| {
        matches!(
            r.kind,
            ResourceKind::Dependencies | ResourceKind::SharedCache
        ) && p.path.starts_with(&r.path)
    });
    let components: Vec<_> = p
        .path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let nearest = report
        .projects
        .iter()
        .filter(|a| a.path != p.path && p.path.starts_with(&a.path))
        .max_by_key(|a| a.path.components().count());
    let relative = nearest
        .and_then(|a| p.path.strip_prefix(&a.path).ok())
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let (role, evidence, source) = if let Some(resource) = installed {
        (
            ProjectRole::Installed,
            "Манифест внутри подтверждённого окружения / хранилища пакетов",
            resource.path.clone(),
        )
    } else if components
        .iter()
        .any(|c| matches!(c.as_str(), "node_modules" | "site-packages"))
    {
        (
            ProjectRole::Installed,
            "Расположение внутри node_modules / site-packages",
            p.path.clone(),
        )
    } else if p.git_common_dir.is_some() {
        (
            ProjectRole::Working,
            "Найдена собственная Git-копия; это не доказывает текущую активность",
            p.path.join(".git"),
        )
    } else if components.iter().any(|c| {
        matches!(
            c.as_str(),
            "third_party" | "third-party" | "vendor" | "vendored"
        )
    }) && let Some(parent) = nearest
    {
        (
            ProjectRole::Vendored,
            "Вложенный манифест в дереве сторонних исходников; назначение можно уточнить вручную",
            parent.path.clone(),
        )
    } else if relative.iter().any(|c| {
        matches!(
            c.as_str(),
            "example"
                | "examples"
                | "sample"
                | "samples"
                | "demo"
                | "demos"
                | "test"
                | "tests"
                | "fixtures"
                | "testdata"
                | "perf"
        )
    }) {
        (
            ProjectRole::Example,
            "Вложенный манифест в examples/tests/demo/fixtures; это контекст пути, а не оценка ценности",
            nearest.unwrap().path.clone(),
        )
    } else if p.workspace.is_some() {
        (
            ProjectRole::Workspace,
            "Пакет объявленного workspace",
            p.path.clone(),
        )
    } else if let Some(parent) = nearest {
        (
            ProjectRole::Nested,
            "Вложенный пакет логического проекта",
            parent.path.clone(),
        )
    } else {
        (
            ProjectRole::Candidate,
            "Найден манифест; собственная Git-копия и назначение не подтверждены",
            p.path.clone(),
        )
    };
    ProjectContext {
        project: p.id.clone(),
        role,
        evidence: evidence.into(),
        source,
    }
}

pub fn role(report: &ScanReport, settings: &Settings, id: &str) -> ProjectRole {
    settings
        .project_roles
        .get(id)
        .copied()
        .or_else(|| {
            report
                .analysis
                .contexts
                .iter()
                .find(|c| c.project == id)
                .map(|c| c.role)
        })
        .unwrap_or_default()
}

pub fn finish(report: &mut ScanReport) {
    report.analysis.contexts = report
        .projects
        .iter()
        .map(|p| classify(report, p))
        .collect();
    for project in report.projects.clone() {
        for (target, source) in gradle_remaps(&project) {
            let to = report
                .projects
                .iter()
                .find(|p| p.path == target)
                .map(|p| p.id.clone())
                .unwrap_or_else(|| format!("path:{}", target.display()));
            report.analysis.edges.push(Relation {
                from: project.id.clone(),
                to,
                kind: "Путь модуля Gradle".into(),
                source,
                evidence: "Литерал project(...).projectDir = file(...); script не выполнялся"
                    .into(),
                ..Default::default()
            });
        }
        for (name, target, source) in inherited_dependencies(&project) {
            let to = report
                .projects
                .iter()
                .find(|p| p.path == target)
                .map(|p| p.id.clone())
                .unwrap_or_else(|| format!("path:{}", target.display()));
            report.analysis.edges.push(Relation {
                from: project.id.clone(),
                to,
                kind: "Наследование зависимости Cargo".into(),
                evidence: format!("{name}: workspace = true; path относительно корня workspace"),
                source,
                ..Default::default()
            });
        }
        let packages = gradle_catalog_packages(&project);
        if let Some((_, _, source)) = packages.first() {
            report.analysis.edges.push(Relation { from: project.id.clone(), to: format!("path:{}",source.display()), kind: "Версионный каталог Gradle".into(), evidence: "Только aliases/bundles, использованные в dependencies; объявленная версия может отличаться от разрешённой Gradle".into(), source: source.clone(), matches: packages.len() as u64, examples: packages.iter().take(8).map(|(m,v,_)|format!("{m}:{v}")).collect() });
        }
    }
}
