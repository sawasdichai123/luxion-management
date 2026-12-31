mod fixture;
mod protocol;

use crate::domain::{Provider, RunEvent, RunRequest};
use crate::process::MockProcess;
use protocol::Stream;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::ExitCode;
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
    let process = MockProcess::start(
        executable,
        provider_argument(&request.provider),
        &request.workspace,
        input,
    )?;
    let (sender, events) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let run_cancel = Arc::clone(&cancel);
    let worker = thread::spawn(move || {
        let id = request.id;
        let mut stream = Stream::new(request.provider);
        let _ = sender.send(RunEvent::Started { id });
        let exit = process.collect(&run_cancel, |line| {
            if let Some(text) = stream.read(line) {
                let _ = sender.send(RunEvent::Output { id, text });
            }
        });
        let _ = sender.send(RunEvent::Finished(stream.finish(id, exit)));
    });
    Ok(ActiveRun {
        events,
        cancel,
        worker: Some(worker),
    })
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
