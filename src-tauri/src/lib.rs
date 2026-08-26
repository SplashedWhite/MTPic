use mtpic_core::{
    ControlFlags, Database, ImportEvent, JobSnapshot, JobState, PlanId, ScanEvent, ScanRequest,
    SourceFolder,
};
use mtpic_wpd::{ImportEngine, ImportPlan, WpdService};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use tauri::Manager;
use tauri::ipc::Channel;
use uuid::Uuid;

#[derive(Clone)]
struct AppState {
    service: WpdService,
    engine: Arc<ImportEngine<WpdService>>,
    plans: Arc<Mutex<HashMap<PlanId, ImportPlan>>>,
    controls: Arc<Mutex<HashMap<String, Arc<ControlFlags>>>>,
    jobs: Arc<Mutex<HashMap<String, JobSnapshot>>>,
    job_plans: Arc<Mutex<HashMap<String, PlanId>>>,
    active_operation: Arc<Mutex<Option<String>>>,
}

impl AppState {
    fn acquire_operation(&self, operation_id: &str) -> Result<(), String> {
        let mut active = self.active_operation.lock();
        if let Some(current) = active.as_ref() {
            return Err(format!("另一个任务正在运行：{current}"));
        }
        *active = Some(operation_id.to_owned());
        Ok(())
    }

    fn release_operation(&self, operation_id: &str) {
        let mut active = self.active_operation.lock();
        if active.as_deref() == Some(operation_id) {
            *active = None;
        }
    }

    fn operation_active(&self) -> bool {
        self.active_operation.lock().is_some()
    }
}

