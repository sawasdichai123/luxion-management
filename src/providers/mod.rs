mod fixture;
mod live;
mod protocol;

pub(crate) use live::CODEX_ISOLATION_ARGS;
pub use live::{AGY_LIVE_MODEL, configure_subscription_command, live_access_supported};

use crate::domain::{Provider, RunEvent, RunKind, RunRequest};
use crate::process::CliProcess;
use protocol::Stream;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

pub struct ActiveRun {
    pub events: mpsc::Receiver<RunEvent>,
    pub cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for ActiveRun {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub fn start_mock(request: RunRequest, executable: &Path) -> io::Result<ActiveRun> {
    let input = serde_json::to_vec(&request).map_err(io::Error::other)?;
    let mut command = Command::new(executable);
    command
        .args(["--mock-cli", provider_argument(&request.provider)])
        .current_dir(&request.workspace);
    let process = CliProcess::start(command, input, false)?;
    Ok(observe(request, process, false))
}

/// Starts one provider executable after the caller has checked subscription readiness.
pub fn start_live(request: RunRequest, executable: &Path) -> io::Result<ActiveRun> {
    let (command, input) = live::prepare(&request, executable)?;
    let process = CliProcess::start(command, input, true)?;
    Ok(observe(request, process, true))
}

fn observe(request: RunRequest, process: CliProcess, live: bool) -> ActiveRun {
    let (sender, events) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let run_cancel = Arc::clone(&cancel);
    let worker = thread::spawn(move || {
        let id = request.id;
        let mut stream = Stream::new(request.provider, live && request.kind == RunKind::Plan);
        let _ = sender.send(RunEvent::Started { id });
        let exit = process.collect(&run_cancel, |line| {
            if let Some(text) = stream.read(line) {
                let _ = sender.send(RunEvent::Output { id, text });
            }
        });
        let _ = sender.send(RunEvent::Finished(stream.finish(id, exit)));
    });
    ActiveRun {
        events,
        cancel,
        worker: Some(worker),
    }
}

pub fn run_mock_cli(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(provider) = args.next() else {
        return ExitCode::FAILURE;
    };
    if args.next().is_some() {
        return ExitCode::FAILURE;
    }
    let Ok(request) = serde_json::from_reader::<_, RunRequest>(io::stdin().lock()) else {
        return ExitCode::FAILURE;
    };
    if provider != provider_argument(&request.provider) {
        return ExitCode::FAILURE;
    }
    match fixture::run(&request, &mut io::stdout().lock()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

fn provider_argument(provider: &Provider) -> &'static str {
    match provider {
        Provider::Gpt => "gpt",
        Provider::Antigravity => "antigravity",
    }
}
