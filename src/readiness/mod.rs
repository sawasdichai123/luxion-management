use crate::domain::Provider;
use crate::process::ManagedChild;
use crate::providers::{CODEX_ISOLATION_ARGS, configure_subscription_command};
use serde_json::{Value, json};
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(12);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_PROBE_OUTPUT_BYTES: usize = 512 * 1024;
const CANCELLED_MESSAGE: &str = "ยกเลิกการตรวจบัญชีแล้ว";
const PROBE_TIMEOUT_MESSAGE: &str = "Antigravity ตรวจบัญชีหรือโควต้าเกินเวลา";
const PROBE_OVERFLOW_MESSAGE: &str = "ผลตรวจจาก CLI เกินขนาด 512 KiB";
const PROBE_READ_ERROR_MESSAGE: &str = "อ่านผลตรวจจาก CLI ไม่ได้";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Readiness {
    Unchecked,
    Checking,
    Ready(String),
    Blocked(String),
}

pub(crate) struct Verified {
    pub(crate) executable: PathBuf,
    pub(crate) summary: String,
    pub(crate) checked: Instant,
}

pub(crate) struct CheckHandle {
    pub(crate) receiver: Receiver<Result<Verified, String>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for CheckHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn begin(provider: Provider, codex_billing_confirmed: bool) -> CheckHandle {
    let (sender, receiver) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let worker = thread::spawn(move || {
        let _ = sender.send(verify(provider, codex_billing_confirmed, &worker_cancel));
    });
    CheckHandle {
        receiver,
        cancel,
        worker: Some(worker),
    }
}

fn verify(
    provider: Provider,
    codex_billing_confirmed: bool,
    cancel: &AtomicBool,
) -> Result<Verified, String> {
    if provider == Provider::Gpt && !codex_billing_confirmed {
        return Err("ตรวจและยืนยันการปิดเติมเครดิตอัตโนมัติของ Codex ก่อน".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED_MESSAGE.into());
    }
    let executable = executable(provider)?;
    let summary = match provider {
        Provider::Gpt => verify_codex(&executable, cancel)?,
        Provider::Antigravity => verify_antigravity(&executable, cancel)?,
    };
    Ok(Verified {
        executable,
        summary,
        checked: Instant::now(),
    })
}

fn executable(provider: Provider) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if provider == Provider::Gpt {
        #[cfg(all(windows, target_arch = "x86_64"))]
        if let Some(appdata) = env::var_os("APPDATA") {
            candidates.push(PathBuf::from(appdata).join(
                "npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
            ));
        }
    } else if cfg!(windows)
        && let Some(local) = env::var_os("LOCALAPPDATA")
    {
        candidates.push(PathBuf::from(local).join("agy/bin/agy.exe"));
    }
    let name = match (provider, cfg!(windows)) {
        (Provider::Gpt, true) => "codex.exe",
        (Provider::Antigravity, true) => "agy.exe",
        (Provider::Gpt, false) => "codex",
        (Provider::Antigravity, false) => "agy",
    };
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(
            env::split_paths(&path)
                .filter(|part| part.is_absolute())
                .map(|dir| dir.join(name)),
        );
    }
    candidates
        .into_iter()
        .find(|path| path.is_absolute() && path.is_file())
        .ok_or_else(|| format!("ไม่พบไฟล์ {name} ของ CLI ที่ติดตั้งในเครื่อง"))
}

fn codex_probe_command(executable: &Path) -> Command {
    let mut command = probe_command(executable, Provider::Gpt);
    command
        .args(CODEX_ISOLATION_ARGS)
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped());
    command
}

fn verify_codex(executable: &Path, cancel: &AtomicBool) -> Result<String, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED_MESSAGE.into());
    }
    let command = codex_probe_command(executable);
    let mut probe = Probe::spawn(command)?;
    let mut input = probe
        .managed
        .child
        .stdin
        .take()
        .ok_or("เปิด stdin ของ Codex ไม่ได้")?;
    let handshake = json!({"id": 0, "method":"initialize", "params":{
        "clientInfo":{"name":"luxion", "version":env!("CARGO_PKG_VERSION")}
    }});
    send(&mut input, handshake)?;
    rpc_result(&probe.lines, 0, cancel)?;
    send(&mut input, json!({"method":"initialized"}))?;
    send(
        &mut input,
        json!({"id":1,"method":"account/read","params":{"refreshToken":false}}),
    )?;
    let account = rpc_result(&probe.lines, 1, cancel)?;
    send(
        &mut input,
        json!({"id":2,"method":"account/rateLimits/read"}),
    )?;
    let limits = rpc_result(&probe.lines, 2, cancel)?;
    codex_policy(&account, &limits)
}

