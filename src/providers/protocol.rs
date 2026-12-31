use crate::domain::{Provider, RunResult, RunStatus};
use crate::process::ProcessExit;
use serde_json::Value;
use std::io;

pub(super) struct Stream {
    provider: Provider,
    output: String,
    session_id: Option<String>,
    terminal: Option<(RunStatus, Option<String>)>,
    invalid_line: bool,
}

impl Stream {
    pub(super) fn new(provider: Provider) -> Self {
        Self {
            provider,
            output: String::new(),
            session_id: None,
            terminal: None,
            invalid_line: false,
        }
    }

    pub(super) fn read(&mut self, line: io::Result<String>) -> Option<String> {
        let event =
            line.and_then(|line| serde_json::from_str::<Value>(&line).map_err(io::Error::other));
        let Ok(event) = event else {
            self.invalid_line = true;
            return None;
        };
        let text = match self.provider {
            Provider::Gpt => self.read_codex(&event),
            Provider::Antigravity => self.read_antigravity(&event),
        }?;
        self.output.push_str(text);
        Some(text.to_owned())
    }

    pub(super) fn finish(self, id: u64, exit: ProcessExit) -> RunResult {
        let (status, message) = if exit.cancelled {
            (RunStatus::Cancelled, Some("ยกเลิกงานแล้ว".to_owned()))
        } else {
            match (exit.status, self.terminal) {
                (Ok(_), _) if self.invalid_line => failure("ข้อมูลสตรีมจากตัวจำลองไม่ถูกต้อง"),
                (Ok(exit), Some((RunStatus::Succeeded, message))) if exit.success() => {
                    (RunStatus::Succeeded, message)
                }
                (Ok(_), Some((RunStatus::Succeeded, _))) => failure("ตัวจำลองจบด้วยรหัสผิดพลาด"),
                (Ok(_), Some(outcome)) => outcome,
                (Ok(_), None) => failure("ตัวจำลองจบโดยไม่ส่งสถานะสุดท้าย"),
                (Err(_), _) => failure("ตรวจสถานะของโปรเซสจำลองไม่ได้"),
            }
        };
        RunResult {
            id,
            status,
            output: self.output,
            message,
            session_id: self.session_id,
        }
    }

    fn read_codex<'event>(&mut self, event: &'event Value) -> Option<&'event str> {
        match event["type"].as_str()? {
            "thread.started" => self.session_id = event["thread_id"].as_str().map(str::to_owned),
            "item.completed" if event["item"]["type"] == "agent_message" => {
                return event["item"]["text"].as_str();
            }
            "turn.completed" => self.terminal = Some((RunStatus::Succeeded, None)),
            "turn.failed" => {
                self.terminal = Some(error_outcome(
                    event["error"]["code"].as_str(),
                    event["error"]["message"].as_str(),
                ));
            }
            _ => {}
        }
        None
    }

    fn read_antigravity<'event>(&mut self, event: &'event Value) -> Option<&'event str> {
        match event["event"].as_str()? {
            "init" => self.session_id = event["conversation_id"].as_str().map(str::to_owned),
            "step_update" => return event["step_update"]["text_delta"].as_str(),
            "result" => {
                let result = &event["result"];
                if let Some(id) = result["conversation_id"].as_str() {
                    self.session_id = Some(id.to_owned());
                }
                match result["status"].as_str() {
                    Some("SUCCESS") => {
                        self.terminal = Some((RunStatus::Succeeded, None));
                        if self.output.is_empty() {
                            return result["response"].as_str();
                        }
                    }
                    Some("ERROR") => {
                        self.terminal = Some(error_outcome(
                            result["error_code"].as_str(),
                            result["error"].as_str(),
                        ));
                    }
                    _ => self.invalid_line = true,
                }
            }
            _ => {}
        }
        None
    }
}

fn error_outcome(code: Option<&str>, message: Option<&str>) -> (RunStatus, Option<String>) {
    let status = match code {
        Some("quota_exceeded") => RunStatus::QuotaExceeded,
        Some("auth_required") => RunStatus::AuthRequired,
        Some("network_error") => RunStatus::NetworkError,
        Some("partial") => RunStatus::Partial,
        _ => RunStatus::Failed,
    };
    (
        status,
        Some(message.unwrap_or("ตัวจำลองรายงานข้อผิดพลาด").to_owned()),
    )
}

fn failure(message: &str) -> (RunStatus, Option<String>) {
    (RunStatus::Failed, Some(message.to_owned()))
}
