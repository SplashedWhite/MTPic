use super::{Request, TransferOutcome, TransferProgress, WpdError};
use mtpic_core::{
    ControlDecision, ControlFlags, DeviceSummary, MediaKind, MediaObject, ScanProgress,
    ScanRequest, SourceFolder, classify_media, is_excluded_directory, short_fingerprint,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::ptr;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::{E_FAIL, GENERIC_READ};
use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToFileTime};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::PSTF_UTC;
use windows::core::HRESULT;
use windows::core::{GUID, PCWSTR, PWSTR, w};

const DEVICE_ROOT_ID: &str = "DEVICE";
const CHILD_BATCH_SIZE: usize = 128;
const SCAN_PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

struct ScanProgressEmitter<'a> {
    sender: &'a mpsc::Sender<ScanProgress>,
    last_sent: Option<Instant>,
}

impl<'a> ScanProgressEmitter<'a> {
    fn new(sender: &'a mpsc::Sender<ScanProgress>) -> Self {
        Self {
            sender,
            last_sent: None,
        }
    }

    fn emit(&mut self, progress: ScanProgress, force: bool) -> bool {
        self.emit_at(progress, Instant::now(), force)
    }

    fn emit_at(&mut self, progress: ScanProgress, now: Instant, force: bool) -> bool {
        if !force
            && self
                .last_sent
                .is_some_and(|last_sent| now.duration_since(last_sent) < SCAN_PROGRESS_INTERVAL)
        {
            return false;
        }
        let _ = self.sender.send(progress);
        self.last_sent = Some(now);
        true
    }
}

pub(super) fn run_worker(
    receiver: mpsc::Receiver<Request>,
    init: mpsc::SyncSender<Result<(), WpdError>>,
) {
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|error| windows_error("initialize COM", error));
    if let Err(error) = initialized {
        let _ = init.send(Err(error));
        return;
    }

    let mut worker = match Worker::new() {
        Ok(worker) => {
            let _ = init.send(Ok(()));
            worker
        }
        Err(error) => {
            let _ = init.send(Err(error));
            unsafe { CoUninitialize() };
            return;
        }
    };

    while let Ok(request) = receiver.recv() {
        match request {
            Request::ListDevices {
                reset_session,
                reply,
            } => {
                let _ = reply.send(worker.list_devices(reset_session));
            }
            Request::ListFolders {
                device_key,
                parent,
                reply,
            } => {
                let _ = reply.send(worker.list_folders(&device_key, parent.as_ref()));
            }
            Request::Scan {
                request,
                control,
                progress,
                reply,
            } => {
                let _ = reply.send(worker.scan(&request, &control, &progress));
            }
            Request::Transfer {
                device_key,
                object_id,
                expected_size,
                temp_path,
                control,
                progress,
                reply,
            } => {
                let result = worker.transfer(
                    &device_key,
                    &object_id,
                    expected_size,
                    &temp_path,
                    &control,
                    &progress,
                );
                let _ = reply.send(result);
            }
        }
    }

    worker.close_session();
    unsafe { CoUninitialize() };
}

struct Worker {
    manager: IPortableDeviceManager,
    known_devices: HashMap<String, String>,
    session: Option<DeviceSession>,
}

struct DeviceSession {
    key: String,
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    resources: IPortableDeviceResources,
    summary: DeviceSummary,
}

#[derive(Debug, Clone)]
struct ObjectProperties {
    name: String,
    original_file_name: Option<String>,
    persistent_id: Option<String>,
    content_type: Option<GUID>,
    functional_category: Option<GUID>,
    size: Option<u64>,
    modified_unix_ms: Option<i64>,
    created_unix_ms: Option<i64>,
}

