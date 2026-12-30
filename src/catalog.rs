//! Inventory-only adaptation of pinned upstream rule catalogs. See docs/UPSTREAM_RULES.md
//! and THIRD_PARTY_NOTICES.md. No upstream cleanup code is embedded.
use crate::model::{CacheLocation, ResourceKind};
use std::path::{Path, PathBuf};

pub const KONDO: &str = "https://github.com/tbillington/kondo/blob/1d351ca80b3d3adfad9bbe7db872c27359190210/kondo-lib/src/lib.rs";
pub const BUILDS: &str = "https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/build_artifacts.toml";
pub const DEVELOPER: &str = "https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/developer.toml";
pub const AI: &str = "https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/ai_llm.toml";
pub const PYTHON: &str = "https://github.com/nandan-varma/purgeit/blob/cf10dd17db5fade48014992ee1d48c753fa65550/src/rules/catalog/python.ts";
pub const KUDU: &str = "https://github.com/AdventDevInc/kudu/blob/29f2d674d887d058457def55bf7a6d7d8245ab28/rules/win32/apps.json";
pub const AGENT: &str = "https://github.com/williamjeong2/agent-gc/blob/47703da3be3f3915e5aa920d3ab2eac4a2d0f13e/src/scanner.rs";

pub struct ArtifactRule {
    pub ecosystem: &'static str,
    pub name: &'static str,
    pub kind: ResourceKind,
    pub source: &'static str,
    pub inside_marker: Option<&'static str>,
}

// Every rule is gated by a recognized project ecosystem. Unlike some upstream
// catalogs, a generic directory called build/dist/target is never enough.
pub const ARTIFACTS: &[ArtifactRule] = &[
    ArtifactRule {
        ecosystem: "Rust",
        name: "target",
        kind: ResourceKind::Build,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: "node_modules",
        kind: ResourceKind::Dependencies,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".next",
        kind: ResourceKind::Build,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".nuxt",
        kind: ResourceKind::Build,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".svelte-kit",
        kind: ResourceKind::Build,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".turbo",
        kind: ResourceKind::ToolCache,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".parcel-cache",
        kind: ResourceKind::ToolCache,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".angular",
        kind: ResourceKind::ToolCache,
        source: KONDO,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Node.js",
        name: ".vite",
        kind: ResourceKind::ToolCache,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Python",
        name: ".venv",
        kind: ResourceKind::Dependencies,
        source: PYTHON,
        inside_marker: Some("pyvenv.cfg"),
    },
    ArtifactRule {
        ecosystem: "Python",
        name: "venv",
        kind: ResourceKind::Dependencies,
        source: PYTHON,
        inside_marker: Some("pyvenv.cfg"),
    },
    ArtifactRule {
        ecosystem: "Python",
        name: "__pycache__",
        kind: ResourceKind::Bytecode,
        source: PYTHON,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Python",
        name: ".pytest_cache",
        kind: ResourceKind::ToolCache,
        source: PYTHON,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Python",
        name: ".mypy_cache",
        kind: ResourceKind::ToolCache,
        source: PYTHON,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Python",
        name: ".ruff_cache",
        kind: ResourceKind::ToolCache,
        source: PYTHON,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Gradle",
        name: "build",
        kind: ResourceKind::Build,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Gradle",
        name: ".gradle",
        kind: ResourceKind::ToolCache,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Gradle",
        name: ".kotlin",
        kind: ResourceKind::ToolCache,
        source: BUILDS,
        inside_marker: None,
    },
    ArtifactRule {
        ecosystem: "Gradle",
        name: ".cxx",
        kind: ResourceKind::Build,
        source: BUILDS,
        inside_marker: None,
    },
];

pub fn skip_discovery(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".svn" | ".hg" | ".idea" | ".vs" | "node_modules"
    )
}

