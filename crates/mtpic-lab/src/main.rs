use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use mtpic_core::{
    ControlFlags, Database, ImportEvent, ScanEvent, ScanRequest, collision_path, partial_path,
};
use mtpic_wpd::{ImportEngine, TransferProgress, WpdService};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Instant;

#[derive(Debug, Parser)]
#[command(name = "mtpic-lab", version, about = "MTPic WPD validation utility")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List portable devices currently exposed by Windows WPD.
    Devices,
    /// List source folders. Omit --parent to list storage roots.
    Folders {
        #[arg(long)]
        device: Option<String>,
    },
    /// Scan default Android media folders and print an import summary.
    Scan {
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        destination: PathBuf,
    },
    /// Copy one WPD object to a local file.
    Pull {
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        object_id: String,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        size: Option<u64>,
    },
    /// Scan and import the default media folders.
    Import {
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        destination: PathBuf,
        /// Limit the validation run to the first N pending files.
        #[arg(long)]
        limit: Option<usize>,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mtpic=info".into()),
        )
        .with_target(false)
        .init();
    let cli = Cli::parse();
    let service = WpdService::spawn().context("failed to start the WPD worker")?;

    match cli.command {
        Command::Devices => {
            let devices = service.list_devices()?;
            println!("{}", serde_json::to_string_pretty(&devices)?);
        }
        Command::Folders { device } => {
            let device = select_device(&service, device)?;
            let folders = service.list_folders(device.key, None)?;
            println!("{}", serde_json::to_string_pretty(&folders)?);
        }
        Command::Scan {
            device,
            destination,
        } => {
            let device = select_device(&service, device)?;
            let folders = default_folders(&service, &device.key)?;
            let database = Arc::new(Database::open_default()?);
            let engine = ImportEngine::new(service, database);
            let request = scan_request(device.key, folders, destination);
            let plan = engine.build_plan(
                request,
                Arc::new(ControlFlags::default()),
                Arc::new(print_scan_event),
            )?;
            println!("{}", serde_json::to_string_pretty(&plan.summary)?);
        }
        Command::Pull {
            device,
            object_id,
            output,
            size,
        } => {
            let device = select_device(&service, device)?;
            if output.exists() {
                bail!(
                    "refusing to overwrite existing output: {}",
                    output.display()
                );
            }
            let job_id = "lab-pull";
            let temp = partial_path(&output, job_id);
            let (progress_sender, progress_receiver) = mpsc::channel::<TransferProgress>();
            let printer = std::thread::spawn(move || {
                while let Ok(progress) = progress_receiver.recv() {
                    eprint!("\r{} bytes", progress.bytes_written);
                }
            });
            let result = service.transfer(
                device.key,
                object_id,
                size,
                temp.clone(),
                Arc::new(ControlFlags::default()),
                progress_sender,
            )?;
            let _ = printer.join();
            if output.exists() {
                let collision = collision_path(&output, "labpull");
                std::fs::rename(&temp, &collision)?;
                println!(
                    "\nSaved {} bytes to {}",
                    result.bytes_written,
                    collision.display()
                );
            } else {
                std::fs::rename(&temp, &output)?;
                println!(
                    "\nSaved {} bytes to {}",
                    result.bytes_written,
                    output.display()
                );
            }
        }
        Command::Import {
            device,
            destination,
            limit,
        } => {
            let device = select_device(&service, device)?;
            let folders = default_folders(&service, &device.key)?;
            let database = Arc::new(Database::open_default()?);
            let engine = ImportEngine::new(service, database);
            let request = scan_request(device.key, folders, destination);
            let mut plan = engine.build_plan(
                request,
                Arc::new(ControlFlags::default()),
                Arc::new(print_scan_event),
            )?;
            if let Some(limit) = limit {
                plan.items.truncate(limit);
                plan.summary.media_count = plan.items.len() as u64;
                plan.summary.total_bytes =
                    plan.items.iter().filter_map(|item| item.media.size).sum();
            }
            let started = Instant::now();
            let result = engine.execute_plan(
                &plan,
                Arc::new(ControlFlags::default()),
                Arc::new(print_import_event),
            )?;
            println!(
                "Completed {} files ({} bytes) in {:.2}s, {} failures",
                result.completed_files,
                result.completed_bytes,
                started.elapsed().as_secs_f64(),
                result.failed_files
            );
        }
    }
    Ok(())
}

fn select_device(
    service: &WpdService,
    requested: Option<String>,
) -> Result<mtpic_core::DeviceSummary> {
    let devices = service.list_devices()?;
    if let Some(requested) = requested {
        return devices
            .into_iter()
            .find(|device| device.key == requested || device.pnp_id == requested)
            .ok_or_else(|| anyhow!("device not found: {requested}"));
    }
    match devices.len() {
        0 => bail!("no MTP device found; unlock the phone and select File transfer / MTP"),
        1 => Ok(devices.into_iter().next().expect("length checked")),
        _ => bail!("multiple devices found; pass --device with a key from `mtpic-lab devices`"),
    }
}

fn default_folders(
    service: &WpdService,
    device_key: &str,
) -> Result<Vec<mtpic_core::SourceFolder>> {
    let all = service.list_folders(device_key.to_owned(), None)?;
    let selected = all
        .iter()
        .filter(|folder| folder.selected_by_default)
        .cloned()
        .collect::<Vec<_>>();
    if selected.is_empty() {
        bail!(
            "the device exposes no default DCIM/Pictures/Movies/Download folders; inspect `folders` output"
        );
    }
    Ok(selected)
}

fn scan_request(
    device_key: String,
    selected_folders: Vec<mtpic_core::SourceFolder>,
    destination_root: PathBuf,
) -> ScanRequest {
    ScanRequest {
        device_key,
        selected_folders,
        include_images: true,
        include_videos: true,
        destination_root,
    }
}

fn print_scan_event(event: ScanEvent) {
    match event {
        ScanEvent::Progress {
            objects_scanned,
            media_found,
            bytes_found,
            ..
        } => eprint!(
            "\rScanned {objects_scanned} objects, found {media_found} media files ({bytes_found} bytes)"
        ),
        ScanEvent::Completed { .. } => eprintln!(),
        ScanEvent::Failed { message } | ScanEvent::DeviceDisconnected { message } => {
            eprintln!("\n{message}")
        }
        ScanEvent::Started { .. } => {}
    }
}

fn print_import_event(event: ImportEvent) {
    match event {
        ImportEvent::Progress { job } => eprint!(
            "\r{}/{} files, {} bytes, {:.1} MiB/s, {} failures",
            job.completed_files,
            job.total_files,
            job.completed_bytes,
            job.bytes_per_second / 1024.0 / 1024.0,
            job.failed_files,
        ),
        ImportEvent::FileFailed { failure } => {
            eprintln!("\nFailed {}: {}", failure.source_path, failure.message)
        }
        ImportEvent::Completed { .. } | ImportEvent::Cancelled { .. } => eprintln!(),
        ImportEvent::DeviceDisconnected { job } | ImportEvent::Paused { job } => {
            eprintln!("\nPaused: {}", job.message.unwrap_or_default())
        }
        ImportEvent::Failed { message, .. } => eprintln!("\n{message}"),
        ImportEvent::Started { .. } => {}
    }
}