impl Worker {
    fn new() -> Result<Self, WpdError> {
        let manager = unsafe {
            CoCreateInstance::<_, IPortableDeviceManager>(
                &PortableDeviceManager,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|error| windows_error("create PortableDeviceManager", error))?;
        Ok(Self {
            manager,
            known_devices: HashMap::new(),
            session: None,
        })
    }

    fn close_session(&mut self) {
        if let Some(session) = self.session.take() {
            unsafe {
                let _ = session.device.Close();
            }
        }
    }

    fn list_devices(&mut self, reset_session: bool) -> Result<Vec<DeviceSummary>, WpdError> {
        if reset_session {
            self.close_session();
        }
        unsafe {
            self.manager
                .RefreshDeviceList()
                .map_err(|error| windows_error("refresh device list", error))?;
        }
        let pnp_ids = self.enumerate_pnp_ids()?;
        let mut devices = Vec::with_capacity(pnp_ids.len());
        self.known_devices.clear();

        for pnp_id in pnp_ids {
            let friendly_name = manager_string(&self.manager, &pnp_id, ManagerString::Friendly)
                .unwrap_or_else(|| "Android device".into());
            let manufacturer = manager_string(&self.manager, &pnp_id, ManagerString::Manufacturer);
            let fallback_key = format!("pnp:{}", short_fingerprint(&[&pnp_id]));
            let mut summary = DeviceSummary {
                key: fallback_key,
                pnp_id: pnp_id.clone(),
                friendly_name,
                manufacturer,
                model: None,
                serial_number: None,
                connected: true,
            };

            if let Ok(session) = open_session(&pnp_id, summary.clone()) {
                summary = session.summary.clone();
                unsafe {
                    let _ = session.device.Close();
                }
            }
            self.known_devices
                .insert(summary.key.clone(), pnp_id.clone());
            devices.push(summary);
        }
        if self
            .session
            .as_ref()
            .is_some_and(|session| !self.known_devices.contains_key(&session.key))
        {
            self.close_session();
        }
        Ok(devices)
    }

    fn enumerate_pnp_ids(&self) -> Result<Vec<String>, WpdError> {
        let mut count = 0_u32;
        unsafe {
            let _ = self.manager.GetDevices(ptr::null_mut(), &mut count);
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut pointers = vec![PWSTR::null(); count as usize];
        unsafe {
            self.manager
                .GetDevices(pointers.as_mut_ptr(), &mut count)
                .map_err(|error| windows_error("enumerate devices", error))?;
        }
        pointers.truncate(count as usize);
        Ok(pointers
            .into_iter()
            .filter(|pointer| !pointer.is_null())
            .map(|pointer| unsafe { take_pwstr(pointer) })
            .collect())
    }

    fn ensure_session(&mut self, device_key: &str) -> Result<&mut DeviceSession, WpdError> {
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.key == device_key)
        {
            return Ok(self.session.as_mut().expect("session checked above"));
        }
        self.close_session();
        if !self.known_devices.contains_key(device_key) {
            let _ = self.list_devices(false)?;
        }
        let pnp_id = self
            .known_devices
            .get(device_key)
            .cloned()
            .ok_or_else(|| WpdError::DeviceNotFound(device_key.into()))?;
        let friendly_name = manager_string(&self.manager, &pnp_id, ManagerString::Friendly)
            .unwrap_or_else(|| "Android device".into());
        let manufacturer = manager_string(&self.manager, &pnp_id, ManagerString::Manufacturer);
        let summary = DeviceSummary {
            key: device_key.into(),
            pnp_id: pnp_id.clone(),
            friendly_name,
            manufacturer,
            model: None,
            serial_number: None,
            connected: true,
        };
        self.session = Some(open_session(&pnp_id, summary)?);
        Ok(self.session.as_mut().expect("session just opened"))
    }

    fn list_folders(
        &mut self,
        device_key: &str,
        parent: Option<&SourceFolder>,
    ) -> Result<Vec<SourceFolder>, WpdError> {
        let session = self.ensure_session(device_key)?;
        if let Some(parent) = parent {
            return list_child_folders(session, parent);
        }

        let storages = enumerate_storages(session)?;
        let mut result = Vec::new();
        for storage in storages {
            let storage_folder = SourceFolder {
                object_id: storage.0.clone(),
                storage_key: storage.1.clone(),
                storage_name: storage.2.clone(),
                relative_path: String::new(),
                display_name: storage.2,
                selected_by_default: false,
                has_children: true,
            };
            result.extend(list_child_folders(session, &storage_folder)?);
        }
        Ok(result)
    }

    fn scan(
        &mut self,
        request: &ScanRequest,
        control: &Arc<ControlFlags>,
        progress_sender: &mpsc::Sender<ScanProgress>,
    ) -> Result<Vec<MediaObject>, WpdError> {
        let session = self.ensure_session(&request.device_key)?;
        let mut media = Vec::new();
        let mut progress = ScanProgress::default();
        let mut progress_emitter = ScanProgressEmitter::new(progress_sender);
        let mut stack = request
            .selected_folders
            .iter()
            .rev()
            .map(|folder| (folder.clone(), folder.relative_path.clone()))
            .collect::<Vec<_>>();

        while let Some((folder, folder_path)) = stack.pop() {
            if control.decision() == ControlDecision::CancelNow {
                return Err(WpdError::Cancelled);
            }
            progress.folders_scanned += 1;
            progress_emitter.emit(progress, true);
            let enumerator = child_object_enumerator(&session.content, &folder.object_id)?;
            loop {
                let (children, finished) = next_child_batch(&enumerator)?;
                for object_id in children {
                    if control.decision() == ControlDecision::CancelNow {
                        return Err(WpdError::Cancelled);
                    }
                    progress.objects_scanned += 1;
                    let properties = read_object_properties(&session.properties, &object_id)?;
                    let name = properties
                        .original_file_name
                        .clone()
                        .unwrap_or_else(|| properties.name.clone());
                    if is_folder(&properties) {
                        if !is_excluded_directory(&properties.name) {
                            let relative_path = join_source_path(&folder_path, &properties.name);
                            stack.push((
                                SourceFolder {
                                    object_id,
                                    storage_key: folder.storage_key.clone(),
                                    storage_name: folder.storage_name.clone(),
                                    relative_path: relative_path.clone(),
                                    display_name: properties.name,
                                    selected_by_default: false,
                                    has_children: true,
                                },
                                relative_path,
                            ));
                        }
                    } else if let Some(kind) =
                        classify_media(&name).or_else(|| match properties.content_type {
                            Some(content_type) if content_type == WPD_CONTENT_TYPE_IMAGE => {
                                Some(MediaKind::Image)
                            }
                            Some(content_type) if content_type == WPD_CONTENT_TYPE_VIDEO => {
                                Some(MediaKind::Video)
                            }
                            _ => None,
                        })
                    {
                        if (kind == MediaKind::Image && request.include_images)
                            || (kind == MediaKind::Video && request.include_videos)
                        {
                            let relative_path = join_source_path(&folder_path, &name);
                            progress.media_found += 1;
                            progress.bytes_found = progress
                                .bytes_found
                                .saturating_add(properties.size.unwrap_or(0));
                            media.push(MediaObject {
                                object_id,
                                parent_id: folder.object_id.clone(),
                                persistent_id: properties.persistent_id,
                                device_key: session.summary.key.clone(),
                                device_name: session.summary.friendly_name.clone(),
                                storage_key: folder.storage_key.clone(),
                                storage_name: folder.storage_name.clone(),
                                relative_path,
                                original_file_name: name,
                                size: properties.size,
                                modified_unix_ms: properties.modified_unix_ms,
                                created_unix_ms: properties.created_unix_ms,
                                kind,
                            });
                        }
                    }
                    progress_emitter.emit(progress, false);
                }
                if finished {
                    break;
                }
            }
            progress_emitter.emit(progress, true);
        }
        progress_emitter.emit(progress, true);
        Ok(media)
    }

    fn transfer(
        &mut self,
        device_key: &str,
        object_id: &str,
        expected_size: Option<u64>,
        temp_path: &Path,
        control: &Arc<ControlFlags>,
        progress_sender: &mpsc::Sender<TransferProgress>,
    ) -> Result<TransferOutcome, WpdError> {
        let session = self.ensure_session(device_key)?;
        if let Some(parent) = temp_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp_path)
            .map_err(|error| io_error(temp_path, error))?;

        let mut optimal_size = 0_u32;
        let mut stream = None;
        let object_id_wide = wide(object_id);
        unsafe {
            session
                .resources
                .GetStream(
                    PCWSTR(object_id_wide.as_ptr()),
                    &WPD_RESOURCE_DEFAULT,
                    STGM_READ.0,
                    &mut optimal_size,
                    &mut stream,
                )
                .map_err(|error| windows_error("open device stream", error))?;
        }
        let stream = stream.ok_or_else(|| WpdError::Windows {
            operation: "open device stream".into(),
            code: format_hresult(E_FAIL),
            message: "driver returned no stream".into(),
            retryable: false,
        })?;
        let buffer_size = if optimal_size == 0 {
            1024 * 1024
        } else {
            optimal_size.clamp(64 * 1024, 8 * 1024 * 1024) as usize
        };
        let mut buffer = vec![0_u8; buffer_size];
        let mut total = 0_u64;

        loop {
            if control.decision() == ControlDecision::CancelNow {
                drop(output);
                let _ = std::fs::remove_file(temp_path);
                return Err(WpdError::Cancelled);
            }
            let mut read = 0_u32;
            let result = unsafe {
                stream.Read(
                    buffer.as_mut_ptr().cast::<c_void>(),
                    buffer.len() as u32,
                    Some(&mut read),
                )
            };
            result
                .ok()
                .map_err(|_| hresult_error("read device stream", result))?;
            if read == 0 {
                break;
            }
            output
                .write_all(&buffer[..read as usize])
                .map_err(|error| io_error(temp_path, error))?;
            total = total.saturating_add(read as u64);
            let _ = progress_sender.send(TransferProgress {
                bytes_written: total,
                expected_bytes: expected_size,
                optimal_buffer_size: buffer_size,
            });
        }
        output.flush().map_err(|error| io_error(temp_path, error))?;
        drop(output);

        if let Some(expected) = expected_size {
            if total != expected {
                return Err(WpdError::SizeMismatch {
                    expected,
                    actual: total,
                });
            }
        }
        Ok(TransferOutcome {
            bytes_written: total,
            optimal_buffer_size: buffer_size,
        })
    }
}

