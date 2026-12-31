use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows_job;

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const EXIT_DRAIN_GRACE: Duration = Duration::from_secs(1);

pub(crate) struct CliProcess {
    child: Child,
    output: Receiver<ProcessLine>,
    #[cfg(windows)]
    job: Option<windows_job::ProcessJob>,
}

pub(crate) enum ProcessLine {
    Stdout(io::Result<String>),
    Diagnostic(String),
}

pub(crate) struct ProcessExit {
    pub(crate) status: io::Result<ExitStatus>,
    pub(crate) cancelled: bool,
}

impl CliProcess {
    pub(crate) fn start(mut command: Command, input: Vec<u8>, live: bool) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if live { Stdio::piped() } else { Stdio::null() });
        hide_console(&mut command);
        #[cfg(windows)]
        let job = live.then(windows_job::ProcessJob::new).transpose()?;
        let mut child = command.spawn()?;
        #[cfg(windows)]
        if let Some(job) = &job
            && let Err(error) = job.assign(&child)
        {
            terminate_tree(&mut child);
            let _ = child.wait();
            return Err(error);
        }
        let mut stdin = child.stdin.take().expect("CLI child has piped stdin");
        let stdout = child.stdout.take().expect("CLI child has piped stdout");

        thread::spawn(move || {
            // Closing stdin delimits the request and ends a single-turn stream session.
            let _ = stdin.write_all(&input);
        });
        let (sender, receiver) = mpsc::channel();
        if let Some(stderr) = child.stderr.take() {
            let sender = sender.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut buf = Vec::new();
                while reader
                    .read_until(b'\n', &mut buf)
                    .is_ok_and(|read| read != 0)
                {
                    if sender
                        .send(ProcessLine::Diagnostic(
                            String::from_utf8_lossy(&buf).into_owned(),
                        ))
                        .is_err()
                    {
                        break;
                    }
                    buf.clear();
                }
            });
        }
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let read_failed = line
                    .as_ref()
                    .is_err_and(|error| error.kind() != io::ErrorKind::InvalidData);
                if sender.send(ProcessLine::Stdout(line)).is_err() || read_failed {
                    break;
                }
            }
        });

        Ok(Self {
            child,
            output: receiver,
            #[cfg(windows)]
            job,
        })
    }

    pub(crate) fn collect(
        mut self,
        cancel: &AtomicBool,
        mut on_line: impl FnMut(ProcessLine),
    ) -> ProcessExit {
        let mut output_closed = false;
        let mut cancelled = false;
        let mut last_output = Instant::now();
        let mut exited = None;
        let status = loop {
            if exited.is_none() {
                match self.child.try_wait() {
                    Ok(Some(status)) => {
                        exited = Some(status);
                        last_output = Instant::now();
                        // Finish any orphaned children that still hold the output pipes open.
                        #[cfg(windows)]
                        drop(self.job.take());
                    }
                    Err(error) => {
                        self.stop();
                        let _ = self.child.wait();
                        break Err(error);
                    }
                    Ok(None) if !cancelled && cancel.load(Ordering::Acquire) => {
                        cancelled = true;
                        self.stop();
                    }
                    Ok(None) => {}
                }
            }

            if let Some(status) = exited
                && (output_closed || last_output.elapsed() >= EXIT_DRAIN_GRACE)
            {
                break Ok(status);
            }
            if output_closed {
                thread::sleep(POLL_INTERVAL);
            } else {
                match self.output.recv_timeout(POLL_INTERVAL) {
                    Ok(line) => {
                        last_output = Instant::now();
                        on_line(line);
                    }
                    Err(RecvTimeoutError::Disconnected) => output_closed = true,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        };
        ProcessExit { status, cancelled }
    }

    fn stop(&mut self) {
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            drop(job);
            return;
        }
        terminate_tree(&mut self.child);
    }
}

fn terminate_tree(child: &mut Child) {
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        let executable = Path::new(&system_root)
            .join("System32")
            .join("taskkill.exe");
        if executable.is_absolute() {
            let mut command = Command::new(executable);
            command
                .args(["/PID", &child.id().to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            hide_console(&mut command);
            if command.status().is_ok_and(|status| status.success()) {
                return;
            }
        }
    }
    let _ = child.kill();
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_: &mut Command) {}
