//! Windows Portable Devices adapter.
//!
//! Every COM interface is created and consumed on one dedicated MTA thread. Public
//! callers exchange only owned Rust data with that thread.

use mtpic_core::{
    ControlFlags, DeviceSummary, MediaObject, ScanProgress, ScanRequest, SourceFolder,
};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use thiserror::Error;

mod engine;
pub use engine::{ImportEngine, ImportPlan, PlanItem};

#[derive(Debug, Error, Clone)]
pub enum WpdError {
    #[error("WPD worker failed to initialize: {0}")]
    Initialization(String),
    #[error("WPD worker is no longer running")]
    WorkerStopped,
    #[error("portable device was not found: {0}")]
    DeviceNotFound(String),
    #[error("device disconnected while {operation}: {message} ({code})")]
    DeviceDisconnected {
        operation: String,
        code: String,
        message: String,
    },
    #[error("WPD operation {operation} failed: {message} ({code})")]
    Windows {
        operation: String,
        code: String,
        message: String,
        retryable: bool,
    },
    #[error("filesystem operation failed for {path}: {message}")]
    Io { path: PathBuf, message: String },
    #[error("transfer was cancelled")]
    Cancelled,
    #[error("device reported {expected} bytes but the stream produced {actual} bytes")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("WPD support is only available on Windows")]
    UnsupportedPlatform,
}

impl WpdError {
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Windows {
                retryable: true,
                ..
            }
        )
    }

    pub fn disconnected(&self) -> bool {
        matches!(
            self,
            Self::DeviceDisconnected { .. } | Self::DeviceNotFound(_)
        )
    }

    pub fn error_code(&self) -> Option<String> {
        match self {
            Self::DeviceDisconnected { code, .. } | Self::Windows { code, .. } => {
                Some(code.clone())
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub bytes_written: u64,
    pub expected_bytes: Option<u64>,
    pub optimal_buffer_size: usize,
}

#[derive(Debug, Clone)]
pub struct TransferOutcome {
    pub bytes_written: u64,
    pub optimal_buffer_size: usize,
}

enum Request {
    ListDevices {
        reset_session: bool,
        reply: mpsc::Sender<Result<Vec<DeviceSummary>, WpdError>>,
    },
    ListFolders {
        device_key: String,
        parent: Option<SourceFolder>,
        reply: mpsc::Sender<Result<Vec<SourceFolder>, WpdError>>,
    },
    Scan {
        request: ScanRequest,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<ScanProgress>,
        reply: mpsc::Sender<Result<Vec<MediaObject>, WpdError>>,
    },
    Transfer {
        device_key: String,
        object_id: String,
        expected_size: Option<u64>,
        temp_path: PathBuf,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<TransferProgress>,
        reply: mpsc::Sender<Result<TransferOutcome, WpdError>>,
    },
}

#[derive(Clone)]
pub struct WpdService {
    sender: mpsc::Sender<Request>,
}

impl WpdService {
    pub fn spawn() -> Result<Self, WpdError> {
        let (sender, receiver) = mpsc::channel();
        let (init_sender, init_receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("mtpic-wpd-mta".into())
            .spawn(move || platform::run_worker(receiver, init_sender))
            .map_err(|error| WpdError::Initialization(error.to_string()))?;
        init_receiver
            .recv()
            .map_err(|_| WpdError::WorkerStopped)??;
        Ok(Self { sender })
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceSummary>, WpdError> {
        self.refresh_devices(false)
    }

    pub fn refresh_devices(&self, reset_session: bool) -> Result<Vec<DeviceSummary>, WpdError> {
        self.request(|reply| Request::ListDevices {
            reset_session,
            reply,
        })
    }

    pub fn list_folders(
        &self,
        device_key: impl Into<String>,
        parent: Option<SourceFolder>,
    ) -> Result<Vec<SourceFolder>, WpdError> {
        let device_key = device_key.into();
        self.request(|reply| Request::ListFolders {
            device_key,
            parent,
            reply,
        })
    }

    pub fn scan(
        &self,
        request: ScanRequest,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<ScanProgress>,
    ) -> Result<Vec<MediaObject>, WpdError> {
        self.request(|reply| Request::Scan {
            request,
            control,
            progress,
            reply,
        })
    }

    pub fn transfer(
        &self,
        device_key: impl Into<String>,
        object_id: impl Into<String>,
        expected_size: Option<u64>,
        temp_path: PathBuf,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<TransferProgress>,
    ) -> Result<TransferOutcome, WpdError> {
        let device_key = device_key.into();
        let object_id = object_id.into();
        self.request(|reply| Request::Transfer {
            device_key,
            object_id,
            expected_size,
            temp_path,
            control,
            progress,
            reply,
        })
    }

    fn request<T>(
        &self,
        make_request: impl FnOnce(mpsc::Sender<Result<T, WpdError>>) -> Request,
    ) -> Result<T, WpdError> {
        let (reply_sender, reply_receiver) = mpsc::channel();
        self.sender
            .send(make_request(reply_sender))
            .map_err(|_| WpdError::WorkerStopped)?;
        reply_receiver.recv().map_err(|_| WpdError::WorkerStopped)?
    }
}

pub trait PortableDeviceClient: Clone + Send + Sync + 'static {
    fn list_devices(&self) -> Result<Vec<DeviceSummary>, WpdError>;
    fn list_folders(
        &self,
        device_key: String,
        parent: Option<SourceFolder>,
    ) -> Result<Vec<SourceFolder>, WpdError>;
    fn scan(
        &self,
        request: ScanRequest,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<ScanProgress>,
    ) -> Result<Vec<MediaObject>, WpdError>;
    fn transfer(
        &self,
        device_key: String,
        object_id: String,
        expected_size: Option<u64>,
        temp_path: PathBuf,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<TransferProgress>,
    ) -> Result<TransferOutcome, WpdError>;
}

impl PortableDeviceClient for WpdService {
    fn list_devices(&self) -> Result<Vec<DeviceSummary>, WpdError> {
        WpdService::list_devices(self)
    }

    fn list_folders(
        &self,
        device_key: String,
        parent: Option<SourceFolder>,
    ) -> Result<Vec<SourceFolder>, WpdError> {
        WpdService::list_folders(self, device_key, parent)
    }

    fn scan(
        &self,
        request: ScanRequest,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<ScanProgress>,
    ) -> Result<Vec<MediaObject>, WpdError> {
        WpdService::scan(self, request, control, progress)
    }

    fn transfer(
        &self,
        device_key: String,
        object_id: String,
        expected_size: Option<u64>,
        temp_path: PathBuf,
        control: Arc<ControlFlags>,
        progress: mpsc::Sender<TransferProgress>,
    ) -> Result<TransferOutcome, WpdError> {
        WpdService::transfer(
            self,
            device_key,
            object_id,
            expected_size,
            temp_path,
            control,
            progress,
        )
    }
}

#[cfg(target_os = "windows")]
mod platform;

#[cfg(not(target_os = "windows"))]
mod platform {
    use super::*;

    pub(super) fn run_worker(
        receiver: mpsc::Receiver<Request>,
        init: mpsc::SyncSender<Result<(), WpdError>>,
    ) {
        let _ = init.send(Err(WpdError::UnsupportedPlatform));
        drop(receiver);
    }
}