fn codex_policy(account: &Value, limits: &Value) -> Result<String, String> {
    let plan = account["account"]["planType"].as_str().unwrap_or_default();
    if account["account"]["type"] != "chatgpt" || !matches!(plan, "plus" | "pro" | "prolite") {
        return Err("Codex ต้องใช้บัญชี ChatGPT แบบสมาชิกส่วนบุคคลที่ตรวจค่าเครดิตได้".into());
    }
    if limits["ordinaryUsageAllowed"].as_bool() != Some(true) {
        return Err("Codex รายงานว่าโควต้าตามแพ็กเกจยังใช้ไม่ได้".into());
    }
    let bucket = limits["rateLimitsByLimitId"]
        .get("codex")
        .or_else(|| {
            limits
                .get("rateLimits")
                .filter(|bucket| bucket["limitId"] == "codex")
        })
        .ok_or("ไม่พบข้อมูลโควต้า Codex")?;
    let credits = &bucket["credits"];
    let zero_balance = credits["balance"]
        .as_str()
        .and_then(|value| value.parse::<f64>().ok())
        == Some(0.0);
    if credits["hasCredits"].as_bool() != Some(false)
        || credits["unlimited"].as_bool() != Some(false)
        || !zero_balance
    {
        return Err("ยอดเครดิต Codex ต้องยืนยันได้ว่าเป็นศูนย์ก่อนรัน".into());
    }
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let window = &bucket[key];
        if window.is_null() {
            continue;
        }
        let used = window["usedPercent"]
            .as_f64()
            .filter(|used| (0.0..100.0).contains(used))
            .ok_or("โควต้า Codex หมดหรือตรวจยอดคงเหลือไม่ได้")?;
        let minutes = window["windowDurationMins"]
            .as_u64()
            .ok_or("ไม่พบช่วงเวลาโควต้า Codex")?;
        windows.push(format!("{minutes} นาที เหลือ {:.0}%", 100.0 - used));
    }
    if windows.is_empty() {
        return Err("ไม่พบช่วงเวลาของโควต้า Codex".into());
    }
    Ok(format!(
        "ChatGPT {plan} · {} · เครดิต 0",
        windows.join(" / ")
    ))
}

fn verify_antigravity(executable: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let auth = command_output(executable, &["login", "--status"], cancel)?;
    if !auth.trim().ends_with("(Google OAuth).") {
        return Err("Antigravity ต้องลงชื่อเข้าใช้ด้วยบัญชี Google OAuth".into());
    }
    let raw = command_output(executable, &["usage", "--json"], cancel)?;
    let data = serde_json::from_str(&raw).map_err(|_| "อ่านข้อมูลโควต้า Antigravity ไม่ได้")?;
    antigravity_policy(&data)
}

fn antigravity_policy(data: &Value) -> Result<String, String> {
    if data["status"] != "SUCCESS" {
        return Err("Antigravity ยังยืนยันโควต้าจากบัญชีสมาชิกไม่ได้".into());
    }
    let groups = data["command"]["data"]["groups"]
        .as_array()
        .ok_or("ไม่พบกลุ่มโควต้า Antigravity")?;
    let mut gemini = [None; 2];
    for group in groups {
        let buckets = group["buckets"]
            .as_array()
            .ok_or("ไม่พบรอบโควต้า Antigravity")?;
        for bucket in buckets {
            let index = match bucket["id"].as_str() {
                Some("gemini-5h") => 0,
                Some("gemini-weekly") => 1,
                _ => continue,
            };
            let left = bucket["remaining_fraction"]
                .as_f64()
                .filter(|left| *left > 0.0 && *left <= 1.0)
                .ok_or("Antigravity มีโควต้าหมดหรือตรวจยอดคงเหลือไม่ได้")?;
            if gemini[index].replace(left).is_some() {
                return Err("ข้อมูลโควต้า Gemini มีช่วงเวลาซ้ำ".into());
            }
        }
    }
    let [Some(five_hour), Some(weekly)] = gemini else {
        return Err("ไม่พบโควต้า Gemini ทั้งรอบ 5 ชั่วโมงและรายสัปดาห์ของบัญชีสมาชิก".into());
    };
    Ok(format!(
        "Google OAuth · Gemini รอบ 5 ชม. เหลือ {:.0}% / รายสัปดาห์ {:.0}% · ปิดเครดิตเสริมในรอบที่รัน",
        five_hour * 100.0,
        weekly * 100.0
    ))
}

