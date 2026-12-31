use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(crate) struct MockProcess {
    child: Child,
    stdout: Receiver<io::Result<String>>,
}

pub(crate) struct ProcessExit {
    pub(crate) status: io::Result<ExitStatus>,
    pub(crate) cancelled: bool,
}

impl MockProcess {
    pub(crate) fn start(
        executable: &Path,
        provider: &str,
        workspace: &Path,
        input: Vec<u8>,
    ) -> io::Result<Self> {
        let mut command = Command::new(executable);
        command
            .args(["--mock-cli", provider])
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        hide_console(&mut command);
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("mock child has piped stdin");
        let stdout = child.stdout.take().expect("mock child has piped stdout");

        thread::spawn(move || {
            // Closing stdin after this write is the fixture's request delimiter.
            let _ = stdin.write_all(&input);
        });
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let read_failed = line.is_err();
                if sender.send(line).is_err() || read_failed {
                    break;
                }
            }
        });

        Ok(Self {
            child,
            stdout: receiver,
        })
    }

    pub(crate) fn collect(
        mut self,
        cancel: &AtomicBool,
        mut on_line: impl FnMut(io::Result<String>),
    ) -> ProcessExit {
        let mut stdout_closed = false;
        let mut cancelled = false;
        let status = loop {
            let status = self.child.try_wait();
            match status {
                Ok(Some(status)) if stdout_closed => break Ok(status),
                Err(error) => {
                    terminate_tree(&mut self.child);
                    let _ = self.child.wait();
                    break Err(error);
                }
                Ok(None) if !cancelled && cancel.load(Ordering::Acquire) => {
                    cancelled = true;
                    terminate_tree(&mut self.child);
                }
                _ => {}
            }

            if stdout_closed {
                thread::sleep(POLL_INTERVAL);
            } else {
                match self.stdout.recv_timeout(POLL_INTERVAL) {
                    Ok(line) => on_line(line),
                    Err(RecvTimeoutError::Disconnected) => stdout_closed = true,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        };
        ProcessExit { status, cancelled }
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
