use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows_job;

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const EXIT_DRAIN_GRACE: Duration = Duration::from_secs(1);
const CANCEL_DRAIN_GRACE: Duration = Duration::from_millis(250);
const MAX_STDOUT_LINE_BYTES: usize = 2 * 1024 * 1024;
const MAX_DIAGNOSTIC_LINE_BYTES: usize = 64 * 1024;
const OUTPUT_QUEUE_CAPACITY: usize = 256;

pub(crate) struct ManagedChild {
    pub(crate) child: Child,
    #[cfg(windows)]
    job: Option<windows_job::ProcessJob>,
}

impl ManagedChild {
    pub(crate) fn spawn(mut command: Command, use_job: bool) -> io::Result<Self> {
        hide_console(&mut command);
        #[cfg(windows)]
        let job = use_job.then(windows_job::ProcessJob::new).transpose()?;
        #[cfg(not(windows))]
        let _ = use_job;
        let mut child = command.spawn()?;
        #[cfg(windows)]
        if let Some(job) = &job
            && let Err(error) = job.assign(&child)
        {
            terminate_tree(&mut child);
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
        })
    }

    pub(crate) fn close_job(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
    }

    pub(crate) fn stop(&mut self) {
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            drop(job);
            return;
        }
        if self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        terminate_tree(&mut self.child);
    }
}

trait ProcessControl {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
    fn close_job(&mut self);
    fn stop(&mut self);
}

impl ProcessControl for ManagedChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    fn close_job(&mut self) {
        ManagedChild::close_job(self);
    }

    fn stop(&mut self) {
        ManagedChild::stop(self);
    }
}

pub(crate) struct CliProcess {
    managed: ManagedChild,
    output: Option<Receiver<ProcessLine>>,
}

impl Drop for CliProcess {
    fn drop(&mut self) {
        // Release the bounded-channel receiver before stopping the child so reader threads
        // blocked in sync_channel::send can unwind without deadlocking.
        drop(self.output.take());
        self.managed.stop();
    }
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
        let mut managed = ManagedChild::spawn(command, live)?;
        let mut stdin = managed
            .child
            .stdin
            .take()
            .expect("CLI child has piped stdin");
        let stdout = managed
            .child
            .stdout
            .take()
            .expect("CLI child has piped stdout");

        thread::spawn(move || {
            // Closing stdin delimits the request and ends a single-turn stream session.
            let _ = stdin.write_all(&input);
        });
        let (sender, receiver) = mpsc::sync_channel(OUTPUT_QUEUE_CAPACITY);
        if let Some(stderr) = managed.child.stderr.take() {
            spawn_stderr_reader(stderr, sender.clone(), MAX_DIAGNOSTIC_LINE_BYTES);
        }
        spawn_stdout_reader(stdout, sender, MAX_STDOUT_LINE_BYTES);

        Ok(Self {
            managed,
            output: Some(receiver),
        })
    }

    pub(crate) fn collect(
        mut self,
        cancel: &AtomicBool,
        on_line: impl FnMut(ProcessLine),
    ) -> ProcessExit {
        let exit = collect_with(
            &mut self.managed,
            &mut self.output,
            cancel,
            EXIT_DRAIN_GRACE,
            CANCEL_DRAIN_GRACE,
            on_line,
        );
        drop(self.output.take());
        exit
    }
}

enum LineRead {
    Eof,
    Line(Vec<u8>),
    TooLong(Vec<u8>),
}

fn read_bounded_line(reader: &mut impl BufRead, max_bytes: usize) -> io::Result<LineRead> {
    let mut buf = Vec::new();
    let mut oversized = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(if oversized {
                LineRead::TooLong(buf)
            } else if buf.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line(buf)
            });
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let slice = match newline {
            Some(index) => &available[..=index],
            None => available,
        };
        let slice_len = slice.len();
        if !oversized {
            let remaining = max_bytes.saturating_sub(buf.len());
            if slice_len <= remaining {
                buf.extend_from_slice(slice);
            } else {
                buf.extend_from_slice(&slice[..remaining]);
                oversized = true;
            }
        }
        reader.consume(slice_len);
        if newline.is_some() {
            return Ok(if oversized {
                LineRead::TooLong(buf)
            } else {
                LineRead::Line(buf)
            });
        }
    }
}