fn command_output(executable: &Path, args: &[&str], cancel: &AtomicBool) -> Result<String, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED_MESSAGE.into());
    }
    let mut command = probe_command(executable, Provider::Antigravity);
    command.args(args).stdin(Stdio::null());
    let mut probe = Probe::spawn(command)?;
    collect_command_output(&probe.lines, cancel, TIMEOUT, || {
        probe
            .managed
            .child
            .try_wait()
            .map_err(|_| "อ่านสถานะ Antigravity ไม่ได้".to_owned())
    })
}

fn collect_command_output(
    lines: &Receiver<ProbeLine>,
    cancel: &AtomicBool,
    timeout: Duration,
    mut try_wait: impl FnMut() -> Result<Option<std::process::ExitStatus>, String>,
) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut output = String::new();
    let mut disconnected = false;
    while !disconnected {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED_MESSAGE.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PROBE_TIMEOUT_MESSAGE.into());
        }
        match lines.recv_timeout(remaining.min(POLL_INTERVAL)) {
            Ok(ProbeLine::Line(line)) => output.push_str(&line),
            Ok(ProbeLine::Overflow) => return Err(PROBE_OVERFLOW_MESSAGE.into()),
            Ok(ProbeLine::IoError) => return Err(PROBE_READ_ERROR_MESSAGE.into()),
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    return Err(PROBE_TIMEOUT_MESSAGE.into());
                }
            }
            Err(RecvTimeoutError::Disconnected) => disconnected = true,
        }
    }
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED_MESSAGE.into());
        }
        if Instant::now() >= deadline {
            return Err(PROBE_TIMEOUT_MESSAGE.into());
        }
        if let Some(status) = try_wait()? {
            return if status.success() {
                Ok(output)
            } else {
                Err("Antigravity ตรวจบัญชีหรือโควต้าไม่สำเร็จ".into())
            };
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PROBE_TIMEOUT_MESSAGE.into());
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

fn probe_command(executable: &Path, provider: Provider) -> Command {
    let mut command = Command::new(executable);
    command
        .current_dir(env::temp_dir())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_subscription_command(&mut command, provider);
    command
}

fn send(input: &mut impl Write, message: Value) -> Result<(), String> {
    serde_json::to_writer(&mut *input, &message).map_err(|_| "ส่งคำขอตรวจ Codex ไม่สำเร็จ")?;
    input
        .write_all(b"\n")
        .and_then(|()| input.flush())
        .map_err(|_| "ส่งคำขอตรวจ Codex ไม่สำเร็จ".into())
}

fn rpc_result(lines: &Receiver<ProbeLine>, id: u64, cancel: &AtomicBool) -> Result<Value, String> {
    rpc_result_with_timeout(lines, id, cancel, TIMEOUT)
}

