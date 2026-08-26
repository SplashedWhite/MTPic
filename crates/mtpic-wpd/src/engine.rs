use crate::{PortableDeviceClient, TransferProgress, WpdError};
use filetime::{FileTime, set_file_mtime};
use mtpic_core::{
    ControlDecision, ControlFlags, Database, ImportEvent, ImportFailure, JobSnapshot, JobState,
    MediaObject, PlanSummary, ScanEvent, ScanProgress, ScanRequest, collision_path,
    destination_path, partial_path,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanItem {
    pub media: MediaObject,
    pub destination_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub summary: PlanSummary,
    pub items: Vec<PlanItem>,
}

pub struct ImportEngine<C = crate::WpdService> {
    client: C,
    database: Arc<Database>,
}

impl<C: PortableDeviceClient> ImportEngine<C> {
    pub fn new(client: C, database: Arc<Database>) -> Self {
        Self { client, database }
    }

    pub fn database(&self) -> &Arc<Database> {
        &self.database
    }

    pub fn build_plan(
        &self,
        request: ScanRequest,
        control: Arc<ControlFlags>,
        emit: Arc<dyn Fn(ScanEvent) + Send + Sync>,
    ) -> Result<ImportPlan, WpdError> {
        self.build_plan_with_id(request, control, Uuid::new_v4().to_string(), emit)
    }

    pub fn build_plan_with_id(
        &self,
        request: ScanRequest,
        control: Arc<ControlFlags>,
        operation_id: String,
        emit: Arc<dyn Fn(ScanEvent) + Send + Sync>,
    ) -> Result<ImportPlan, WpdError> {
        emit(ScanEvent::Started {
            operation_id: operation_id.clone(),
        });
        let (progress_sender, progress_receiver) = mpsc::channel::<ScanProgress>();
        let progress_emit = emit.clone();
        let progress_thread = std::thread::spawn(move || {
            while let Ok(progress) = progress_receiver.recv() {
                progress_emit(ScanEvent::Progress {
                    folders_scanned: progress.folders_scanned,
                    objects_scanned: progress.objects_scanned,
                    media_found: progress.media_found,
                    bytes_found: progress.bytes_found,
                });
            }
        });

        let scanned = self.client.scan(request.clone(), control, progress_sender);
        let _ = progress_thread.join();
        let scanned = match scanned {
            Ok(scanned) => scanned,
            Err(error) => {
                if error.disconnected() {
                    emit(ScanEvent::DeviceDisconnected {
                        message: error.to_string(),
                    });
                } else {
                    emit(ScanEvent::Failed {
                        message: error.to_string(),
                    });
                }
                return Err(error);
            }
        };

        let mut summary = PlanSummary {
            plan_id: Uuid::new_v4().to_string(),
            device_key: request.device_key,
            destination_root: request.destination_root.clone(),
            media_count: scanned.len() as u64,
            total_bytes: scanned.iter().filter_map(|item| item.size).sum(),
            unknown_size_count: scanned.iter().filter(|item| item.size.is_none()).count() as u64,
            already_imported_count: 0,
            collision_count: 0,
        };
        let mut items = Vec::new();
        for media in scanned {
            match self
                .database
                .find_strong_match(&media, &request.destination_root)
            {
                Ok(Some(_)) => {
                    summary.already_imported_count += 1;
                }
                Ok(None) => {
                    let base = destination_path(&request.destination_root, &media);
                    let destination = if base.exists() {
                        summary.collision_count += 1;
                        collision_path(&base, &media.source_fingerprint())
                    } else {
                        base
                    };
                    items.push(PlanItem {
                        media,
                        destination_path: destination,
                    });
                }
                Err(error) => {
                    let error =
                        WpdError::InvalidRequest(format!("database lookup failed: {error}"));
                    emit(ScanEvent::Failed {
                        message: error.to_string(),
                    });
                    return Err(error);
                }
            }
        }
        emit(ScanEvent::Completed {
            summary: summary.clone(),
        });
        Ok(ImportPlan { summary, items })
    }

    pub fn execute_plan(
        &self,
        plan: &ImportPlan,
        control: Arc<ControlFlags>,
        emit: Arc<dyn Fn(ImportEvent) + Send + Sync>,
    ) -> Result<JobSnapshot, WpdError> {
        let devices = self.client.list_devices()?;
        let device = devices
            .into_iter()
            .find(|device| device.key == plan.summary.device_key)
            .ok_or_else(|| WpdError::DeviceNotFound(plan.summary.device_key.clone()))?;
        self.database
            .upsert_device(&device)
            .map_err(database_error)?;
        let _ = self.database.recover_incomplete().map_err(database_error)?;

        let job_id = Uuid::new_v4().to_string();
        let pending_bytes = plan.items.iter().filter_map(|item| item.media.size).sum();
        self.database
            .create_job(
                &job_id,
                &plan.summary.device_key,
                &plan.summary.destination_root,
                plan.items.len() as u64,
                pending_bytes,
            )
            .map_err(database_error)?;

        let snapshot = Arc::new(Mutex::new(JobSnapshot {
            job_id: job_id.clone(),
            state: JobState::Importing,
            device_key: plan.summary.device_key.clone(),
            current_file: None,
            completed_files: 0,
            total_files: plan.items.len() as u64,
            completed_bytes: 0,
            total_bytes: pending_bytes,
            bytes_per_second: 0.0,
            eta_seconds: None,
            failed_files: 0,
            message: None,
        }));
        emit(ImportEvent::Started {
            job: snapshot.lock().clone(),
        });
        let started = Instant::now();

        for item in &plan.items {
            match control.decision() {
                ControlDecision::CancelNow => {
                    return self.finish_early(&snapshot, JobState::Cancelled, &emit, None);
                }
                ControlDecision::PauseAfterFile => {
                    return self.finish_early(&snapshot, JobState::Paused, &emit, None);
                }
                ControlDecision::Continue => {}
            }

            if self
                .database
                .find_strong_match(&item.media, &plan.summary.destination_root)
                .map_err(database_error)?
                .is_some()
            {
                let mut state = snapshot.lock();
                state.completed_files += 1;
                state.completed_bytes = state
                    .completed_bytes
                    .saturating_add(item.media.size.unwrap_or(0));
                continue;
            }

            let destination = if item.destination_path.exists() {
                collision_path(&item.destination_path, &item.media.source_fingerprint())
            } else {
                item.destination_path.clone()
            };
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|error| WpdError::Io {
                    path: parent.to_path_buf(),
                    message: error.to_string(),
                })?;
            }
            let temp = partial_path(&destination, &job_id);
            let record_id = self
                .database
                .begin_transfer(&job_id, &item.media, &destination, &temp)
                .map_err(database_error)?;
            {
                let mut state = snapshot.lock();
                state.current_file = Some(item.media.relative_path.clone());
            }

            let mut final_result = None;
            for attempt in 1..=3_u32 {
                if temp.exists() {
                    let _ = std::fs::remove_file(&temp);
                }
                let (progress_sender, progress_receiver) = mpsc::channel::<TransferProgress>();
                let progress_state = snapshot.clone();
                let progress_emit = emit.clone();
                let base_completed = snapshot.lock().completed_bytes;
                let total_bytes = snapshot.lock().total_bytes;
                let progress_started = started;
                let progress_thread = std::thread::spawn(move || {
                    let mut last_emitted = Instant::now()
                        .checked_sub(Duration::from_secs(1))
                        .unwrap_or_else(Instant::now);
                    while let Ok(progress) = progress_receiver.recv() {
                        if last_emitted.elapsed() < Duration::from_millis(200)
                            && progress.expected_bytes != Some(progress.bytes_written)
                        {
                            continue;
                        }
                        last_emitted = Instant::now();
                        let mut state = progress_state.lock();
                        let current_total = base_completed.saturating_add(progress.bytes_written);
                        let seconds = progress_started.elapsed().as_secs_f64().max(0.001);
                        state.bytes_per_second = current_total as f64 / seconds;
                        state.eta_seconds = (state.bytes_per_second > 0.0).then(|| {
                            (total_bytes.saturating_sub(current_total) as f64
                                / state.bytes_per_second)
                                .ceil() as u64
                        });
                        progress_emit(ImportEvent::Progress { job: state.clone() });
                    }
                });
                let transfer_result = self.client.transfer(
                    item.media.device_key.clone(),
                    item.media.object_id.clone(),
                    item.media.size,
                    temp.clone(),
                    control.clone(),
                    progress_sender,
                );
                let _ = progress_thread.join();
                match transfer_result {
                    Ok(outcome) => {
                        final_result = Some(Ok(outcome));
                        break;
                    }
                    Err(WpdError::Cancelled) => {
                        self.database
                            .reset_transfer(record_id)
                            .map_err(database_error)?;
                        let _ = std::fs::remove_file(&temp);
                        return self.finish_early(&snapshot, JobState::Cancelled, &emit, None);
                    }
                    Err(error) if error.disconnected() => {
                        let mut state = snapshot.lock();
                        state.state = JobState::Paused;
                        state.message = Some(error.to_string());
                        self.persist_snapshot(&state)?;
                        emit(ImportEvent::DeviceDisconnected { job: state.clone() });
                        return Err(error);
                    }
                    Err(error) if error.retryable() && attempt < 3 => {
                        let _ = std::fs::remove_file(&temp);
                        std::thread::sleep(if attempt == 1 {
                            Duration::from_millis(500)
                        } else {
                            Duration::from_secs(2)
                        });
                    }
                    Err(error) => {
                        final_result = Some(Err((error, attempt)));
                        break;
                    }
                }
            }

            match final_result.expect("transfer loop always yields a result") {
                Ok(outcome) => {
                    let actual_size = std::fs::metadata(&temp)
                        .map_err(|error| WpdError::Io {
                            path: temp.clone(),
                            message: error.to_string(),
                        })?
                        .len();
                    let size_is_valid = item
                        .media
                        .size
                        .is_none_or(|expected| expected == actual_size)
                        && outcome.bytes_written == actual_size;
                    if !size_is_valid {
                        let expected = item.media.size.unwrap_or(outcome.bytes_written);
                        let error = WpdError::SizeMismatch {
                            expected,
                            actual: actual_size,
                        };
                        let _ = std::fs::remove_file(&temp);
                        self.database
                            .fail_transfer(record_id, &error.to_string())
                            .map_err(database_error)?;
                        self.record_failure(
                            &snapshot,
                            &item.media,
                            "verify size",
                            None,
                            &error.to_string(),
                            false,
                            1,
                            &emit,
                        )?;
                        continue;
                    }
                    if destination.exists() {
                        let message = "destination appeared during transfer; refusing to overwrite";
                        let _ = std::fs::remove_file(&temp);
                        self.database
                            .fail_transfer(record_id, message)
                            .map_err(database_error)?;
                        self.record_failure(
                            &snapshot,
                            &item.media,
                            "rename",
                            None,
                            message,
                            false,
                            1,
                            &emit,
                        )?;
                        continue;
                    }
                    std::fs::rename(&temp, &destination).map_err(|error| WpdError::Io {
                        path: destination.clone(),
                        message: error.to_string(),
                    })?;
                    if let Some(timestamp) =
                        item.media.modified_unix_ms.or(item.media.created_unix_ms)
                    {
                        let seconds = timestamp.div_euclid(1000);
                        let nanos = timestamp.rem_euclid(1000) as u32 * 1_000_000;
                        let _ =
                            set_file_mtime(&destination, FileTime::from_unix_time(seconds, nanos));
                    }
                    self.database
                        .complete_transfer(record_id, outcome.bytes_written)
                        .map_err(database_error)?;
                    let mut state = snapshot.lock();
                    state.completed_files += 1;
                    state.completed_bytes =
                        state.completed_bytes.saturating_add(outcome.bytes_written);
                    state.current_file = None;
                    self.persist_snapshot(&state)?;
                    emit(ImportEvent::Progress { job: state.clone() });
                }
                Err((error, attempts)) => {
                    let _ = std::fs::remove_file(&temp);
                    self.database
                        .fail_transfer(record_id, &error.to_string())
                        .map_err(database_error)?;
                    self.record_failure(
                        &snapshot,
                        &item.media,
                        "transfer",
                        error.error_code(),
                        &error.to_string(),
                        error.retryable(),
                        attempts,
                        &emit,
                    )?;
                }
            }

            if control.decision() == ControlDecision::PauseAfterFile {
                return self.finish_early(&snapshot, JobState::Paused, &emit, None);
            }
        }

        let mut state = snapshot.lock();
        state.state = JobState::Completed;
        state.current_file = None;
        self.persist_snapshot(&state)?;
        emit(ImportEvent::Completed { job: state.clone() });
        Ok(state.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_failure(
        &self,
        snapshot: &Arc<Mutex<JobSnapshot>>,
        media: &MediaObject,
        operation: &str,
        error_code: Option<String>,
        message: &str,
        retryable: bool,
        attempts: u32,
        emit: &Arc<dyn Fn(ImportEvent) + Send + Sync>,
    ) -> Result<(), WpdError> {
        let job_id = snapshot.lock().job_id.clone();
        let failure = ImportFailure {
            job_id,
            object_id: media.object_id.clone(),
            source_path: media.relative_path.clone(),
            operation: operation.into(),
            error_code,
            message: message.into(),
            retryable,
            attempts,
        };
        self.database
            .record_failure(&failure)
            .map_err(database_error)?;
        let mut state = snapshot.lock();
        state.failed_files += 1;
        state.current_file = None;
        self.persist_snapshot(&state)?;
        emit(ImportEvent::FileFailed { failure });
        Ok(())
    }

    fn finish_early(
        &self,
        snapshot: &Arc<Mutex<JobSnapshot>>,
        state_value: JobState,
        emit: &Arc<dyn Fn(ImportEvent) + Send + Sync>,
        message: Option<String>,
    ) -> Result<JobSnapshot, WpdError> {
        let mut state = snapshot.lock();
        state.state = state_value;
        state.message = message;
        self.persist_snapshot(&state)?;
        match state_value {
            JobState::Paused => emit(ImportEvent::Paused { job: state.clone() }),
            JobState::Cancelled => emit(ImportEvent::Cancelled { job: state.clone() }),
            _ => {}
        }
        Ok(state.clone())
    }

    fn persist_snapshot(&self, snapshot: &JobSnapshot) -> Result<(), WpdError> {
        self.database
            .update_job_state(
                &snapshot.job_id,
                snapshot.state,
                snapshot.completed_files,
                snapshot.completed_bytes,
                snapshot.failed_files,
                snapshot.message.as_deref(),
            )
            .map_err(database_error)
    }
}

fn database_error(error: impl std::fmt::Display) -> WpdError {
    WpdError::InvalidRequest(format!("database error: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TransferOutcome, WpdError};
    use mtpic_core::{DeviceSummary, MediaKind, SourceFolder};
    use std::io::Write;
    use std::path::Path;
    use tempfile::tempdir;

    #[derive(Clone)]
    struct FakeClient {
        media: Vec<MediaObject>,
        bytes: Arc<Vec<u8>>,
    }

    impl PortableDeviceClient for FakeClient {
        fn list_devices(&self) -> Result<Vec<DeviceSummary>, WpdError> {
            Ok(vec![DeviceSummary {
                key: "device".into(),
                pnp_id: "pnp".into(),
                friendly_name: "Phone".into(),
                manufacturer: None,
                model: None,
                serial_number: None,
                connected: true,
            }])
        }

        fn list_folders(
            &self,
            _device_key: String,
            _parent: Option<SourceFolder>,
        ) -> Result<Vec<SourceFolder>, WpdError> {
            Ok(Vec::new())
        }

        fn scan(
            &self,
            _request: ScanRequest,
            _control: Arc<ControlFlags>,
            progress: mpsc::Sender<ScanProgress>,
        ) -> Result<Vec<MediaObject>, WpdError> {
            let _ = progress.send(ScanProgress {
                folders_scanned: 1,
                objects_scanned: self.media.len() as u64,
                media_found: self.media.len() as u64,
                bytes_found: self.bytes.len() as u64,
            });
            Ok(self.media.clone())
        }

        fn transfer(
            &self,
            _device_key: String,
            _object_id: String,
            _expected_size: Option<u64>,
            temp_path: PathBuf,
            _control: Arc<ControlFlags>,
            progress: mpsc::Sender<TransferProgress>,
        ) -> Result<TransferOutcome, WpdError> {
            let mut output = std::fs::File::create(&temp_path).unwrap();
            for chunk in self.bytes.chunks(2) {
                output.write_all(chunk).unwrap();
                let written = output.metadata().unwrap().len();
                let _ = progress.send(TransferProgress {
                    bytes_written: written,
                    expected_bytes: Some(self.bytes.len() as u64),
                    optimal_buffer_size: 2,
                });
            }
            Ok(TransferOutcome {
                bytes_written: self.bytes.len() as u64,
                optimal_buffer_size: 2,
            })
        }
    }

    fn media_with_size(size: Option<u64>) -> MediaObject {
        MediaObject {
            object_id: "object".into(),
            parent_id: "folder".into(),
            persistent_id: Some("persistent".into()),
            device_key: "device".into(),
            device_name: "Phone".into(),
            storage_key: "storage".into(),
            storage_name: "Internal".into(),
            relative_path: "DCIM/image.jpg".into(),
            original_file_name: "image.jpg".into(),
            size,
            modified_unix_ms: Some(1000),
            created_unix_ms: None,
            kind: MediaKind::Image,
        }
    }

    fn scan_request(root: &Path) -> ScanRequest {
        ScanRequest {
            device_key: "device".into(),
            selected_folders: Vec::new(),
            include_images: true,
            include_videos: true,
            destination_root: root.join("backup"),
        }
    }

    #[test]
    fn backup_history_is_independent_for_each_destination_root() {
        let dir = tempdir().unwrap();
        let media = media_with_size(Some(4));
        let client = FakeClient {
            media: vec![media],
            bytes: Arc::new(b"data".to_vec()),
        };
        let database = Arc::new(Database::open(dir.path().join("db.sqlite")).unwrap());
        let engine = ImportEngine::new(client, database);
        let request_a = scan_request(dir.path());
        let emit_scan: Arc<dyn Fn(ScanEvent) + Send + Sync> = Arc::new(|_| {});
        let plan_a = engine
            .build_plan(
                request_a.clone(),
                Arc::new(ControlFlags::default()),
                emit_scan.clone(),
            )
            .unwrap();
        assert_eq!(plan_a.items.len(), 1);
        let emit_import: Arc<dyn Fn(ImportEvent) + Send + Sync> = Arc::new(|_| {});
        let result = engine
            .execute_plan(
                &plan_a,
                Arc::new(ControlFlags::default()),
                emit_import.clone(),
            )
            .unwrap();
        assert_eq!(result.state, JobState::Completed);
        assert!(plan_a.items[0].destination_path.exists());

        let second_a = engine
            .build_plan(
                request_a,
                Arc::new(ControlFlags::default()),
                emit_scan.clone(),
            )
            .unwrap();
        assert!(second_a.items.is_empty());
        assert_eq!(second_a.summary.already_imported_count, 1);

        let destination_b = dir.path().join("backup-b");
        std::fs::create_dir_all(&destination_b).unwrap();
        let mut request_b = scan_request(dir.path());
        request_b.destination_root = destination_b;
        let plan_b = engine
            .build_plan(
                request_b.clone(),
                Arc::new(ControlFlags::default()),
                emit_scan.clone(),
            )
            .unwrap();
        assert_eq!(plan_b.summary.already_imported_count, 0);
        assert_eq!(plan_b.items.len(), 1);

        let result = engine
            .execute_plan(&plan_b, Arc::new(ControlFlags::default()), emit_import)
            .unwrap();
        assert_eq!(result.state, JobState::Completed);
        assert!(plan_b.items[0].destination_path.exists());
        assert_ne!(
            plan_a.items[0].destination_path,
            plan_b.items[0].destination_path
        );

        let second_b = engine
            .build_plan(request_b, Arc::new(ControlFlags::default()), emit_scan)
            .unwrap();
        assert!(second_b.items.is_empty());
        assert_eq!(second_b.summary.already_imported_count, 1);
    }

    #[test]
    fn short_read_is_recorded_and_never_renamed_as_complete() {
        let dir = tempdir().unwrap();
        let client = FakeClient {
            media: vec![media_with_size(Some(4))],
            bytes: Arc::new(b"bad".to_vec()),
        };
        let database = Arc::new(Database::open(dir.path().join("db.sqlite")).unwrap());
        let engine = ImportEngine::new(client, database);
        let plan = engine
            .build_plan(
                scan_request(dir.path()),
                Arc::new(ControlFlags::default()),
                Arc::new(|_| {}),
            )
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let event_sink = events.clone();
        let result = engine
            .execute_plan(
                &plan,
                Arc::new(ControlFlags::default()),
                Arc::new(move |event| event_sink.lock().push(event)),
            )
            .unwrap();
        assert_eq!(result.state, JobState::Completed);
        assert_eq!(result.failed_files, 1);
        assert!(!plan.items[0].destination_path.exists());
        assert!(
            events
                .lock()
                .iter()
                .any(|event| matches!(event, ImportEvent::FileFailed { .. }))
        );
    }

    #[test]
    fn zero_byte_file_is_a_valid_completed_import() {
        let dir = tempdir().unwrap();
        let client = FakeClient {
            media: vec![media_with_size(Some(0))],
            bytes: Arc::new(Vec::new()),
        };
        let database = Arc::new(Database::open(dir.path().join("db.sqlite")).unwrap());
        let engine = ImportEngine::new(client, database);
        let plan = engine
            .build_plan(
                scan_request(dir.path()),
                Arc::new(ControlFlags::default()),
                Arc::new(|_| {}),
            )
            .unwrap();
        let result = engine
            .execute_plan(&plan, Arc::new(ControlFlags::default()), Arc::new(|_| {}))
            .unwrap();
        assert_eq!(result.completed_files, 1);
        assert_eq!(
            std::fs::metadata(&plan.items[0].destination_path)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn planning_preserves_sizes_above_four_gibibytes() {
        let dir = tempdir().unwrap();
        let size = 5 * 1024_u64 * 1024 * 1024;
        let client = FakeClient {
            media: vec![media_with_size(Some(size))],
            bytes: Arc::new(Vec::new()),
        };
        let database = Arc::new(Database::open(dir.path().join("db.sqlite")).unwrap());
        let engine = ImportEngine::new(client, database);
        let plan = engine
            .build_plan(
                scan_request(dir.path()),
                Arc::new(ControlFlags::default()),
                Arc::new(|_| {}),
            )
            .unwrap();
        assert_eq!(plan.summary.total_bytes, size);
        assert_eq!(plan.items[0].media.size, Some(size));
    }
}