fn trim_line_ending(bytes: &mut Vec<u8>) {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
}

fn spawn_stdout_reader(
    stdout: impl Read + Send + 'static,
    sender: SyncSender<ProcessLine>,
    max_line_bytes: usize,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let message = match read_bounded_line(&mut reader, max_line_bytes) {
                Ok(LineRead::Eof) => break,
                Ok(LineRead::Line(mut bytes)) => {
                    trim_line_ending(&mut bytes);
                    ProcessLine::Stdout(
                        String::from_utf8(bytes)
                            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
                    )
                }
                Ok(LineRead::TooLong(_)) => ProcessLine::Stdout(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stdout line exceeded limit",
                ))),
                Err(error) => {
                    let _ = sender.send(ProcessLine::Stdout(Err(error)));
                    break;
                }
            };
            if sender.send(message).is_err() {
                break;
            }
        }
    })
}

fn spawn_stderr_reader(
    stderr: impl Read + Send + 'static,
    sender: SyncSender<ProcessLine>,
    max_line_bytes: usize,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        loop {
            let bytes = match read_bounded_line(&mut reader, max_line_bytes) {
                Ok(LineRead::Eof) => break,
                Ok(LineRead::Line(bytes) | LineRead::TooLong(bytes)) => bytes,
                Err(_) => break,
            };
            if sender
                .send(ProcessLine::Diagnostic(
                    String::from_utf8_lossy(&bytes).into_owned(),
                ))
                .is_err()
            {
                break;
            }
        }
    })
}

