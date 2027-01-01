use crate::domain::{Provider, RunResult, RunStatus};
use crate::process::{ProcessExit, ProcessLine};
use serde_json::Value;
use std::io;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Diagnostic {
    Quota,
    Auth,
    Network,
    Denied,
    Partial,
    Unknown,
}

pub(super) struct Stream {
    provider: Provider,
    collect_plan: bool,
    output: String,
    final_response: Option<String>,
    session_id: Option<String>,
    terminal: Option<RunStatus>,
    diagnostic: Option<Diagnostic>,
    denied: bool,
    invalid_line: bool,
}

impl Stream {
    pub(super) fn new(provider: Provider, collect_plan: bool) -> Self {
        Self {
            provider,
            collect_plan,
            output: String::new(),
            final_response: None,
            session_id: None,
            terminal: None,
            diagnostic: None,
            denied: false,
            invalid_line: false,
        }
    }

    pub(super) fn read(&mut self, line: ProcessLine) -> Option<String> {
        let line = match line {
            ProcessLine::Stdout(line) => line,
            ProcessLine::Diagnostic(message) => {
                self.record_diagnostic(None, Some(&message));
                return None;
            }
        };
        if line.as_ref().is_ok_and(|line| line.trim().is_empty()) {
            return None;
        }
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
        if self.collect_plan {
            return None;
        }
        Some(text.to_owned())
    }

    pub(super) fn finish(self, id: u64, exit: ProcessExit) -> RunResult {
        let (status, message) = self.outcome(exit);
        RunResult {
            id,
            status,
            output: self.final_response.unwrap_or(self.output),
            message: message.map(str::to_owned),
            session_id: self.session_id,
        }
    }

    fn has_output(&self) -> bool {
        self.final_response
            .as_deref()
            .is_some_and(|text| !text.is_empty())
            || !self.output.is_empty()
    }

    fn outcome(&self, exit: ProcessExit) -> (RunStatus, Option<&'static str>) {
        use RunStatus::{Cancelled, Failed, Interrupted, Partial, Succeeded};

        if exit.cancelled || self.terminal == Some(Cancelled) {
            return (Cancelled, Some("ยกเลิกงานแล้ว"));
        }
        let Ok(exit) = exit.status else {
            return (Failed, Some("ตรวจสถานะโปรเซส CLI ไม่ได้"));
        };
        match self.terminal {
            Some(Succeeded)
                if exit.success()
                    && !self.invalid_line
                    && self.diagnostic.is_none()
                    && !self.denied =>
            {
                (Succeeded, None)
            }
            Some(Succeeded)
                if exit.success()
                    && !self.invalid_line
                    && self.diagnostic.is_none()
                    && self.denied
                    && self.has_output() =>
            {
                (Partial, Some(permission_message()))
            }
            Some(Interrupted) => (Interrupted, Some("CLI หยุดก่อนงานเสร็จ")),
            _ => {
                if let Some(problem) = self.diagnostic {
                    return problem.outcome();
                }
                if self.invalid_line {
                    return (Failed, Some("ข้อมูลสตรีมจาก CLI ไม่ถูกต้อง"));
                }
                if self.denied {
                    return (
                        if exit.success() && self.has_output() {
                            Partial
                        } else {
                            Failed
                        },
                        Some(permission_message()),
                    );
                }
                if self.has_output() {
                    return (Partial, Some("CLI หยุดหลังส่งผลมาเพียงบางส่วน"));
                }
                (Failed, Some("CLI จบโดยไม่ได้ยืนยันผลสำเร็จ"))
            }
        }
    }

