use crate::{
    model::{ScanReport, Settings},
    platform,
};
use rusqlite::{Connection, params};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Store {
    pub directory: PathBuf,
    connection: Connection,
    _lock: fs::File,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub id: i64,
    pub started: i64,
    pub projects: usize,
    pub resources: usize,
    pub bytes: u64,
    pub status: String,
    pub elapsed_ms: u64,
    pub mode: String,
}

impl Store {
    pub fn open(directory: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        let lock = options.open(directory.join("state.lock")).map_err(|e| {
            format!("Не удалось заблокировать хранилище (возможно, оно открыто в другом окне): {e}")
        })?;
        let connection =
            Connection::open(directory.join("index.sqlite3")).map_err(|e| e.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(|e| e.to_string())?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if version > 1 {
            return Err("Индекс создан более новой версией приложения".into());
        }
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS scans(id INTEGER PRIMARY KEY, started INTEGER NOT NULL, finished INTEGER NOT NULL, cancelled INTEGER NOT NULL, partial INTEGER NOT NULL, report TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS samples(scan_id INTEGER NOT NULL REFERENCES scans(id) ON DELETE CASCADE, resource_id TEXT NOT NULL, logical_bytes INTEGER NOT NULL, PRIMARY KEY(scan_id, resource_id));
            PRAGMA user_version=1;").map_err(|e| e.to_string())?;
        Ok(Self {
            directory,
            connection,
            _lock: lock,
        })
    }

    pub fn read_settings(directory: &Path) -> Result<Settings, String> {
        let path = directory.join("config.toml");
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Settings::default());
            }
            Err(error) => return Err(error.to_string()),
        };
        let settings: Settings =
            toml::from_str(&text).map_err(|e| format!("Ошибка config.toml: {e}"))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), String> {
        settings.validate()?;
        let text = toml::to_string_pretty(settings).map_err(|e| e.to_string())?;
        platform::atomic_write(&self.directory.join("config.toml"), text.as_bytes())
            .map_err(|e| e.to_string())
    }

    pub fn save_scan(&mut self, report: &ScanReport) -> Result<(), String> {
        let json = serde_json::to_string(report).map_err(|e| e.to_string())?;
        let transaction = self.connection.transaction().map_err(|e| e.to_string())?;
        transaction.execute("INSERT INTO scans(started,finished,cancelled,partial,report) VALUES(?1,?2,?3,?4,?5)", params![report.started, report.finished, report.cancelled, report.is_partial(), json]).map_err(|e| e.to_string())?;
        let id = transaction.last_insert_rowid();
        for resource in &report.resources {
            transaction
                .execute(
                    "INSERT INTO samples(scan_id,resource_id,logical_bytes) VALUES(?1,?2,?3)",
                    params![id, resource.id, resource.measurement.logical_bytes as i64],
                )
                .map_err(|e| e.to_string())?;
        }
        // Only our local index is retained/pruned. No scanned files are modified.
        transaction.execute("DELETE FROM scans WHERE id NOT IN (SELECT id FROM scans ORDER BY id DESC LIMIT 30) AND id != COALESCE((SELECT MAX(id) FROM scans WHERE cancelled=0 AND partial=0),-1)", []).map_err(|e| e.to_string())?;
        transaction.commit().map_err(|e| e.to_string())
    }

    pub fn latest(&self) -> Result<Option<ScanReport>, String> {
        let mut query = self
            .connection
            .prepare("SELECT report FROM scans WHERE cancelled=0 ORDER BY id DESC LIMIT 1")
            .map_err(|e| e.to_string())?;
        let mut rows = query.query([]).map_err(|e| e.to_string())?;
        match rows.next().map_err(|e| e.to_string())? {
            Some(row) => {
                let json: String = row.get(0).map_err(|e| e.to_string())?;
                serde_json::from_str(&json)
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
            None => Ok(None),
        }
    }

    pub fn history(&self) -> Result<Vec<HistoryEntry>, String> {
        let mut query = self
            .connection
            .prepare("SELECT id,report FROM scans ORDER BY id DESC LIMIT 30")
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut history = vec![];
        for row in rows {
            let (id, json) = row.map_err(|e| e.to_string())?;
            let report: ScanReport = serde_json::from_str(&json).map_err(|e| e.to_string())?;
            history.push(HistoryEntry {
                id,
                mode: if report.refreshed_resources.is_empty() {
                    "Полный проход".into()
                } else {
                    format!(
                        "Быстрый замер: {} ресурсов",
                        report.refreshed_resources.len()
                    )
                },
                started: report.started,
                projects: report.projects.len(),
                resources: report.resources.len(),
                bytes: report.unique_resource_bytes,
                elapsed_ms: report.elapsed_ms,
                status: if report.cancelled {
                    "Отменено"
                } else if report.is_partial() {
                    "Частично"
                } else {
                    "Завершено"
                }
                .into(),
            });
        }
        Ok(history)
    }

    pub fn timeline(&self) -> Result<Vec<crate::insights::Snapshot>, String> {
        let mut query = self
            .connection
            .prepare("SELECT id,report FROM scans ORDER BY id DESC LIMIT 31")
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut result = vec![];
        for row in rows {
            let (id, json) = row.map_err(|e| e.to_string())?;
            let report: ScanReport = serde_json::from_str(&json).map_err(|e| e.to_string())?;
            result.push(crate::insights::Snapshot::from_report(id, &report));
        }
        Ok(result)
    }

    pub fn load(&self, id: i64) -> Result<ScanReport, String> {
        let json: String = self
            .connection
            .query_row("SELECT report FROM scans WHERE id=?1", [id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        serde_json::from_str(&json).map_err(|e| e.to_string())
    }

    pub fn baseline(&self, current: &ScanReport) -> Result<Option<ScanReport>, String> {
        self.baseline_before(current, i64::MAX)
    }

    pub fn baseline_before(
        &self,
        current: &ScanReport,
        upper_id: i64,
    ) -> Result<Option<ScanReport>, String> {
        for entry in self.history()? {
            if entry.id >= upper_id {
                continue;
            }
            let report = self.load(entry.id)?;
            if report.scope == current.scope && report.schema == current.schema && !report.cancelled
            {
                return Ok(Some(report));
            }
        }
        Ok(None)
    }

    pub fn migrate_settings(
        &self,
        settings: &mut Settings,
        current: &ScanReport,
    ) -> Result<bool, String> {
        // The last legacy scan may have omitted a protected nested project. Consult
        // all retained snapshots, not only the immediately preceding scope.
        let mut query = self
            .connection
            .prepare("SELECT report FROM scans ORDER BY id DESC")
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut changed = false;
        for row in rows {
            let old: ScanReport = serde_json::from_str(&row.map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            changed |= crate::analysis::migrate_legacy_settings(settings, &old, current);
        }
        Ok(changed)
    }
}