fn rpc_result_with_timeout(
    lines: &Receiver<ProbeLine>,
    id: u64,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED_MESSAGE.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Codex ไม่ตอบกลับการตรวจบัญชีหรือโควต้า".into());
        }
        let line = match lines.recv_timeout(remaining.min(POLL_INTERVAL)) {
            Ok(ProbeLine::Line(line)) => line,
            Ok(ProbeLine::Overflow) => return Err(PROBE_OVERFLOW_MESSAGE.into()),
            Ok(ProbeLine::IoError) => return Err(PROBE_READ_ERROR_MESSAGE.into()),
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    return Err("Codex ไม่ตอบกลับการตรวจบัญชีหรือโควต้า".into());
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("Codex ไม่ตอบกลับการตรวจบัญชีหรือโควต้า".into());
            }
        };
        if let Ok(message) = serde_json::from_str::<Value>(&line)
            && message["id"].as_u64() == Some(id)
        {
            if message.get("error").is_some_and(|error| !error.is_null()) {
                return Err("Codex ปฏิเสธคำขอตรวจบัญชีหรือโควต้า".into());
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| "Codex ปฏิเสธคำขอตรวจบัญชีหรือโควต้า".into());
        }
    }
}

enum ProbeLine {
    Line(String),
    Overflow,
    IoError,
}

fn spawn_probe_stdout_reader(
    stdout: impl Read + Send + 'static,
    sender: mpsc::Sender<ProbeLine>,
    max_bytes: usize,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout.take(max_bytes as u64 + 1));
        let mut total = 0usize;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(read) => {
                    total = total.saturating_add(read);
                    if total > max_bytes {
                        let _ = sender.send(ProbeLine::Overflow);
                        break;
                    }
                    match String::from_utf8(std::mem::take(&mut buf)) {
                        Ok(line) => {
                            if sender.send(ProbeLine::Line(line)).is_err() {
                                break;
                            }
                        }
                        Err(_) => {
                            let _ = sender.send(ProbeLine::IoError);
                            break;
                        }
                    }
                }
                Err(_) => {
                    let _ = sender.send(ProbeLine::IoError);
                    break;
                }
            }
        }
    })
}

struct Probe {
    managed: ManagedChild,
    lines: Receiver<ProbeLine>,
}