    fn read_codex<'event>(&mut self, event: &'event Value) -> Option<&'event str> {
        match event["type"].as_str()? {
            "thread.started" => self.session_id = event["thread_id"].as_str().map(str::to_owned),
            "item.completed" if event["item"]["type"] == "agent_message" => {
                let text = event["item"]["text"].as_str()?;
                if self.collect_plan && !text.is_empty() {
                    self.final_response = Some(text.to_owned());
                }
                return Some(text);
            }
            "turn.completed" => self.terminal = Some(RunStatus::Succeeded),
            "turn.failed" => {
                let error = &event["error"];
                self.terminal = Some(RunStatus::Failed);
                self.record_diagnostic(error["code"].as_str(), error["message"].as_str());
            }
            "error" => self.record_diagnostic(event["code"].as_str(), event["message"].as_str()),
            _ => {}
        }
        None
    }

    fn read_antigravity<'event>(&mut self, event: &'event Value) -> Option<&'event str> {
        match event["event"].as_str()? {
            "init" => self.session_id = event["conversation_id"].as_str().map(str::to_owned),
            "step_update" => {
                let step = &event["step_update"];
                if step["step_type"] == "agent_response" {
                    return step["text_delta"].as_str();
                }
                if let Some(message) = step["tool_info"]["error"]["message"].as_str() {
                    self.record_diagnostic(None, Some(message));
                }
            }
            "result" => {
                let result = &event["result"];
                if let Some(id) = result["conversation_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                {
                    self.session_id = Some(id.to_owned());
                }
                match result["status"].as_str() {
                    Some("SUCCESS") => {
                        self.terminal = Some(RunStatus::Succeeded);
                        let response = result["response"].as_str().filter(|text| !text.is_empty());
                        if self.collect_plan && result["structured_output"].is_object() {
                            self.final_response = Some(result["structured_output"].to_string());
                        } else if let Some(text) = response {
                            self.final_response = Some(text.to_owned());
                        }
                        if self.output.is_empty() {
                            return response;
                        }
                    }
                    Some("ERROR" | "INVALID") => {
                        self.terminal = Some(RunStatus::Failed);
                        self.record_diagnostic(
                            result["error_code"].as_str(),
                            result["error"].as_str(),
                        );
                    }
                    Some("CANCELED") => self.terminal = Some(RunStatus::Cancelled),
                    Some("INTERRUPTED" | "WAITING" | "RUNNING") => {
                        self.terminal = Some(RunStatus::Interrupted)
                    }
                    _ => self.invalid_line = true,
                }
            }
            _ => {}
        }
        None
    }

    fn record_diagnostic(&mut self, code: Option<&str>, message: Option<&str>) {
        match Diagnostic::classify(code, message) {
            Diagnostic::Unknown => {}
            Diagnostic::Denied => self.denied = true,
            recognized => self.diagnostic = Some(recognized),
        }
    }
}

impl Diagnostic {
    fn classify(code: Option<&str>, message: Option<&str>) -> Self {
        match code {
            Some(
                "quota_exceeded"
                | "rate_limit_exceeded"
                | "insufficient_quota"
                | "usage_limit_reached"
                | "RESOURCE_EXHAUSTED"
                | "429",
            ) => return Self::Quota,
            Some(
                "auth_required" | "invalid_grant" | "unauthorized" | "UNAUTHENTICATED" | "401",
            ) => return Self::Auth,
            Some("network_error" | "UNAVAILABLE") => return Self::Network,
            Some("permission_denied" | "PERMISSION_DENIED") => return Self::Denied,
            Some("partial") => return Self::Partial,
            _ => {}
        }
        let text = message.unwrap_or_default().to_ascii_lowercase();
        let groups: &[(Self, &[&str])] = &[
            (
                Self::Quota,
                &[
                    "quota exceeded",
                    "quota has been exhausted",
                    "resource_exhausted",
                    "usage limit",
                    "rate limit",
                    "too many requests",
                    "429 too many",
                ],
            ),
            (
                Self::Auth,
                &[
                    "authentication required",
                    "unauthenticated",
                    "sign in to",
                    "sign in again",
                    "not logged in",
                    "invalid_grant",
                    "401 unauthorized",
                    "refresh your token",
                    "could not be refreshed",
                    "login required",
                ],
            ),
            (
                Self::Denied,
                &[
                    "permission denied",
                    "permission was denied",
                    "approval required",
                    "requires approval",
                    "requires user approval",
                    "requires permission",
                    "soft-denied",
                    "denied by policy",
                    "sandbox denied",
                    "not allowed in headless",
                    "denied in headless",
                    "blocked by the sandbox",
                ],
            ),
            (
                Self::Network,
                &[
                    "network error",
                    "connection refused",
                    "connection reset",
                    "failed to connect",
                    "could not resolve",
                    "dns error",
                    "transport error",
                    "stream disconnected",
                    "request timeout",
                    "timed out",
                    "service unavailable",
                ],
            ),
        ];
        groups
            .iter()
            .find_map(|(class, terms)| {
                terms
                    .iter()
                    .any(|term| text.contains(term))
                    .then_some(*class)
            })
            .unwrap_or(Self::Unknown)
    }