fn open_session(pnp_id: &str, mut summary: DeviceSummary) -> Result<DeviceSession, WpdError> {
    let client: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| windows_error("create client information", error))?;
    unsafe {
        client
            .SetStringValue(&WPD_CLIENT_NAME, w!("MTPic"))
            .map_err(|error| windows_error("set client name", error))?;
        client
            .SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 0)
            .map_err(|error| windows_error("set client version", error))?;
        client
            .SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 1)
            .map_err(|error| windows_error("set client version", error))?;
        client
            .SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)
            .map_err(|error| windows_error("set client version", error))?;
        client
            .SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, GENERIC_READ.0)
            .map_err(|error| windows_error("set read-only access", error))?;
        client
            .SetUnsignedIntegerValue(
                &WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
                SECURITY_IMPERSONATION.0,
            )
            .map_err(|error| windows_error("set client security", error))?;
    }

    let device: IPortableDevice =
        unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| windows_error("create portable device", error))?;
    let pnp_id_wide = wide(pnp_id);
    unsafe {
        device
            .Open(PCWSTR(pnp_id_wide.as_ptr()), &client)
            .map_err(|error| windows_error("open portable device read-only", error))?;
    }
    let content =
        unsafe { device.Content() }.map_err(|error| windows_error("get device content", error))?;
    let properties = unsafe { content.Properties() }
        .map_err(|error| windows_error("get device properties", error))?;
    let resources = unsafe { content.Transfer() }
        .map_err(|error| windows_error("get device resources", error))?;

    let device_values = read_values(
        &properties,
        DEVICE_ROOT_ID,
        &[
            &WPD_DEVICE_FRIENDLY_NAME,
            &WPD_DEVICE_MANUFACTURER,
            &WPD_DEVICE_MODEL,
            &WPD_DEVICE_SERIAL_NUMBER,
            &WPD_DEVICE_FUNCTIONAL_UNIQUE_ID,
            &WPD_DEVICE_MODEL_UNIQUE_ID,
        ],
    )?;
    summary.friendly_name = get_string(&device_values, &WPD_DEVICE_FRIENDLY_NAME)
        .filter(|value| !value.is_empty())
        .unwrap_or(summary.friendly_name);
    summary.manufacturer =
        get_string(&device_values, &WPD_DEVICE_MANUFACTURER).or(summary.manufacturer);
    summary.model = get_string(&device_values, &WPD_DEVICE_MODEL);
    summary.serial_number = get_string(&device_values, &WPD_DEVICE_SERIAL_NUMBER);
    let functional_id = get_string(&device_values, &WPD_DEVICE_FUNCTIONAL_UNIQUE_ID);
    let model_id = get_string(&device_values, &WPD_DEVICE_MODEL_UNIQUE_ID);
    summary.key = if let Some(serial) = summary.serial_number.as_deref().filter(|s| !s.is_empty()) {
        format!("serial:{}", short_fingerprint(&[serial]))
    } else if let Some(functional) = functional_id.as_deref().filter(|s| !s.is_empty()) {
        format!("device:{}", short_fingerprint(&[functional]))
    } else if let Some(model) = model_id.as_deref().filter(|s| !s.is_empty()) {
        format!("model:{}", short_fingerprint(&[model, &summary.pnp_id]))
    } else {
        format!("pnp:{}", short_fingerprint(&[&summary.pnp_id]))
    };

    Ok(DeviceSession {
        key: summary.key.clone(),
        device,
        content,
        properties,
        resources,
        summary,
    })
}

