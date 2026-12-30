use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheLocation {
    pub name: String,
    pub path: PathBuf,
    pub ecosystem: String,
    pub explanation: String,
    pub verified_role: bool,
    pub enabled: bool,
    pub source_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub roots: Vec<PathBuf>,
    pub caches: Vec<CacheLocation>,
    pub excluded: Vec<PathBuf>,
    pub protected: BTreeSet<String>,
    pub max_depth: usize,
    pub workers: usize,
    pub inactive_days: u32,
    pub dark_mode: bool,
    pub budget_gib: u64,
    pub growth_alert_mib: u64,
    pub rescan_minutes: u32,
    pub bindings: Vec<ManualBinding>,
    pub resource_budgets: std::collections::BTreeMap<String, u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            roots: vec![],
            caches: vec![],
            excluded: vec![],
            protected: BTreeSet::new(),
            max_depth: 8,
            workers: 2,
            inactive_days: 30,
            dark_mode: false,
            budget_gib: 50,
            growth_alert_mib: 1024,
            rescan_minutes: 0,
            bindings: vec![],
            resource_budgets: Default::default(),
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("Неподдерживаемая версия настроек".into());
        }
        if !(1..=8).contains(&self.workers)
            || !(1..=3650).contains(&self.inactive_days)
            || self.rescan_minutes > 10080
        {
            return Err("Параметры проверки вне допустимых границ".into());
        }
        if self
            .roots
            .iter()
            .chain(self.excluded.iter())
            .chain(self.caches.iter().map(|c| &c.path))
            .any(|p| !p.is_absolute())
        {
            return Err("Пути должны быть абсолютными".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceKind {
    Build,
    Dependencies,
    SharedCache,
    ToolCache,
    Bytecode,
    Unverified,
}

impl ResourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "Результаты сборки",
            Self::Dependencies => "Установленные зависимости",
            Self::SharedCache => "Общий кэш",
            Self::ToolCache => "Кэш инструмента",
            Self::Bytecode => "Python bytecode",
            Self::Unverified => "Роль не подтверждена",
        }
    }
    pub fn impact(self) -> &'static str {
        match self {
            Self::Build => {
                "Потребуется пересборка. Здесь могут быть конечные бинарники и релизные файлы — их сохранность нужно проверить отдельно."
            }
            Self::Dependencies => {
                "Потребуется переустановка окружения. Возможны сеть, приватный реестр, локальные изменения и ручная настройка. Lockfile не гарантирует восстановление."
            }
            Self::SharedCache => {
                "Может потребоваться повторная загрузка пакетов или компиляция. Другие, не просканированные проекты также могут использовать это хранилище."
            }
            Self::Bytecode => {
                "Python обычно создаёт bytecode повторно при запуске. Это описание роли, а не разрешение на удаление."
            }
            Self::ToolCache => {
                "Инструмент повторно построит индексы или выполнит вычисления; следующий запуск может быть медленнее. Содержимое не проверено на ручные изменения."
            }
            Self::Unverified => {
                "Назначение и восстановимость не установлены. Пользовательское состояние может быть ценным."
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Measurement {
    pub logical_bytes: u64,
    pub files: u64,
    pub skipped: u64,
    pub errors: u64,
    pub complete: bool,
    pub measured: bool,
    pub last_modified: Option<i64>,
    pub review_paths: Vec<PathBuf>,
    #[serde(default)]
    pub parts: Vec<ResourcePart>,
    #[serde(default)]
    pub issues: Vec<Coverage>,
    #[serde(default)]
    pub links: Vec<Relation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub ecosystems: Vec<String>,
    pub markers: Vec<String>,
    pub git_common_dir: Option<PathBuf>,
    pub branch: Option<String>,
    pub git_activity: Option<i64>,
    pub workspace: Option<String>,
    pub workspace_patterns: Vec<String>,
    pub dependencies: Vec<PathBuf>,
    pub source: Measurement,
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Resource {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub ecosystem: String,
    pub kind: ResourceKind,
    pub owners: Vec<String>,
    pub potential_consumers: Vec<String>,
    #[serde(default)]
    pub protection_scope: Vec<String>,
    pub evidence: String,
    pub source_url: String,
    pub in_scope: bool,
    pub measurement: Measurement,
}

impl Resource {
    pub fn protected(&self, settings: &Settings) -> bool {
        self.owners
            .iter()
            .chain(self.potential_consumers.iter())
            .chain(self.protection_scope.iter())
            .any(|p| settings.protected.contains(p))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanReport {
    pub schema: u32,
    pub started: i64,
    pub finished: i64,
    pub elapsed_ms: u64,
    pub scope: String,
    pub cancelled: bool,
    pub projects: Vec<Project>,
    pub resources: Vec<Resource>,
    pub warnings: Vec<String>,
    pub visited_files: u64,
    pub unique_resource_bytes: u64,
    pub identity_unknown: u64,
    #[serde(default)]
    pub analysis: Analysis,
}

impl Default for ScanReport {
    fn default() -> Self {
        Self {
            schema: 2,
            started: now(),
            finished: 0,
            elapsed_ms: 0,
            scope: String::new(),
            cancelled: false,
            projects: vec![],
            resources: vec![],
            warnings: vec![],
            visited_files: 0,
            unique_resource_bytes: 0,
            identity_unknown: 0,
            analysis: Analysis::default(),
        }
    }
}

impl ScanReport {
    pub fn project_bytes(&self, id: &str) -> u64 {
        self.resources
            .iter()
            .filter(|r| r.owners.iter().any(|o| o == id))
            .map(|r| r.measurement.logical_bytes)
            .sum()
    }
    pub fn is_partial(&self) -> bool {
        self.cancelled
            || !self.warnings.is_empty()
            || self.analysis.coverage.iter().any(|c| c.incomplete)
            || self.analysis.coverage_omitted > 0
            || self.resources.iter().any(|r| !r.measurement.complete)
            || self.projects.iter().any(|p| !p.source.complete)
    }
}

pub fn bytes(value: u64) -> String {
    let units = ["Б", "КиБ", "МиБ", "ГиБ", "ТиБ"];
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < units.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} Б")
    } else {
        format!("{amount:.1} {}", units[unit])
    }
}

pub fn date(value: Option<i64>) -> String {
    value
        .and_then(|v| chrono::DateTime::from_timestamp(v, 0))
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%d.%m.%Y %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "Неизвестно".into())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ManualBinding {
    pub resource: String,
    pub project: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Analysis {
    pub groups: Vec<ProjectGroup>,
    pub edges: Vec<Relation>,
    pub git: Vec<GitState>,
    pub locks: Vec<LockState>,
    pub coverage: Vec<Coverage>,
    pub directories: u64,
    pub repeated: u64,
    pub coverage_omitted: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProjectGroup {
    pub id: String,
    pub name: String,
    pub members: Vec<String>,
    pub working_copies: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Relation {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub evidence: String,
    pub source: PathBuf,
    pub matches: u64,
    pub examples: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GitState {
    pub project: String,
    pub checked: bool,
    pub staged: u64,
    pub modified: u64,
    pub untracked: u64,
    pub commit: Option<i64>,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LockState {
    pub project: String,
    pub path: PathBuf,
    pub packages: usize,
    pub parsed: bool,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Coverage {
    pub path: PathBuf,
    pub reason: String,
    pub incomplete: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResourcePart {
    pub class: String,
    pub bytes: u64,
    pub files: u64,
    pub examples: Vec<PathBuf>,
}

impl ScanReport {
    pub fn record_coverage(&mut self, path: &std::path::Path, reason: &str, incomplete: bool) {
        if self.analysis.coverage.len() < 2000 {
            self.analysis.coverage.push(Coverage {
                path: path.into(),
                reason: reason.into(),
                incomplete,
            });
        } else {
            self.analysis.coverage_omitted += 1;
        }
    }
}
