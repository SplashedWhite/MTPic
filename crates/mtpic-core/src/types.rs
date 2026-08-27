use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub type OperationId = String;
pub type PlanId = String;
pub type JobId = String;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSummary {
    pub key: String,
    pub pnp_id: String,
    pub friendly_name: String,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub serial_number: Option<String>,
    pub connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageSummary {
    pub key: String,
    pub object_id: String,
    pub name: String,
    pub persistent_id: Option<String>,
    pub capacity_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SourceFolder {
    pub object_id: String,
    pub storage_key: String,
    pub storage_name: String,
    pub relative_path: String,
    pub display_name: String,
    pub selected_by_default: bool,
    pub has_children: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Video,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MediaObject {
    pub object_id: String,
    pub parent_id: String,
    pub persistent_id: Option<String>,
    pub device_key: String,
    pub device_name: String,
    pub storage_key: String,
    pub storage_name: String,
    pub relative_path: String,
    pub original_file_name: String,
    pub size: Option<u64>,
    pub modified_unix_ms: Option<i64>,
    pub created_unix_ms: Option<i64>,
    pub kind: MediaKind,
}

impl MediaObject {
    pub fn source_fingerprint(&self) -> String {
        crate::short_fingerprint(&[
            &self.device_key,
            &self.storage_key,
            self.persistent_id.as_deref().unwrap_or(""),
            &self.relative_path.to_lowercase(),
            &self.size.map(|value| value.to_string()).unwrap_or_default(),
            &self
                .modified_unix_ms
                .map(|value| value.to_string())
                .unwrap_or_default(),
        ])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanRequest {
    pub device_key: String,
    pub selected_folders: Vec<SourceFolder>,
    pub include_images: bool,
    pub include_videos: bool,
    pub destination_root: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlanSummary {
    pub plan_id: PlanId,
    pub device_key: String,
    pub destination_root: PathBuf,
    pub media_count: u64,
    pub total_bytes: u64,
    pub unknown_size_count: u64,
    pub already_imported_count: u64,
    pub collision_count: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    NoDevice,
    Ready,
    Scanning,
    Review,
    Importing,
    Paused,
    Completed,
    Cancelled,
    Error,
}

impl JobState {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::NoDevice => "no_device",
            Self::Ready => "ready",
            Self::Scanning => "scanning",
            Self::Review => "review",
            Self::Importing => "importing",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub job_id: JobId,
    pub state: JobState,
    pub device_key: String,
    pub current_file: Option<String>,
    pub completed_files: u64,
    pub total_files: u64,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_second: f64,
    pub eta_seconds: Option<u64>,
    pub failed_files: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    tag = "event",
    content = "data"
)]
pub enum ScanEvent {
    Started {
        operation_id: OperationId,
    },
    Progress {
        folders_scanned: u64,
        objects_scanned: u64,
        media_found: u64,
        bytes_found: u64,
    },
    Completed {
        summary: PlanSummary,
    },
    DeviceDisconnected {
        message: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    tag = "event",
    content = "data"
)]
pub enum ImportEvent {
    Started { job: JobSnapshot },
    Progress { job: JobSnapshot },
    FileFailed { failure: ImportFailure },
    Paused { job: JobSnapshot },
    Completed { job: JobSnapshot },
    Cancelled { job: JobSnapshot },
    DeviceDisconnected { job: JobSnapshot },
    Failed { job: JobSnapshot, message: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportState {
    Planned,
    Transferring,
    Completed,
    Failed,
}

impl ImportState {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Transferring => "transferring",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRecord {
    pub id: i64,
    pub job_id: JobId,
    pub media: MediaObject,
    pub destination_path: PathBuf,
    pub temp_path: Option<PathBuf>,
    pub state: ImportState,
    pub actual_size: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFailure {
    pub job_id: JobId,
    pub object_id: String,
    pub source_path: String,
    pub operation: String,
    pub error_code: Option<String>,
    pub message: String,
    pub retryable: bool,
    pub attempts: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    pub folders_scanned: u64,
    pub objects_scanned: u64,
    pub media_found: u64,
    pub bytes_found: u64,
}

pub fn is_strong_match(media: &MediaObject, record: &ImportRecord) -> bool {
    if record.state != ImportState::Completed || media.device_key != record.media.device_key {
        return false;
    }

    let Some(source_size) = media.size else {
        return false;
    };
    if record.media.size != Some(source_size) {
        return false;
    }
    let Ok(metadata) = std::fs::metadata(&record.destination_path) else {
        return false;
    };
    if metadata.len() != source_size {
        return false;
    }

    let dates_match =
        optional_metadata_matches(media.modified_unix_ms, record.media.modified_unix_ms)
            && optional_metadata_matches(media.created_unix_ms, record.media.created_unix_ms);
    if !dates_match {
        return false;
    }

    if let (Some(left), Some(right)) = (&media.persistent_id, &record.media.persistent_id) {
        return left == right;
    }

    let has_date = media.modified_unix_ms.is_some() || media.created_unix_ms.is_some();
    has_date
        && media.storage_key == record.media.storage_key
        && normalize_source_path(&media.relative_path)
            == normalize_source_path(&record.media.relative_path)
}

fn optional_metadata_matches(current: Option<i64>, stored: Option<i64>) -> bool {
    match (current, stored) {
        (Some(left), Some(right)) => left == right,
        (Some(_), None) | (None, Some(_)) => false,
        (None, None) => true,
    }
}

pub fn normalize_source_path(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_lowercase()
}

pub fn local_file_has_expected_size(path: &Path, expected: Option<u64>) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    expected.is_some_and(|size| metadata.len() == size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn media(path: &str) -> MediaObject {
        MediaObject {
            object_id: "object-1".into(),
            parent_id: "parent".into(),
            persistent_id: Some("persistent-1".into()),
            device_key: "device".into(),
            device_name: "Phone".into(),
            storage_key: "internal".into(),
            storage_name: "Internal storage".into(),
            relative_path: path.into(),
            original_file_name: "IMG.jpg".into(),
            size: Some(4),
            modified_unix_ms: Some(123),
            created_unix_ms: None,
            kind: MediaKind::Image,
        }
    }

    #[test]
    fn strong_match_requires_existing_correct_file() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("IMG.jpg");
        std::fs::write(&target, b"data").unwrap();
        let source = media("DCIM/IMG.jpg");
        let record = ImportRecord {
            id: 1,
            job_id: "job".into(),
            media: source.clone(),
            destination_path: target.clone(),
            temp_path: None,
            state: ImportState::Completed,
            actual_size: Some(4),
            last_error: None,
        };
        assert!(is_strong_match(&source, &record));
        std::fs::write(target, b"bad").unwrap();
        assert!(!is_strong_match(&source, &record));
    }

    #[test]
    fn ambiguous_file_is_not_skipped() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("IMG.jpg");
        std::fs::write(&target, b"data").unwrap();
        let mut source = media("DCIM/IMG.jpg");
        source.persistent_id = None;
        source.modified_unix_ms = None;
        let record = ImportRecord {
            id: 1,
            job_id: "job".into(),
            media: source.clone(),
            destination_path: target,
            temp_path: None,
            state: ImportState::Completed,
            actual_size: Some(4),
            last_error: None,
        };
        assert!(!is_strong_match(&source, &record));
    }

    #[test]
    fn scan_events_use_the_frontend_wire_format() {
        let progress = serde_json::to_value(ScanEvent::Progress {
            folders_scanned: 2,
            objects_scanned: 128,
            media_found: 96,
            bytes_found: 4096,
        })
        .unwrap();
        assert_eq!(progress["event"], "progress");
        assert_eq!(progress["data"]["foldersScanned"], 2);
        assert_eq!(progress["data"]["objectsScanned"], 128);
        assert_eq!(progress["data"]["mediaFound"], 96);
        assert_eq!(progress["data"]["bytesFound"], 4096);
        assert!(progress["data"].get("objects_scanned").is_none());

        let disconnected = serde_json::to_value(ScanEvent::DeviceDisconnected {
            message: "disconnected".into(),
        })
        .unwrap();
        assert_eq!(disconnected["event"], "device_disconnected");
    }

    #[test]
    fn import_events_use_snake_case_event_names() {
        let failed = serde_json::to_value(ImportEvent::FileFailed {
            failure: ImportFailure {
                job_id: "job".into(),
                object_id: "object".into(),
                source_path: "DCIM/image.jpg".into(),
                operation: "read".into(),
                error_code: Some("E_FAIL".into()),
                message: "failed".into(),
                retryable: true,
                attempts: 1,
            },
        })
        .unwrap();
        assert_eq!(failed["event"], "file_failed");
        assert_eq!(failed["data"]["failure"]["jobId"], "job");
        assert_eq!(failed["data"]["failure"]["sourcePath"], "DCIM/image.jpg");
    }
}
