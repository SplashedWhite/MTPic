use crate::{
    DeviceSummary, ImportFailure, ImportRecord, ImportState, JobState, MediaKind, MediaObject,
};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("Windows LOCALAPPDATA is unavailable")]
    MissingLocalAppData,
    #[error("failed to create application data directory {path}: {source}")]
    CreateDirectory {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("filesystem recovery failed for {path}: {source}")]
    RecoveryIo {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    MarkedCompleted(PathBuf),
    RemovedPartial(PathBuf),
    ResetPlanned(PathBuf),
}

pub struct Database {
    connection: Mutex<Connection>,
    path: PathBuf,
}

impl Database {
    pub fn open_default() -> Result<Self, DatabaseError> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or(DatabaseError::MissingLocalAppData)?;
        Self::open(local_app_data.join("MTPic").join("mtpic.sqlite"))
    }

    pub fn open(path: impl Into<PathBuf>) -> Result<Self, DatabaseError> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| DatabaseError::CreateDirectory {
                path: parent.to_owned(),
                source,
            })?;
        }
        let connection = Connection::open(&path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn upsert_device(&self, device: &DeviceSummary) -> Result<(), DatabaseError> {
        let now = unix_ms();
        self.connection.lock().execute(
            "INSERT INTO devices (
                device_key, pnp_id, friendly_name, manufacturer, model, serial_number, last_seen_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(device_key) DO UPDATE SET
                pnp_id=excluded.pnp_id,
                friendly_name=excluded.friendly_name,
                manufacturer=excluded.manufacturer,
                model=excluded.model,
                serial_number=excluded.serial_number,
                last_seen_ms=excluded.last_seen_ms",
            params![
                device.key,
                device.pnp_id,
                device.friendly_name,
                device.manufacturer,
                device.model,
                device.serial_number,
                now,
            ],
        )?;
        Ok(())
    }

    pub fn create_job(
        &self,
        job_id: &str,
        device_key: &str,
        destination_root: &Path,
        total_files: u64,
        total_bytes: u64,
    ) -> Result<(), DatabaseError> {
        self.connection.lock().execute(
            "INSERT INTO jobs (
                job_id, device_key, destination_root, state, total_files, total_bytes, started_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                job_id,
                device_key,
                destination_root.to_string_lossy(),
                JobState::Importing.as_db_str(),
                total_files as i64,
                total_bytes as i64,
                unix_ms(),
            ],
        )?;
        Ok(())
    }

    pub fn update_job_state(
        &self,
        job_id: &str,
        state: JobState,
        completed_files: u64,
        completed_bytes: u64,
        failed_files: u64,
        message: Option<&str>,
    ) -> Result<(), DatabaseError> {
        let finished = matches!(
            state,
            JobState::Completed | JobState::Cancelled | JobState::Error
        )
        .then(unix_ms);
        self.connection.lock().execute(
            "UPDATE jobs SET state=?2, completed_files=?3, completed_bytes=?4,
                failed_files=?5, message=?6, finished_ms=COALESCE(?7, finished_ms)
             WHERE job_id=?1",
            params![
                job_id,
                state.as_db_str(),
                completed_files as i64,
                completed_bytes as i64,
                failed_files as i64,
                message,
                finished,
            ],
        )?;
        Ok(())
    }

    pub fn begin_transfer(
        &self,
        job_id: &str,
        media: &MediaObject,
        destination: &Path,
        temp_path: &Path,
    ) -> Result<i64, DatabaseError> {
        let connection = self.connection.lock();
        connection.execute(
            "INSERT INTO media_records (
                job_id, device_key, storage_key, persistent_id, object_id, relative_path,
                original_file_name, media_kind, source_size, modified_ms, created_ms,
                destination_path, temp_path, state, started_ms
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
             )",
            params![
                job_id,
                media.device_key,
                media.storage_key,
                media.persistent_id,
                media.object_id,
                media.relative_path,
                media.original_file_name,
                media_kind_str(media.kind),
                media.size.map(|value| value as i64),
                media.modified_unix_ms,
                media.created_unix_ms,
                destination.to_string_lossy(),
                temp_path.to_string_lossy(),
                ImportState::Transferring.as_db_str(),
                unix_ms(),
            ],
        )?;
        Ok(connection.last_insert_rowid())
    }

    pub fn complete_transfer(&self, record_id: i64, actual_size: u64) -> Result<(), DatabaseError> {
        self.connection.lock().execute(
            "UPDATE media_records SET state=?2, actual_size=?3, temp_path=NULL,
                last_error=NULL, completed_ms=?4 WHERE record_id=?1",
            params![
                record_id,
                ImportState::Completed.as_db_str(),
                actual_size as i64,
                unix_ms(),
            ],
        )?;
        Ok(())
    }

    pub fn fail_transfer(&self, record_id: i64, message: &str) -> Result<(), DatabaseError> {
        self.connection.lock().execute(
            "UPDATE media_records SET state=?2, last_error=?3, temp_path=NULL WHERE record_id=?1",
            params![record_id, ImportState::Failed.as_db_str(), message],
        )?;
        Ok(())
    }

    pub fn reset_transfer(&self, record_id: i64) -> Result<(), DatabaseError> {
        self.connection.lock().execute(
            "UPDATE media_records SET state='planned', temp_path=NULL, last_error=NULL
             WHERE record_id=?1",
            [record_id],
        )?;
        Ok(())
    }

    pub fn record_failure(&self, failure: &ImportFailure) -> Result<(), DatabaseError> {
        self.connection.lock().execute(
            "INSERT INTO failures (
                job_id, object_id, source_path, operation, error_code, message,
                retryable, attempts, created_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                failure.job_id,
                failure.object_id,
                failure.source_path,
                failure.operation,
                failure.error_code,
                failure.message,
                failure.retryable,
                failure.attempts,
                unix_ms(),
            ],
        )?;
        Ok(())
    }

    pub fn completed_candidates(
        &self,
        media: &MediaObject,
        destination_root: &Path,
    ) -> Result<Vec<ImportRecord>, DatabaseError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "SELECT media_records.record_id, media_records.job_id, media_records.device_key,
                    media_records.storage_key, media_records.persistent_id,
                    media_records.object_id, media_records.relative_path,
                    media_records.original_file_name, media_records.media_kind,
                    media_records.source_size, media_records.modified_ms,
                    media_records.created_ms, media_records.destination_path,
                    media_records.temp_path, media_records.state, media_records.actual_size,
                    media_records.last_error, jobs.destination_root
             FROM media_records
             INNER JOIN jobs ON jobs.job_id=media_records.job_id
             WHERE media_records.device_key=?1 AND media_records.state='completed'
               AND ((media_records.persistent_id IS NOT NULL
                     AND media_records.persistent_id=?2)
                    OR (media_records.storage_key=?3
                        AND lower(replace(media_records.relative_path, '\\', '/'))=?4))
             ORDER BY media_records.completed_ms DESC",
        )?;
        let normalized_path = crate::normalize_source_path(&media.relative_path);
        let rows = statement.query_map(
            params![
                media.device_key,
                media.persistent_id,
                media.storage_key,
                normalized_path,
            ],
            |row| {
                Ok((
                    row_to_record(row)?,
                    PathBuf::from(row.get::<_, String>(17)?),
                ))
            },
        )?;
        let mut candidates = Vec::new();
        for row in rows {
            let (record, record_root) = row?;
            if crate::destination_roots_match(&record_root, destination_root) {
                candidates.push(record);
            }
        }
        Ok(candidates)
    }

    pub fn find_strong_match(
        &self,
        media: &MediaObject,
        destination_root: &Path,
    ) -> Result<Option<ImportRecord>, DatabaseError> {
        Ok(self
            .completed_candidates(media, destination_root)?
            .into_iter()
            .find(|record| crate::is_strong_match(media, record)))
    }

    pub fn failures_for_job(&self, job_id: &str) -> Result<Vec<ImportFailure>, DatabaseError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "SELECT job_id, object_id, source_path, operation, error_code, message,
                    retryable, attempts
             FROM failures WHERE job_id=?1 ORDER BY failure_id",
        )?;
        let rows = statement.query_map([job_id], |row| {
            Ok(ImportFailure {
                job_id: row.get(0)?,
                object_id: row.get(1)?,
                source_path: row.get(2)?,
                operation: row.get(3)?,
                error_code: row.get(4)?,
                message: row.get(5)?,
                retryable: row.get(6)?,
                attempts: row.get::<_, i64>(7)? as u32,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn recover_incomplete(&self) -> Result<Vec<RecoveryAction>, DatabaseError> {
        let pending = {
            let connection = self.connection.lock();
            let mut statement = connection.prepare(
                "SELECT record_id, destination_path, temp_path, source_size
                 FROM media_records WHERE state='transferring'",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    PathBuf::from(row.get::<_, String>(1)?),
                    row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                    row.get::<_, Option<i64>>(3)?.map(|value| value as u64),
                ))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut actions = Vec::new();
        for (record_id, destination, temp_path, expected_size) in pending {
            if crate::local_file_has_expected_size(&destination, expected_size) {
                let actual_size = std::fs::metadata(&destination)
                    .map_err(|source| DatabaseError::RecoveryIo {
                        path: destination.clone(),
                        source,
                    })?
                    .len();
                self.complete_transfer(record_id, actual_size)?;
                actions.push(RecoveryAction::MarkedCompleted(destination));
                continue;
            }

            if let Some(temp_path) = temp_path.filter(|path| path.exists()) {
                std::fs::remove_file(&temp_path).map_err(|source| DatabaseError::RecoveryIo {
                    path: temp_path.clone(),
                    source,
                })?;
                actions.push(RecoveryAction::RemovedPartial(temp_path));
            }
            self.connection.lock().execute(
                "UPDATE media_records SET state='planned', temp_path=NULL WHERE record_id=?1",
                [record_id],
            )?;
            actions.push(RecoveryAction::ResetPlanned(destination));
        }
        Ok(actions)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>, DatabaseError> {
        self.connection
            .lock()
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(Into::into)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DatabaseError> {
        self.connection.lock().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

fn migrate(connection: &Connection) -> Result<(), rusqlite::Error> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < 1 {
        connection.execute_batch(
            "BEGIN;
             CREATE TABLE devices (
                device_key TEXT PRIMARY KEY,
                pnp_id TEXT NOT NULL,
                friendly_name TEXT NOT NULL,
                manufacturer TEXT,
                model TEXT,
                serial_number TEXT,
                last_seen_ms INTEGER NOT NULL
             );
             CREATE TABLE jobs (
                job_id TEXT PRIMARY KEY,
                device_key TEXT NOT NULL,
                destination_root TEXT NOT NULL,
                state TEXT NOT NULL,
                total_files INTEGER NOT NULL DEFAULT 0,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                completed_files INTEGER NOT NULL DEFAULT 0,
                completed_bytes INTEGER NOT NULL DEFAULT 0,
                failed_files INTEGER NOT NULL DEFAULT 0,
                message TEXT,
                started_ms INTEGER NOT NULL,
                finished_ms INTEGER,
                FOREIGN KEY(device_key) REFERENCES devices(device_key)
             );
             CREATE TABLE media_records (
                record_id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                device_key TEXT NOT NULL,
                storage_key TEXT NOT NULL,
                persistent_id TEXT,
                object_id TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                original_file_name TEXT NOT NULL,
                media_kind TEXT NOT NULL,
                source_size INTEGER,
                modified_ms INTEGER,
                created_ms INTEGER,
                destination_path TEXT NOT NULL,
                temp_path TEXT,
                state TEXT NOT NULL,
                actual_size INTEGER,
                last_error TEXT,
                started_ms INTEGER NOT NULL,
                completed_ms INTEGER,
                FOREIGN KEY(job_id) REFERENCES jobs(job_id),
                FOREIGN KEY(device_key) REFERENCES devices(device_key)
             );
             CREATE INDEX media_records_persistent_idx
                ON media_records(device_key, persistent_id, state);
             CREATE INDEX media_records_path_idx
                ON media_records(device_key, storage_key, relative_path, state);
             CREATE INDEX media_records_job_idx ON media_records(job_id, state);
             CREATE TABLE failures (
                failure_id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                object_id TEXT NOT NULL,
                source_path TEXT NOT NULL,
                operation TEXT NOT NULL,
                error_code TEXT,
                message TEXT NOT NULL,
                retryable INTEGER NOT NULL,
                attempts INTEGER NOT NULL,
                created_ms INTEGER NOT NULL,
                FOREIGN KEY(job_id) REFERENCES jobs(job_id)
             );
             CREATE TABLE settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
             );
             PRAGMA user_version=1;
             COMMIT;",
        )?;
    }
    debug_assert!(version <= SCHEMA_VERSION || version > 0);
    Ok(())
}

fn row_to_record(row: &rusqlite::Row<'_>) -> Result<ImportRecord, rusqlite::Error> {
    let media_kind: String = row.get(8)?;
    let state: String = row.get(14)?;
    Ok(ImportRecord {
        id: row.get(0)?,
        job_id: row.get(1)?,
        media: MediaObject {
            device_key: row.get(2)?,
            storage_key: row.get(3)?,
            persistent_id: row.get(4)?,
            object_id: row.get(5)?,
            relative_path: row.get(6)?,
            original_file_name: row.get(7)?,
            kind: if media_kind == "video" {
                MediaKind::Video
            } else {
                MediaKind::Image
            },
            size: row.get::<_, Option<i64>>(9)?.map(|value| value as u64),
            modified_unix_ms: row.get(10)?,
            created_unix_ms: row.get(11)?,
            parent_id: String::new(),
            device_name: String::new(),
            storage_name: String::new(),
        },
        destination_path: PathBuf::from(row.get::<_, String>(12)?),
        temp_path: row.get::<_, Option<String>>(13)?.map(PathBuf::from),
        state: match state.as_str() {
            "completed" => ImportState::Completed,
            "transferring" => ImportState::Transferring,
            "failed" => ImportState::Failed,
            _ => ImportState::Planned,
        },
        actual_size: row.get::<_, Option<i64>>(15)?.map(|value| value as u64),
        last_error: row.get(16)?,
    })
}

fn media_kind_str(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image",
        MediaKind::Video => "video",
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn device() -> DeviceSummary {
        DeviceSummary {
            key: "device".into(),
            pnp_id: "pnp".into(),
            friendly_name: "Phone".into(),
            manufacturer: None,
            model: None,
            serial_number: None,
            connected: true,
        }
    }

    fn media() -> MediaObject {
        MediaObject {
            object_id: "object".into(),
            parent_id: "parent".into(),
            persistent_id: Some("persistent".into()),
            device_key: "device".into(),
            device_name: "Phone".into(),
            storage_key: "storage".into(),
            storage_name: "Internal".into(),
            relative_path: "DCIM/image.jpg".into(),
            original_file_name: "image.jpg".into(),
            size: Some(4),
            modified_unix_ms: Some(42),
            created_unix_ms: None,
            kind: MediaKind::Image,
        }
    }

    #[test]
    fn migrates_and_recovers_completed_rename() {
        let dir = tempdir().unwrap();
        let database = Database::open(dir.path().join("db.sqlite")).unwrap();
        database.upsert_device(&device()).unwrap();
        database
            .create_job("job", "device", dir.path(), 1, 4)
            .unwrap();
        let destination = dir.path().join("image.jpg");
        let temp = dir.path().join("image.partial");
        let record = database
            .begin_transfer("job", &media(), &destination, &temp)
            .unwrap();
        assert!(record > 0);
        std::fs::write(&destination, b"data").unwrap();
        let actions = database.recover_incomplete().unwrap();
        assert_eq!(actions, vec![RecoveryAction::MarkedCompleted(destination)]);
        assert!(
            database
                .find_strong_match(&media(), dir.path())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn completed_match_is_scoped_to_destination_root() {
        let dir = tempdir().unwrap();
        let first_root = dir.path().join("first");
        let second_root = dir.path().join("second");
        std::fs::create_dir_all(&first_root).unwrap();
        std::fs::create_dir_all(&second_root).unwrap();
        let database = Database::open(dir.path().join("db.sqlite")).unwrap();
        database.upsert_device(&device()).unwrap();
        database
            .create_job("job", "device", &first_root, 1, 4)
            .unwrap();
        let destination = first_root.join("image.jpg");
        let temp = first_root.join("image.partial");
        let record = database
            .begin_transfer("job", &media(), &destination, &temp)
            .unwrap();
        std::fs::write(&destination, b"data").unwrap();
        database.complete_transfer(record, 4).unwrap();

        assert!(
            database
                .find_strong_match(&media(), &first_root)
                .unwrap()
                .is_some()
        );
        assert!(
            database
                .find_strong_match(&media(), &first_root.join("."))
                .unwrap()
                .is_some()
        );
        assert!(
            database
                .find_strong_match(&media(), &second_root)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn recovery_only_removes_tracked_partial() {
        let dir = tempdir().unwrap();
        let database = Database::open(dir.path().join("db.sqlite")).unwrap();
        database.upsert_device(&device()).unwrap();
        database
            .create_job("job", "device", dir.path(), 1, 4)
            .unwrap();
        let destination = dir.path().join("image.jpg");
        let tracked = dir.path().join("tracked.partial");
        let unrelated = dir.path().join("unrelated.partial");
        database
            .begin_transfer("job", &media(), &destination, &tracked)
            .unwrap();
        std::fs::write(&tracked, b"partial").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        database.recover_incomplete().unwrap();
        assert!(!tracked.exists());
        assert!(unrelated.exists());
    }
}