fn enumerate_storages(session: &DeviceSession) -> Result<Vec<(String, String, String)>, WpdError> {
    let mut storages = Vec::new();
    for object_id in enumerate_children(&session.content, DEVICE_ROOT_ID)? {
        let properties = read_object_properties(&session.properties, &object_id)?;
        if properties.functional_category == Some(WPD_FUNCTIONAL_CATEGORY_STORAGE) {
            let name = if properties.name.is_empty() {
                format!("Storage {}", storages.len() + 1)
            } else {
                properties.name
            };
            let key = properties
                .persistent_id
                .map(|id| format!("storage:{}", short_fingerprint(&[&id])))
                .unwrap_or_else(|| {
                    format!(
                        "storage:{}",
                        short_fingerprint(&[&session.key, &object_id, &name])
                    )
                });
            storages.push((object_id, key, name));
        }
    }
    Ok(storages)
}

fn list_child_folders(
    session: &DeviceSession,
    parent: &SourceFolder,
) -> Result<Vec<SourceFolder>, WpdError> {
    let mut result = Vec::new();
    for object_id in enumerate_children(&session.content, &parent.object_id)? {
        let properties = read_object_properties(&session.properties, &object_id)?;
        if !is_folder(&properties) || is_excluded_directory(&properties.name) {
            continue;
        }
        let relative_path = join_source_path(&parent.relative_path, &properties.name);
        let selected_by_default = matches!(
            properties.name.to_ascii_lowercase().as_str(),
            "dcim" | "pictures" | "movies" | "download"
        );
        result.push(SourceFolder {
            object_id,
            storage_key: parent.storage_key.clone(),
            storage_name: parent.storage_name.clone(),
            relative_path,
            display_name: properties.name,
            selected_by_default,
            has_children: true,
        });
    }
    result.sort_by(|left, right| {
        right
            .selected_by_default
            .cmp(&left.selected_by_default)
            .then_with(|| {
                left.display_name
                    .to_lowercase()
                    .cmp(&right.display_name.to_lowercase())
            })
    });
    Ok(result)
}