/// Recognize a cache by a tool-specific layout, including other users/custom roots.
pub fn discover_cache(path: &Path) -> Option<CacheLocation> {
    let name = path.file_name()?.to_str()?;
    let parent = path.parent()?.file_name()?.to_str()?.to_ascii_lowercase();
    let (eco, title, source) = match (parent.as_str(), name) {
        ("install", "cache") if path.parent()?.parent()?.file_name()?.to_str()? == ".bun" => {
            ("Node.js", "Bun install cache", DEVELOPER)
        }
        ("registry", "cache" | "src")
            if path.parent()?.parent()?.file_name()?.to_str()? == ".cargo" =>
        {
            ("Rust", "Cargo registry", DEVELOPER)
        }
        (".gradle", "caches") => ("Gradle", "Gradle cache", DEVELOPER),
        ("wrapper", "dists") if path.parent()?.parent()?.file_name()?.to_str()? == ".gradle" => {
            ("Gradle", "Gradle wrapper", DEVELOPER)
        }
        (_, "_cacache") if path.join("content-v2").is_dir() => {
            ("Node.js", "npm content cache", KUDU)
        }
        ("pnpm", "store") => ("Node.js", "pnpm store", KUDU),
        ("pip", "Cache" | "cache")
            if path.join("wheels").is_dir() || path.join("http-v2").is_dir() =>
        {
            ("Python", "pip cache", KUDU)
        }
        ("uv", "cache") if path.join("CACHEDIR.TAG").is_file() => ("Python", "uv cache", DEVELOPER),
        _ => return None,
    };
    Some(CacheLocation { name: title.into(), path: path.into(), ecosystem: eco.into(), explanation: "Распознана специфичная структура хранилища инструмента; правила закреплены за upstream-каталогом".into(), verified_role: true, enabled: true, source_url: source.into() })
}

pub fn review_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let example = matches!(
        name.as_str(),
        ".env.example" | ".env.sample" | ".env.template" | ".env.test"
    );
    (!example && (name == ".env" || name.starts_with(".env.")))
        || matches!(name.as_str(), "uploads" | "secrets" | "certificates")
        || [
            ".db",
            ".sqlite",
            ".sqlite3",
            ".key",
            ".pem",
            ".keystore",
            ".jks",
            ".apk",
            ".aab",
            ".msix",
        ]
        .iter()
        .any(|ext| name.ends_with(ext))
}