    fn outcome(self) -> (RunStatus, Option<&'static str>) {
        use RunStatus::{AuthRequired, Failed, NetworkError, Partial, QuotaExceeded};

        let (status, message) = match self {
            Self::Quota => (QuotaExceeded, "โควต้าของผู้ให้บริการหมดหรือถึงขีดจำกัด"),
            Self::Auth => (AuthRequired, "ต้องตรวจบัญชีหรือลงชื่อเข้าใช้อีกครั้ง"),
            Self::Denied => (Failed, permission_message()),
            Self::Network => (NetworkError, "เชื่อมต่อผู้ให้บริการไม่ได้"),
            Self::Partial => (Partial, "งานเสร็จเพียงบางส่วน"),
            Self::Unknown => (Failed, "CLI รายงานข้อผิดพลาด"),
        };
        (status, Some(message))
    }
}

fn permission_message() -> &'static str {
    "CLI ปฏิเสธการทำงานที่ต้องใช้สิทธิ์เพิ่มเติม"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitStatus;

    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;

    fn line(value: &str) -> ProcessLine {
        ProcessLine::Stdout(Ok(value.to_owned()))
    }

    #[test]
    fn codex_plan_uses_final_message_and_ignores_reasoning_items() {
        let mut stream = Stream::new(Provider::Gpt, true);
        assert_eq!(
            stream.read(line(r#"{"type":"thread.started","thread_id":"fixture"}"#)),
            None
        );
        assert_eq!(
            stream.read(line(
                r#"{"type":"item.completed","item":{"type":"reasoning","text":"ignored fixture"}}"#
            )),
            None
        );
        assert_eq!(stream.read(line(r#"{"type":"item.completed","item":{"type":"agent_message","text":"initial update"}}"#)), None);
        assert_eq!(stream.read(line(r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"tasks\":[]}"}}"#)), None);
        stream.read(line(r#"{"type":"turn.completed"}"#));
        let result = stream.finish(
            1,
            ProcessExit {
                status: Ok(ExitStatus::from_raw(0)),
                cancelled: false,
            },
        );
        assert_eq!(result.output, r#"{"tasks":[]}"#);
        assert_eq!(result.session_id.as_deref(), Some("fixture"));
        assert_eq!(result.status, RunStatus::Succeeded);
    }

    #[test]
    fn antigravity_success_after_a_soft_denial_is_partial() {
        let mut stream = Stream::new(Provider::Antigravity, false);
        assert_eq!(stream.read(line(r#"{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"ผลบางส่วน"}}"#)).as_deref(), Some("ผลบางส่วน"));
        stream.read(line(
            r#"{"event":"result","result":{"status":"SUCCESS","response":"ผลบางส่วน"}}"#,
        ));
        stream.read(ProcessLine::Diagnostic(
            "Tool requires approval in headless mode; sensitive fixture".into(),
        ));
        let result = stream.finish(
            2,
            ProcessExit {
                status: Ok(ExitStatus::from_raw(0)),
                cancelled: false,
            },
        );
        assert_eq!(result.output, "ผลบางส่วน");
        assert_eq!(result.status, RunStatus::Partial);
        assert_eq!(result.message.as_deref(), Some(permission_message()));
    }

    #[test]
    fn real_style_errors_are_classified_without_retaining_raw_diagnostics() {
        let mut stream = Stream::new(Provider::Gpt, false);
        stream.read(line(r#"{"type":"turn.failed","error":{"message":"You've hit your usage limit; internal fixture"}}"#));
        let result = stream.finish(
            3,
            ProcessExit {
                status: Ok(ExitStatus::from_raw(1)),
                cancelled: false,
            },
        );
        assert_eq!(result.status, RunStatus::QuotaExceeded);
        assert!(!result.message.unwrap().contains("internal fixture"));

        let mut stream = Stream::new(Provider::Antigravity, false);
        stream.read(ProcessLine::Diagnostic(
            "failed to connect to sample endpoint".into(),
        ));
        let result = stream.finish(
            4,
            ProcessExit {
                status: Ok(ExitStatus::from_raw(1)),
                cancelled: false,
            },
        );
        assert_eq!(result.status, RunStatus::NetworkError);
        assert!(!result.message.unwrap().contains("sample endpoint"));
    }

    #[test]
    fn success_with_denial_requires_valid_transport_nonempty_output_and_no_hard_diagnostic() {
        let exit_ok = || ProcessExit {
            status: Ok(ExitStatus::from_raw(0)),
            cancelled: false,
        };
        let exit_fail = || ProcessExit {
            status: Ok(ExitStatus::from_raw(1)),
            cancelled: false,
        };

        // Non-zero exit with success + denial + output must fail, not become Partial.
        let mut stream = Stream::new(Provider::Antigravity, false);
        stream.read(line(
            r#"{"event":"result","result":{"status":"SUCCESS","response":"ผลบางส่วน"}}"#,
        ));
        stream.read(ProcessLine::Diagnostic("permission denied".into()));
        assert_eq!(stream.finish(10, exit_fail()).status, RunStatus::Failed);

        // Corrupt stdout line with success + denial + output must fail, not become Partial.
        let mut stream = Stream::new(Provider::Antigravity, false);
        stream.read(line(
            r#"{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"ผลบางส่วน"}}"#,
        ));
        stream.read(line("not-json"));
        stream.read(line(
            r#"{"event":"result","result":{"status":"SUCCESS","response":"ผลบางส่วน"}}"#,
        ));
        stream.read(ProcessLine::Diagnostic("permission denied".into()));
        assert_eq!(stream.finish(11, exit_ok()).status, RunStatus::Failed);

        // Hard diagnostic overrides success + denial.
        let mut stream = Stream::new(Provider::Gpt, false);
        stream.read(line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ผลบางส่วน"}}"#,
        ));
        stream.read(line(r#"{"type":"turn.completed"}"#));
        stream.read(line(
            r#"{"type":"error","code":"permission_denied","message":"permission denied"}"#,
        ));
        stream.read(line(
            r#"{"type":"error","code":"quota_exceeded","message":"quota exceeded"}"#,
        ));
        assert_eq!(
            stream.finish(12, exit_ok()).status,
            RunStatus::QuotaExceeded
        );

        // Clean exit with success + denial but empty output must fail, not become Partial.
        let mut stream = Stream::new(Provider::Antigravity, false);
        stream.read(line(
            r#"{"event":"result","result":{"status":"SUCCESS","response":""}}"#,
        ));
        stream.read(ProcessLine::Diagnostic("permission denied".into()));
        assert_eq!(stream.finish(13, exit_ok()).status, RunStatus::Failed);

        // Hard diagnostic without denial still overrides success event.
        let mut stream = Stream::new(Provider::Gpt, false);
        stream.read(line(r#"{"type":"turn.completed"}"#));
        stream.read(line(
            r#"{"type":"error","code":"auth_required","message":"auth required"}"#,
        ));
        assert_eq!(stream.finish(14, exit_ok()).status, RunStatus::AuthRequired);

        // Invalid line without success event still fails even with denial and output.
        let mut stream = Stream::new(Provider::Gpt, false);
        stream.read(line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ผลบางส่วน"}}"#,
        ));
        stream.read(ProcessLine::Stdout(Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized",
        ))));
        stream.read(ProcessLine::Diagnostic("permission denied".into()));
        assert_eq!(stream.finish(15, exit_ok()).status, RunStatus::Failed);
    }

    #[test]
    fn empty_result_response_preserves_buffered_plan_json() {
        let mut agy = Stream::new(Provider::Antigravity, true);
        assert_eq!(
            agy.read(line(
                r#"{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"{\"tasks\":[]}"}}"#
            )),
            None
        );
        assert_eq!(
            agy.read(line(
                r#"{"event":"result","result":{"status":"SUCCESS","response":""}}"#
            )),
            None
        );
        let result = agy.finish(
            20,
            ProcessExit {
                status: Ok(ExitStatus::from_raw(0)),
                cancelled: false,
            },
        );
        assert_eq!(result.status, RunStatus::Succeeded);
        assert_eq!(result.output, r#"{"tasks":[]}"#);

        let mut codex = Stream::new(Provider::Gpt, true);
        codex.read(line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"tasks\":[]}"}}"#,
        ));
        codex.read(line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":""}}"#,
        ));
        codex.read(line(r#"{"type":"turn.completed"}"#));
        let result = codex.finish(
            21,
            ProcessExit {
                status: Ok(ExitStatus::from_raw(0)),
                cancelled: false,
            },
        );
        assert_eq!(result.status, RunStatus::Succeeded);
        assert_eq!(result.output, r#"{"tasks":[]}"#);
    }
}