fn enumerate_children(
    content: &IPortableDeviceContent,
    parent_id: &str,
) -> Result<Vec<String>, WpdError> {
    let enumerator = child_object_enumerator(content, parent_id)?;
    let mut output = Vec::new();
    loop {
        let (batch, finished) = next_child_batch(&enumerator)?;
        output.extend(batch);
        if finished {
            break;
        }
    }
    Ok(output)
}

fn child_object_enumerator(
    content: &IPortableDeviceContent,
    parent_id: &str,
) -> Result<IEnumPortableDeviceObjectIDs, WpdError> {
    let parent_id_wide = wide(parent_id);
    unsafe { content.EnumObjects(0, PCWSTR(parent_id_wide.as_ptr()), None) }
        .map_err(|error| windows_error("enumerate device objects", error))
}

fn next_child_batch(
    enumerator: &IEnumPortableDeviceObjectIDs,
) -> Result<(Vec<String>, bool), WpdError> {
    let mut pointers = vec![PWSTR::null(); CHILD_BATCH_SIZE];
    let mut fetched = 0_u32;
    let result = unsafe { enumerator.Next(&mut pointers, &mut fetched) };
    if result.is_err() {
        return Err(hresult_error("enumerate device objects", result));
    }
    let mut output = Vec::with_capacity(fetched as usize);
    for pointer in pointers.into_iter().take(fetched as usize) {
        if !pointer.is_null() {
            output.push(unsafe { take_pwstr(pointer) });
        }
    }
    Ok((output, fetched < CHILD_BATCH_SIZE as u32))
}