#[tauri::command]
async fn list_devices(
    force_refresh: Option<bool>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<mtpic_core::DeviceSummary>, String> {
    if state.operation_active() {
        return Err("扫描或导入期间不能刷新设备".to_owned());
    }
    let service = state.service.clone();
    tauri::async_runtime::spawn_blocking(move || {
        service
            .refresh_devices(force_refresh.unwrap_or(false))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn list_source_folders(
    device_key: String,
    parent: Option<SourceFolder>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<SourceFolder>, String> {
    let service = state.service.clone();
    tauri::async_runtime::spawn_blocking(move || {
        service
            .list_folders(device_key, parent)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn start_scan(
    request: ScanRequest,
    on_event: Channel<ScanEvent>,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let operation_id = Uuid::new_v4().to_string();
    state.acquire_operation(&operation_id)?;
    let state = state.inner().clone();
    let control = Arc::new(ControlFlags::default());
    state
        .controls
        .lock()
        .insert(operation_id.clone(), control.clone());
    let thread_operation_id = operation_id.clone();
    let thread_state = state.clone();
    std::thread::Builder::new()
        .name("mtpic-scan".into())
        .spawn(move || {
            let channel = on_event.clone();
            let emit: Arc<dyn Fn(ScanEvent) + Send + Sync> = Arc::new(move |event| {
                if !matches!(event, ScanEvent::Completed { .. }) {
                    let _ = channel.send(event);
                }
            });
            let result = thread_state.engine.build_plan_with_id(
                request,
                control,
                thread_operation_id.clone(),
                emit,
            );
            if let Ok(plan) = result {
                let summary = plan.summary.clone();
                thread_state
                    .plans
                    .lock()
                    .insert(plan.summary.plan_id.clone(), plan);
                let _ = on_event.send(ScanEvent::Completed { summary });
            }
            thread_state.controls.lock().remove(&thread_operation_id);
            thread_state.release_operation(&thread_operation_id);
        })
        .map_err(|error| {
            state.release_operation(&operation_id);
            error.to_string()
        })?;
    Ok(operation_id)
}

#[tauri::command]
fn start_import(
    plan_id: String,
    on_event: Channel<ImportEvent>,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    spawn_import(state.inner().clone(), plan_id, on_event)
}

#[tauri::command]
fn pause_job(job_id: String, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let controls = state.controls.lock();
    let control = controls
        .get(&job_id)
        .ok_or_else(|| "没有找到正在运行的导入任务".to_owned())?;
    control.request_pause();
    Ok(())
}

#[tauri::command]
fn cancel_job(job_id: String, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let controls = state.controls.lock();
    let control = controls
        .get(&job_id)
        .ok_or_else(|| "没有找到正在运行的导入任务".to_owned())?;
    control.request_cancel();
    Ok(())
}

#[tauri::command]
fn get_job(job_id: String, state: tauri::State<'_, AppState>) -> Result<JobSnapshot, String> {
    state
        .jobs
        .lock()
        .get(&job_id)
        .cloned()
        .ok_or_else(|| "没有找到该任务".to_owned())
}

#[tauri::command]
fn resume_job(
    job_id: String,
    on_event: Channel<ImportEvent>,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let plan_id = state
        .job_plans
        .lock()
        .get(&job_id)
        .cloned()
        .ok_or_else(|| "找不到该任务的导入计划，请重新扫描".to_owned())?;
    spawn_import(state.inner().clone(), plan_id, on_event)
}

#[tauri::command]
fn retry_failures(
    job_id: String,
    on_event: Channel<ImportEvent>,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    resume_job(job_id, on_event, state)
}

fn spawn_import(
    state: AppState,
    plan_id: String,
    on_event: Channel<ImportEvent>,
) -> Result<String, String> {
    let plan = state
        .plans
        .lock()
        .get(&plan_id)
        .cloned()
        .ok_or_else(|| "导入计划不存在或已经过期，请重新扫描".to_owned())?;
    let operation_id = Uuid::new_v4().to_string();
    state.acquire_operation(&operation_id)?;
    let control = Arc::new(ControlFlags::default());
    let thread_operation_id = operation_id.clone();
    let thread_state = state.clone();
    std::thread::Builder::new()
        .name("mtpic-import".into())
        .spawn(move || {
            let last_snapshot = Arc::new(Mutex::new(None::<JobSnapshot>));
            let callback_state = thread_state.clone();
            let callback_control = control.clone();
            let callback_plan_id = plan_id.clone();
            let callback_snapshot = last_snapshot.clone();
            let channel = on_event.clone();
            let emit: Arc<dyn Fn(ImportEvent) + Send + Sync> = Arc::new(move |event| {
                if let Some(snapshot) = event_snapshot(&event) {
                    *callback_snapshot.lock() = Some(snapshot.clone());
                    callback_state
                        .jobs
                        .lock()
                        .insert(snapshot.job_id.clone(), snapshot.clone());
                    callback_state
                        .job_plans
                        .lock()
                        .insert(snapshot.job_id.clone(), callback_plan_id.clone());
                    callback_state
                        .controls
                        .lock()
                        .insert(snapshot.job_id.clone(), callback_control.clone());
                }
                let _ = channel.send(event);
            });
            if let Err(error) = thread_state
                .engine
                .execute_plan(&plan, control.clone(), emit)
            {
                tracing::error!(error = %error, "import operation ended with an error");
                let disconnected = error.disconnected();
                let mut snapshot = last_snapshot.lock().clone().unwrap_or(JobSnapshot {
                    job_id: thread_operation_id.clone(),
                    state: JobState::Importing,
                    device_key: plan.summary.device_key.clone(),
                    current_file: None,
                    completed_files: 0,
                    total_files: plan.items.len() as u64,
                    completed_bytes: 0,
                    total_bytes: plan.items.iter().filter_map(|item| item.media.size).sum(),
                    bytes_per_second: 0.0,
                    eta_seconds: None,
                    failed_files: 0,
                    message: None,
                });
                snapshot.state = if disconnected {
                    JobState::Paused
                } else {
                    JobState::Error
                };
                snapshot.message = Some(error.to_string());
                thread_state
                    .jobs
                    .lock()
                    .insert(snapshot.job_id.clone(), snapshot.clone());
                thread_state
                    .job_plans
                    .lock()
                    .insert(snapshot.job_id.clone(), plan_id.clone());
                thread_state
                    .controls
                    .lock()
                    .insert(snapshot.job_id.clone(), control.clone());
                let event = if disconnected {
                    ImportEvent::DeviceDisconnected { job: snapshot }
                } else {
                    ImportEvent::Failed {
                        job: snapshot,
                        message: error.to_string(),
                    }
                };
                let _ = on_event.send(event);
            }
            drop(control);
            thread_state
                .controls
                .lock()
                .retain(|_, value| Arc::strong_count(value) > 1);
            thread_state.release_operation(&thread_operation_id);
        })
        .map_err(|error| {
            state.release_operation(&operation_id);
            error.to_string()
        })?;
    Ok(operation_id)
}

fn event_snapshot(event: &ImportEvent) -> Option<&JobSnapshot> {
    match event {
        ImportEvent::Started { job }
        | ImportEvent::Progress { job }
        | ImportEvent::Paused { job }
        | ImportEvent::Completed { job }
        | ImportEvent::Cancelled { job }
        | ImportEvent::DeviceDisconnected { job }
        | ImportEvent::Failed { job, .. } => Some(job),
        ImportEvent::FileFailed { .. } => None,
    }
}

pub fn run() {
    let local_data = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("MTPic");
    let log_appender = tracing_appender::rolling::daily(local_data.join("logs"), "mtpic.log");
    let (log_writer, guard) = tracing_appender::non_blocking(log_appender);
    let _ = tracing_subscriber::fmt()
        .with_writer(log_writer)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mtpic=info".into()),
        )
        .try_init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let _log_guard = Box::leak(Box::new(guard));
            let database = Arc::new(Database::open_default()?);
            let recovery = database.recover_incomplete()?;
            if !recovery.is_empty() {
                tracing::info!(count = recovery.len(), "recovered interrupted imports");
            }
            let service = WpdService::spawn()?;
            let engine = Arc::new(ImportEngine::new(service.clone(), database));
            app.manage(AppState {
                service,
                engine,
                plans: Arc::new(Mutex::new(HashMap::new())),
                controls: Arc::new(Mutex::new(HashMap::new())),
                jobs: Arc::new(Mutex::new(HashMap::new())),
                job_plans: Arc::new(Mutex::new(HashMap::new())),
                active_operation: Arc::new(Mutex::new(None)),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            list_source_folders,
            start_scan,
            start_import,
            pause_job,
            resume_job,
            cancel_job,
            get_job,
            retry_failures,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run MTPic");
}