impl Probe {
    fn spawn(command: Command) -> Result<Self, String> {
        let mut managed =
            ManagedChild::spawn(command, true).map_err(|_| "เริ่ม CLI เพื่อตรวจบัญชีไม่ได้")?;
        let stdout = managed
            .child
            .stdout
            .take()
            .ok_or("เปิด stdout ของ CLI ไม่ได้")?;
        let (sender, lines) = mpsc::channel();
        spawn_probe_stdout_reader(stdout, sender, MAX_PROBE_OUTPUT_BYTES);
        Ok(Self { managed, lines })
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.managed.stop();
        let _ = self.managed.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_accepts_only_personal_subscription_with_verified_zero_credits_and_quota() {
        let account = json!({"account":{"type":"chatgpt","planType":"plus"}});
        let mut limits = json!({"ordinaryUsageAllowed":true, "rateLimitsByLimitId":{"codex":{
            "primary":{"usedPercent":34,"windowDurationMins":300},
            "secondary":{"usedPercent":33,"windowDurationMins":10080},
            "credits":{"hasCredits":false,"unlimited":false,"balance":"0"}
        }}});
        assert!(codex_policy(&account, &limits).unwrap().contains("66%"));
        let api = json!({"account":{"type":"apiKey"}});
        assert!(codex_policy(&api, &limits).is_err());
        limits["rateLimitsByLimitId"]["codex"]["credits"]["balance"] = json!("5");
        assert!(codex_policy(&account, &limits).is_err());
        limits["rateLimitsByLimitId"]["codex"]["credits"]["balance"] = json!("0");
        limits["rateLimitsByLimitId"]["codex"]["secondary"]["usedPercent"] = json!(100);
        assert!(codex_policy(&account, &limits).is_err());
    }

    #[test]
    fn antigravity_requires_positive_and_known_subscription_windows() {
        let mut data = json!({"status":"SUCCESS","command":{"data":{"groups":[{"buckets":[
            {"id":"gemini-5h","window":"5h","remaining_fraction":1},
            {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.90}
        ]}]}}});
        assert!(antigravity_policy(&data).unwrap().contains("90%"));
        data["command"]["data"]["groups"][0]["buckets"][1]["remaining_fraction"] = json!(0);
        assert!(antigravity_policy(&data).is_err());
        assert!(antigravity_policy(&json!({"status":"SUCCESS","response":"100%"})).is_err());
    }

    #[test]
    fn codex_probe_shares_isolation_overrides_without_exec_flags() {
        use std::ffi::OsStr;

        let command = codex_probe_command(Path::new("codex.exe"));
        let args: Vec<_> = command.get_args().collect();
        for pair in [
            ["-c", r#"forced_login_method="chatgpt""#],
            ["-c", r#"model_provider="openai""#],
            ["-c", r#"web_search="disabled""#],
            ["-c", "mcp_servers={}"],
            ["-c", "features.fast_mode=false"],
            ["-c", "features.multi_agent=false"],
            ["-c", "features.goals=false"],
            ["-c", "features.hooks=false"],
        ] {
            assert!(
                args.windows(2).any(|window| window == pair),
                "missing Codex isolation pair: {pair:?}"
            );
        }
        assert_eq!(
            args.get(args.len() - 2..),
            Some([OsStr::new("app-server"), OsStr::new("--stdio")].as_slice())
        );
        for exec_only in [
            "exec",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "--json",
            "--color",
            "--sandbox",
            "--ask-for-approval",
            "-",
        ] {
            assert!(
                !args.contains(&OsStr::new(exec_only)),
                "unexpected exec-only flag in app-server probe: {exec_only}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn dropping_probe_terminates_child_and_grandchild() {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let system_root = env::var_os("SystemRoot")
            .or_else(|| env::var_os("WINDIR"))
            .expect("SystemRoot should be set on Windows");
        let ps = PathBuf::from(system_root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");

        let mut command = Command::new(&ps);
        command
            .env("LUXION_TEST_PS", &ps)
            .args([
                "-NoProfile",
                "-Command",
                "$g = Start-Process -FilePath $env:LUXION_TEST_PS -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 30' -PassThru -WindowStyle Hidden; [Console]::Out.WriteLine($g.Id); [Console]::Out.Flush(); Start-Sleep -Seconds 30",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let probe = Probe::spawn(command).unwrap();
        let child_pid = probe.managed.child.id();
        let grandchild_pid: u32 = match probe
            .lines
            .recv_timeout(Duration::from_secs(10))
            .expect("expected grandchild PID from probe")
        {
            ProbeLine::Line(line) => line
                .trim()
                .parse()
                .expect("grandchild PID should be numeric"),
            ProbeLine::Overflow | ProbeLine::IoError => {
                panic!("unexpected probe stdout failure while reading grandchild PID")
            }
        };

        let is_alive = |pid: u32| -> bool {
            let script = format!(
                "if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 0 }} else {{ exit 1 }}"
            );
            let mut check = Command::new(&ps);
            check
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-NoProfile", "-Command", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            check.status().is_ok_and(|status| status.success())
        };

        assert!(
            is_alive(child_pid),
            "probe child should be running before drop"
        );
        assert!(
            is_alive(grandchild_pid),
            "probe grandchild should be running before drop"
        );

        drop(probe);

        let deadline = Instant::now() + Duration::from_secs(5);
        while (is_alive(child_pid) || is_alive(grandchild_pid)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let child_alive = is_alive(child_pid);
        let grandchild_alive = is_alive(grandchild_pid);
        if child_alive || grandchild_alive {
            let script = format!(
                "Stop-Process -Id {child_pid},{grandchild_pid} -Force -ErrorAction SilentlyContinue"
            );
            let mut cleanup = Command::new(&ps);
            cleanup
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-NoProfile", "-Command", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = cleanup.status();
        }
        assert!(!child_alive, "probe child survived drop");
        assert!(!grandchild_alive, "probe grandchild survived drop");
    }

    #[test]
    fn rpc_result_rejects_error_envelopes_overflow_and_preserves_cancel() {
        let cancel = AtomicBool::new(false);

        let (sender, receiver) = mpsc::channel();
        sender
            .send(ProbeLine::Line(
                r#"{"id":0,"error":{"code":-32000,"message":"denied"},"result":null}"#.into(),
            ))
            .unwrap();
        assert!(rpc_result_with_timeout(&receiver, 0, &cancel, Duration::from_secs(1)).is_err());

        let (sender, receiver) = mpsc::channel();
        sender
            .send(ProbeLine::Line(
                r#"{"id":0,"error":{"code":-32000,"message":"denied"},"result":{"ok":true}}"#
                    .into(),
            ))
            .unwrap();
        assert!(rpc_result_with_timeout(&receiver, 0, &cancel, Duration::from_secs(1)).is_err());

        let (sender, receiver) = mpsc::channel();
        sender
            .send(ProbeLine::Line(
                r#"{"id":0,"error":null,"result":{"ok":true}}"#.into(),
            ))
            .unwrap();
        assert_eq!(
            rpc_result_with_timeout(&receiver, 0, &cancel, Duration::from_secs(1)).unwrap(),
            json!({"ok": true})
        );

        let (sender, receiver) = mpsc::channel();
        sender.send(ProbeLine::Overflow).unwrap();
        assert_eq!(
            rpc_result_with_timeout(&receiver, 0, &cancel, Duration::from_secs(1)).unwrap_err(),
            PROBE_OVERFLOW_MESSAGE
        );

        let (_sender, receiver) = mpsc::channel();
        cancel.store(true, Ordering::Release);
        assert_eq!(
            rpc_result_with_timeout(&receiver, 0, &cancel, Duration::from_secs(1)).unwrap_err(),
            CANCELLED_MESSAGE
        );
    }

    #[test]
    fn probe_stdout_enforces_512_kib_limit_without_silent_truncation() {
        use std::io::Cursor;

        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let cancel = AtomicBool::new(false);

        let (sender, receiver) = mpsc::channel();
        let exact = vec![b'a'; MAX_PROBE_OUTPUT_BYTES];
        spawn_probe_stdout_reader(Cursor::new(exact), sender, MAX_PROBE_OUTPUT_BYTES)
            .join()
            .unwrap();
        let ok = collect_command_output(&receiver, &cancel, Duration::from_secs(1), || {
            Ok(Some(std::process::ExitStatus::from_raw(0)))
        })
        .unwrap();
        assert_eq!(ok.len(), MAX_PROBE_OUTPUT_BYTES);

        let (sender, receiver) = mpsc::channel();
        let over = vec![b'a'; MAX_PROBE_OUTPUT_BYTES + 1];
        spawn_probe_stdout_reader(Cursor::new(over), sender, MAX_PROBE_OUTPUT_BYTES)
            .join()
            .unwrap();
        let err = collect_command_output(&receiver, &cancel, Duration::from_secs(1), || {
            Ok(Some(std::process::ExitStatus::from_raw(0)))
        })
        .unwrap_err();
        assert_eq!(err, PROBE_OVERFLOW_MESSAGE);
    }

    #[test]
    fn command_output_reports_timeout_even_when_child_just_exited_and_preserves_cancel() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let cancel = AtomicBool::new(false);

        // Timeout while stdout is still open.
        let (_sender, receiver) = mpsc::channel::<ProbeLine>();
        let err = collect_command_output(&receiver, &cancel, Duration::from_millis(25), || {
            Ok(Some(std::process::ExitStatus::from_raw(0)))
        })
        .unwrap_err();
        assert_eq!(err, PROBE_TIMEOUT_MESSAGE);

        // Timeout after EOF right as the child finishes exiting.
        let (sender, receiver) = mpsc::channel::<ProbeLine>();
        sender.send(ProbeLine::Line("partial\n".into())).unwrap();
        drop(sender);
        let mut calls = 0u8;
        let err = collect_command_output(&receiver, &cancel, Duration::from_millis(30), || {
            calls += 1;
            if calls == 1 {
                thread::sleep(Duration::from_millis(40));
                return Ok(None);
            }
            Ok(Some(std::process::ExitStatus::from_raw(0)))
        })
        .unwrap_err();
        assert_eq!(err, PROBE_TIMEOUT_MESSAGE);

        // Cancellation takes precedence before waiting.
        let (_sender, receiver) = mpsc::channel::<ProbeLine>();
        cancel.store(true, Ordering::Release);
        let err = collect_command_output(&receiver, &cancel, Duration::from_secs(1), || {
            Ok(Some(std::process::ExitStatus::from_raw(0)))
        })
        .unwrap_err();
        assert_eq!(err, CANCELLED_MESSAGE);
    }
}