fn read_object_properties(
    properties: &IPortableDeviceProperties,
    object_id: &str,
) -> Result<ObjectProperties, WpdError> {
    let values = read_values(
        properties,
        object_id,
        &[
            &WPD_OBJECT_NAME,
            &WPD_OBJECT_ORIGINAL_FILE_NAME,
            &WPD_OBJECT_PERSISTENT_UNIQUE_ID,
            &WPD_OBJECT_CONTENT_TYPE,
            &WPD_FUNCTIONAL_OBJECT_CATEGORY,
            &WPD_OBJECT_SIZE,
            &WPD_OBJECT_DATE_MODIFIED,
            &WPD_OBJECT_DATE_CREATED,
        ],
    )?;
    Ok(ObjectProperties {
        name: get_string(&values, &WPD_OBJECT_NAME).unwrap_or_default(),
        original_file_name: get_string(&values, &WPD_OBJECT_ORIGINAL_FILE_NAME),
        persistent_id: get_string(&values, &WPD_OBJECT_PERSISTENT_UNIQUE_ID),
        content_type: get_guid(&values, &WPD_OBJECT_CONTENT_TYPE),
        functional_category: get_guid(&values, &WPD_FUNCTIONAL_OBJECT_CATEGORY),
        size: get_u64(&values, &WPD_OBJECT_SIZE),
        modified_unix_ms: get_filetime_ms(&values, &WPD_OBJECT_DATE_MODIFIED),
        created_unix_ms: get_filetime_ms(&values, &WPD_OBJECT_DATE_CREATED),
    })
}

fn read_values(
    properties: &IPortableDeviceProperties,
    object_id: &str,
    keys: &[&windows::Win32::Foundation::PROPERTYKEY],
) -> Result<IPortableDeviceValues, WpdError> {
    let collection: IPortableDeviceKeyCollection =
        unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| windows_error("create property key collection", error))?;
    for key in keys {
        unsafe {
            collection
                .Add(*key)
                .map_err(|error| windows_error("prepare property query", error))?;
        }
    }
    let object_id_wide = wide(object_id);
    unsafe { properties.GetValues(PCWSTR(object_id_wide.as_ptr()), &collection) }
        .map_err(|error| windows_error("read object properties", error))
}

fn get_string(
    values: &IPortableDeviceValues,
    key: &windows::Win32::Foundation::PROPERTYKEY,
) -> Option<String> {
    unsafe { values.GetStringValue(key) }
        .ok()
        .filter(|pointer| !pointer.is_null())
        .map(|pointer| unsafe { take_pwstr(pointer) })
}

fn get_guid(
    values: &IPortableDeviceValues,
    key: &windows::Win32::Foundation::PROPERTYKEY,
) -> Option<GUID> {
    unsafe { values.GetGuidValue(key) }.ok()
}

fn get_u64(
    values: &IPortableDeviceValues,
    key: &windows::Win32::Foundation::PROPERTYKEY,
) -> Option<u64> {
    unsafe { values.GetUnsignedLargeIntegerValue(key) }.ok()
}

