#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use luxion_management::{app::Coordinator, providers, ui::DesktopApp};
use std::{env, fs, path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some(std::ffi::OsStr::new("--mock-cli")) {
        return providers::run_mock_cli(args);
    }
    let smoke_test = mode.as_deref() == Some(std::ffi::OsStr::new("--smoke-test"));
    if let Err(error) = launch(smoke_test) {
        eprintln!("{error}");
        if !smoke_test {
            rfd::MessageDialog::new()
                .set_title("Luxion Management")
                .set_level(rfd::MessageLevel::Error)
                .set_description(&error)
                .show();
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn launch(smoke_test: bool) -> Result<(), String> {
    let local_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| env::var_os("XDG_DATA_HOME").map(PathBuf::from))
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| "ไม่พบโฟลเดอร์ข้อมูลส่วนตัวของผู้ใช้".to_owned())?
        .join("Luxion");
    fs::create_dir_all(&local_data).map_err(|error| error.to_string())?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(local_data.join("app.lock"))
        .map_err(|error| error.to_string())?;
    lock.try_lock()
        .map_err(|error| format!("เปิดฐานข้อมูล Luxion แบบใช้แอปเดียวไม่ได้ ({error})"))?;
    let startup_marker = if smoke_test {
        let marker = local_data.join("desktop-ready");
        if let Err(error) = fs::remove_file(&marker)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("ล้างไฟล์สถานะ smoke test เดิมไม่ได้ ({error})"));
        }
        Some(marker)
    } else {
        None
    };
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    let coordinator = Coordinator::open(&local_data.join("history.sqlite3"), executable)?;
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1240.0, 820.0])
        .with_min_inner_size([760.0, 520.0]);
    if let Some(icon) = luxion_management::ui::app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Luxion Management",
        options,
        Box::new(|context| {
            Ok(Box::new(DesktopApp::new(
                coordinator,
                context,
                startup_marker,
            )))
        }),
    )
    .map_err(|error| error.to_string())
}
