use crate::domain::Provider;
use crate::providers::configure_subscription_command;
use serde_json::{Value, json};
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(12);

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

pub(crate) fn begin(
    provider: Provider,
    codex_billing_confirmed: bool,
) -> Receiver<Result<Verified, String>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(verify(provider, codex_billing_confirmed));
    });
    receiver
}

fn verify(provider: Provider, codex_billing_confirmed: bool) -> Result<Verified, String> {
    if provider == Provider::Gpt && !codex_billing_confirmed {
        return Err("ตรวจและยืนยันการปิดเติมเครดิตอัตโนมัติของ Codex ก่อน".into());
    }
    let executable = executable(provider)?;
    let summary = match provider {
        Provider::Gpt => verify_codex(&executable)?,
        Provider::Antigravity => verify_antigravity(&executable)?,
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

fn verify_codex(executable: &Path) -> Result<String, String> {
    let mut command = probe_command(executable, Provider::Gpt);
    command
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped());
    let mut probe = Probe::spawn(command)?;
    let mut input = probe.child.stdin.take().ok_or("เปิด stdin ของ Codex ไม่ได้")?;
    let handshake = json!({"id": 0, "method":"initialize", "params":{
        "clientInfo":{"name":"luxion", "version":env!("CARGO_PKG_VERSION")}
    }});
    send(&mut input, handshake)?;
    rpc_result(&probe.lines, 0)?;
    send(&mut input, json!({"method":"initialized"}))?;
    send(
        &mut input,
        json!({"id":1,"method":"account/read","params":{"refreshToken":false}}),
    )?;
    let account = rpc_result(&probe.lines, 1)?;
    send(
        &mut input,
        json!({"id":2,"method":"account/rateLimits/read"}),
    )?;
    let limits = rpc_result(&probe.lines, 2)?;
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

fn verify_antigravity(executable: &Path) -> Result<String, String> {
    let auth = command_output(executable, &["login", "--status"])?;
    if !auth.trim().ends_with("(Google OAuth).") {
        return Err("Antigravity ต้องลงชื่อเข้าใช้ด้วยบัญชี Google OAuth".into());
    }
    let raw = command_output(executable, &["usage", "--json"])?;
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

fn command_output(executable: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = probe_command(executable, Provider::Antigravity);
    command.args(args).stdin(Stdio::null());
    let mut probe = Probe::spawn(command)?;
    let deadline = Instant::now() + TIMEOUT;
    let mut output = String::new();
    while let Ok(line) = probe
        .lines
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        output.push_str(&line);
    }
    loop {
        let status = probe
            .child
            .try_wait()
            .map_err(|_| "อ่านสถานะ Antigravity ไม่ได้")?;
        if let Some(status) = status {
            return if status.success() {
                Ok(output)
            } else {
                Err("Antigravity ตรวจบัญชีหรือโควต้าไม่สำเร็จ".into())
            };
        }
        if Instant::now() >= deadline {
            return Err("Antigravity ตรวจบัญชีหรือโควต้าเกินเวลา".into());
        }
        thread::sleep(Duration::from_millis(10));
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

fn rpc_result(lines: &Receiver<String>, id: u64) -> Result<Value, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let line = lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "Codex ไม่ตอบกลับการตรวจบัญชีหรือโควต้า")?;
        if let Ok(message) = serde_json::from_str::<Value>(&line)
            && message["id"].as_u64() == Some(id)
        {
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| "Codex ปฏิเสธคำขอตรวจบัญชีหรือโควต้า".into());
        }
    }
}

struct Probe {
    child: Child,
    lines: Receiver<String>,
}

impl Probe {
    fn spawn(mut command: Command) -> Result<Self, String> {
        let mut child = command.spawn().map_err(|_| "เริ่ม CLI เพื่อตรวจบัญชีไม่ได้")?;
        let stdout = child.stdout.take().ok_or("เปิด stdout ของ CLI ไม่ได้")?;
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout.take(512 * 1024)).lines() {
                let Ok(line) = line else { break };
                if sender.send(line + "\n").is_err() {
                    break;
                }
            }
        });
        Ok(Self { child, lines })
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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
}