pub fn cache_catalog(home: &Path, local: &Path, roaming: &Path) -> Vec<CacheLocation> {
    let cargo = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    let gradle = std::env::var_os("GRADLE_USER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".gradle"));
    let mut list = Vec::new();
    let mut add = |name: &str,
                   path: PathBuf,
                   ecosystem: &str,
                   source: &str,
                   verified_role: bool,
                   explanation: &str| {
        if path.is_absolute() && path.exists() {
            list.push(CacheLocation {
                name: name.into(),
                path,
                ecosystem: ecosystem.into(),
                explanation: explanation.into(),
                verified_role,
                enabled: false,
                source_url: source.into(),
            });
        }
    };
    for (name, relative) in [
        ("Cargo · архивы пакетов", "registry/cache"),
        ("Cargo · исходники пакетов", "registry/src"),
        ("Cargo · Git-зависимости", "git/checkouts"),
    ] {
        add(
            name,
            cargo.join(relative),
            "Rust",
            DEVELOPER,
            true,
            "Кэш Cargo. Известны только потенциальные потребители среди найденных Rust-проектов; toolchain и настройки не сканируются.",
        );
    }
    add(
        "Bun · загруженные пакеты",
        home.join(".bun/install/cache"),
        "Node.js",
        DEVELOPER,
        true,
        "Кэш Bun из upstream developer; пакеты внутри не считаются отдельными проектами. Пакетные связи Bun пока неизвестны.",
    );
    let go = std::env::var_os("GOPATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("go"));
    add(
        "Go · загрузки модулей",
        go.join("pkg/mod/cache"),
        "Go",
        DEVELOPER,
        true,
        "Точный download cache из upstream; это не весь pkg/mod и не исходники Go-проектов. Граф Go не реализован.",
    );
    add(
        "Gradle · зависимости и сборки",
        gradle.join("caches"),
        "Gradle",
        DEVELOPER,
        true,
        "Общий Gradle cache: повторная загрузка, transforms и компиляция. SDK и ключи подписи не входят в область.",
    );
    add(
        "Gradle · дистрибутивы",
        gradle.join("wrapper/dists"),
        "Gradle",
        DEVELOPER,
        true,
        "Версии Gradle, загружаемые wrapper. Другие проекты также могут их использовать.",
    );
    let npm = std::env::var_os("npm_config_cache")
        .map(PathBuf::from)
        .unwrap_or_else(|| local.join("npm-cache"));
    add(
        "npm · пакеты",
        npm.join("_cacache"),
        "Node.js",
        KUDU,
        true,
        "Загруженные пакеты npm. Пользовательская .npmrc и её токены не читаются.",
    );
    add(
        "pnpm · store",
        local.join("pnpm/store"),
        "Node.js",
        KUDU,
        true,
        "Общее хранилище pnpm. Hard links учитываются в общем логическом объёме; полный граф потребителей неизвестен.",
    );
    add(
        "Yarn · cache",
        local.join("Yarn/Cache"),
        "Node.js",
        DEVELOPER,
        true,
        "Загруженные пакеты Yarn; после очистки возможна сеть.",
    );
    add(
        "pip · cache",
        local.join("pip/Cache"),
        "Python",
        KUDU,
        true,
        "Загруженные wheels и исходники pip; окружения не входят в этот путь.",
    );
    add(
        "uv · cache",
        local.join("uv/cache"),
        "Python",
        DEVELOPER,
        true,
        "Общий кэш uv; это не виртуальные окружения проектов.",
    );
    add(
        "Codex · cache",
        home.join(".codex/cache"),
        "Codex",
        KUDU,
        true,
        "Метаданные приложения и коннекторов. Сессии, память, вложения, настройки, плагины и runtimes не входят в область.",
    );
    add(
        "Codex · временные файлы",
        home.join(".codex/tmp"),
        "Codex",
        AI,
        false,
        "Путь отмечен upstream как временный, но может содержать рабочие данные. Только инвентаризация, восстановимость не установлена.",
    );
    add(
        "Claude Code · cache",
        home.join(".claude/cache"),
        "Claude",
        KUDU,
        true,
        "Точный cache leaf. История, projects, checkpoints, plugins и shell snapshots не сканируются.",
    );
    for (name, ecosystem) in [
        ("Cursor", "Cursor"),
        ("Codex", "Codex"),
        ("Claude", "Claude"),
    ] {
        for leaf in ["Cache/Cache_Data", "Code Cache", "GPUCache", "CachedData"] {
            add(
                &format!("{name} · {leaf}"),
                roaming.join(name).join(leaf),
                ecosystem,
                KUDU,
                true,
                "Точный каталог кэша из Windows-каталога Kudu. Состояние аккаунта, Local Storage и IndexedDB исключены. Сброс compiled/GPU cache замедлит следующий запуск.",
            );
        }
    }
    // Store package identities are discovered, never pinned to a package version.
    if let Ok(packages) = std::fs::read_dir(local.join("Packages")) {
        for package in packages.flatten() {
            let name = package.file_name().to_string_lossy().to_string();
            if name.starts_with("OpenAI.Codex_") {
                for leaf in ["Cache/Cache_Data", "Code Cache", "GPUCache"] {
                    add(
                        &format!("Codex Store · {leaf}"),
                        package.path().join("LocalCache/Roaming/Codex").join(leaf),
                        "Codex",
                        KUDU,
                        true,
                        "Известный cache leaf в обнаруженном Store-пакете Codex; пользовательские хранилища не сканируются.",
                    );
                }
            }
        }
    }
    list
}

pub fn available_caches() -> Vec<CacheLocation> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData/Local"));
    let roaming = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData/Roaming"));
    cache_catalog(&home, &local, &roaming)
}