fn get_filetime_ms(
    values: &IPortableDeviceValues,
    key: &windows::Win32::Foundation::PROPERTYKEY,
) -> Option<i64> {
    let mut value = unsafe { values.GetValue(key) }.ok()?;
    let filetime = unsafe { PropVariantToFileTime(&value, PSTF_UTC) }.ok();
    unsafe {
        let _ = PropVariantClear(&mut value);
    }
    let filetime = filetime?;
    let ticks = ((filetime.dwHighDateTime as u64) << 32) | filetime.dwLowDateTime as u64;
    let milliseconds_since_1601 = ticks / 10_000;
    milliseconds_since_1601
        .checked_sub(11_644_473_600_000)
        .map(|value| value as i64)
}

fn is_folder(properties: &ObjectProperties) -> bool {
    properties.content_type == Some(WPD_CONTENT_TYPE_FOLDER)
}

fn join_source_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.into()
    } else {
        format!("{}/{}", parent.trim_end_matches('/'), child)
    }
}

enum ManagerString {
    Friendly,
    Manufacturer,
}

fn manager_string(
    manager: &IPortableDeviceManager,
    pnp_id: &str,
    kind: ManagerString,
) -> Option<String> {
    let wide_id = wide(pnp_id);
    let mut length = 0_u32;
    unsafe {
        match kind {
            ManagerString::Friendly => {
                let _ = manager.GetDeviceFriendlyName(
                    PCWSTR(wide_id.as_ptr()),
                    PWSTR::null(),
                    &mut length,
                );
            }
            ManagerString::Manufacturer => {
                let _ = manager.GetDeviceManufacturer(
                    PCWSTR(wide_id.as_ptr()),
                    PWSTR::null(),
                    &mut length,
                );
            }
        }
    }
    if length == 0 {
        return None;
    }
    let mut buffer = vec![0_u16; length as usize];
    let result = unsafe {
        match kind {
            ManagerString::Friendly => manager.GetDeviceFriendlyName(
                PCWSTR(wide_id.as_ptr()),
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            ),
            ManagerString::Manufacturer => manager.GetDeviceManufacturer(
                PCWSTR(wide_id.as_ptr()),
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            ),
        }
    };
    result.ok()?;
    Some(String::from_utf16_lossy(
        &buffer[..buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len())],
    ))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn take_pwstr(pointer: PWSTR) -> String {
    let mut length = 0_usize;
    while unsafe { *pointer.0.add(length) } != 0 {
        length += 1;
    }
    let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer.0, length) });
    unsafe { CoTaskMemFree(Some(pointer.0.cast())) };
    value
}

fn io_error(path: &Path, error: std::io::Error) -> WpdError {
    WpdError::Io {
        path: path.to_owned(),
        message: error.to_string(),
    }
}

fn windows_error(operation: &str, error: windows::core::Error) -> WpdError {
    hresult_error(operation, error.code())
}

fn hresult_error(operation: &str, code: HRESULT) -> WpdError {
    let raw = code.0 as u32;
    let disconnected = matches!(raw, 0x8007_048F | 0x8007_001F | 0x8007_0015 | 0x802A_0006);
    let retryable = matches!(raw, 0x8007_00AA | 0x8007_05B4 | 0x8004_0078 | 0x802A_0007);
    let message = windows::core::Error::from(code).message();
    if disconnected {
        WpdError::DeviceDisconnected {
            operation: operation.into(),
            code: format_hresult(code),
            message,
        }
    } else {
        WpdError::Windows {
            operation: operation.into(),
            code: format_hresult(code),
            message,
            retryable,
        }
    }
}

fn format_hresult(code: HRESULT) -> String {
    format!("0x{:08X}", code.0 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_progress_is_throttled_but_forced_updates_are_delivered() {
        let (sender, receiver) = mpsc::channel();
        let mut emitter = ScanProgressEmitter::new(&sender);
        let started = Instant::now();
        let progress = ScanProgress {
            folders_scanned: 1,
            objects_scanned: 1,
            media_found: 1,
            bytes_found: 4,
        };

        assert!(emitter.emit_at(progress, started, false));
        assert!(!emitter.emit_at(progress, started + Duration::from_millis(199), false));
        assert!(emitter.emit_at(progress, started + Duration::from_millis(200), false));
        assert!(emitter.emit_at(progress, started + Duration::from_millis(201), true));
        assert_eq!(receiver.try_iter().count(), 3);
    }
}