fn collect_with(
    control: &mut impl ProcessControl,
    output: &mut Option<Receiver<ProcessLine>>,
    cancel: &AtomicBool,
    exit_grace: Duration,
    cancel_grace: Duration,
    mut on_line: impl FnMut(ProcessLine),
) -> ProcessExit {
    let mut output_closed = false;
    let mut cancelled = false;
    let mut exit_deadline: Option<Instant> = None;
    let mut exited = None;
    let status = loop {
        if exited.is_none() {
            match control.try_wait() {
                Ok(Some(status)) => {
                    exited = Some(status);
                    let now = Instant::now();
                    let grace = if cancelled { cancel_grace } else { exit_grace };
                    exit_deadline = Some(match exit_deadline {
                        Some(existing) => existing.min(now + grace),
                        None => now + grace,
                    });
                    // Finish any orphaned children that still hold the output pipes open.
                    control.close_job();
                }
                Err(error) => {
                    drop(output.take());
                    control.stop();
                    let _ = control.wait();
                    break Err(error);
                }
                Ok(None) if !cancelled && cancel.load(Ordering::Acquire) => {
                    cancelled = true;
                    exit_deadline = Some(Instant::now() + cancel_grace);
                    control.stop();
                }
                Ok(None) => {}
            }
        }

        let deadline_reached = exit_deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if let Some(status) = exited
            && (output_closed || deadline_reached)
        {
            break Ok(status);
        }
        if cancelled && deadline_reached {
            drop(output.take());
            control.stop();
            break control.try_wait().and_then(|status| match status {
                Some(status) => Ok(status),
                None => control.wait(),
            });
        }
        if output_closed {
            thread::sleep(POLL_INTERVAL);
        } else if let Some(receiver) = output.as_ref() {
            let wait = exit_deadline.map_or(POLL_INTERVAL, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(POLL_INTERVAL)
            });
            match receiver.recv_timeout(wait) {
                Ok(line) => on_line(line),
                Err(RecvTimeoutError::Disconnected) => {
                    output_closed = true;
                    drop(output.take());
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        } else {
            output_closed = true;
        }
    };
    drop(output.take());
    ProcessExit { status, cancelled }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;

    struct FakeControl {
        exited: bool,
        stopped: bool,
        exit_ok: bool,
    }

    impl FakeControl {
        fn status(&self) -> ExitStatus {
            if self.exit_ok {
                ExitStatus::from_raw(0)
            } else {
                ExitStatus::from_raw(1)
            }
        }
    }

    impl ProcessControl for FakeControl {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok((self.exited || self.stopped).then(|| self.status()))
        }

        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.exited = true;
            Ok(self.status())
        }

        fn close_job(&mut self) {}

        fn stop(&mut self) {
            self.stopped = true;
        }
    }

    #[test]
    fn bounded_readers_propagate_oversized_stdout_and_truncate_stderr_safely() {
        let (sender, receiver) = mpsc::sync_channel(8);
        let stdout = Cursor::new(b"short\n0123456789abcdef\nnext\r\n".to_vec());
        spawn_stdout_reader(stdout, sender, 10).join().unwrap();

        let lines: Vec<_> = receiver.try_iter().collect();
        assert_eq!(lines.len(), 3);
        assert!(matches!(&lines[0], ProcessLine::Stdout(Ok(text)) if text == "short"));
        assert!(matches!(
            &lines[1],
            ProcessLine::Stdout(Err(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
        assert!(matches!(&lines[2], ProcessLine::Stdout(Ok(text)) if text == "next"));

        // Truncate inside a 3-byte Thai UTF-8 character ("ก" = E0 B8 81).
        let (sender, receiver) = mpsc::sync_channel(4);
        let stderr = Cursor::new("กขคงจ".as_bytes().to_vec());
        spawn_stderr_reader(stderr, sender, 5).join().unwrap();
        let lines: Vec<_> = receiver.try_iter().collect();
        assert_eq!(lines.len(), 1);
        match &lines[0] {
            ProcessLine::Diagnostic(text) => {
                assert!(text.starts_with('ก'));
                assert!(text.len() <= 5 + '\u{FFFD}'.len_utf8());
            }
            ProcessLine::Stdout(_) => panic!("expected diagnostic line"),
        }
    }

    #[test]
    fn dropping_bounded_receiver_unblocks_reader_thread() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let payload = "line\n".repeat(32).into_bytes();
        let reader = spawn_stdout_reader(Cursor::new(payload), sender, 32);
        // Drain nothing after filling the single slot, then drop the receiver.
        assert!(receiver.recv_timeout(Duration::from_secs(2)).is_ok());
        drop(receiver);
        reader.join().unwrap();
    }

    #[test]
    fn collect_enforces_fixed_post_exit_and_post_cancel_deadlines() {
        // Post-exit: continuous output must not reset the deadline indefinitely.
        let (sender, receiver) = mpsc::sync_channel(4);
        let producer = thread::spawn(move || {
            while sender.send(ProcessLine::Stdout(Ok("spam".into()))).is_ok() {
                thread::sleep(Duration::from_millis(1));
            }
        });
        let mut control = FakeControl {
            exited: true,
            stopped: false,
            exit_ok: true,
        };
        let mut output = Some(receiver);
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let exit = collect_with(
            &mut control,
            &mut output,
            &cancel,
            Duration::from_millis(60),
            Duration::from_millis(40),
            |_| {},
        );
        let elapsed = started.elapsed();
        assert!(exit.status.unwrap().success());
        assert!(!exit.cancelled);
        assert!(output.is_none());
        assert!(
            elapsed < Duration::from_secs(2),
            "post-exit drain exceeded bound: {elapsed:?}"
        );
        producer.join().unwrap();

        // Post-cancel: continuous output stops at the fixed cancel grace without deadlocking.
        let (sender, receiver) = mpsc::sync_channel(4);
        let producer = thread::spawn(move || {
            while sender.send(ProcessLine::Stdout(Ok("spam".into()))).is_ok() {
                thread::sleep(Duration::from_millis(1));
            }
        });
        let mut control = FakeControl {
            exited: false,
            stopped: false,
            exit_ok: false,
        };
        let mut output = Some(receiver);
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let exit = collect_with(
            &mut control,
            &mut output,
            &cancel,
            Duration::from_secs(5),
            Duration::from_millis(50),
            |_| {},
        );
        let elapsed = started.elapsed();
        assert!(exit.cancelled);
        assert!(control.stopped);
        assert!(output.is_none());
        assert!(
            elapsed < Duration::from_secs(2),
            "post-cancel drain exceeded bound: {elapsed:?}"
        );
        producer.join().unwrap();
    }
}
