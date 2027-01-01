use super::provider_argument;
use crate::domain::{Provider, RunKind, RunRequest};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::thread;
use std::time::Duration;

pub(super) fn run(request: &RunRequest, output: &mut impl Write) -> io::Result<bool> {
    let provider = &request.provider;
    let label = provider_argument(provider);
    let session_id = format!("mock-{label}-{}", request.id);
    write_event(
        output,
        match provider {
            Provider::Gpt => json!({ "type": "thread.started", "thread_id": session_id }),
            Provider::Antigravity => json!({
                "event": "init",
                "conversation_id": session_id,
                "init": { "cwd": request.workspace, "tools": [], "permission_mode": "request-review" }
            }),
        },
    )?;

    let failure = match request.prompt.as_str() {
        "[mock:quota]" => Some(("quota_exceeded", "โควต้าของผู้ให้บริการหมด")),
        "[mock:auth]" => Some(("auth_required", "ต้องลงชื่อเข้าใช้อีกครั้ง")),
        "[mock:network]" => Some(("network_error", "เชื่อมต่อผู้ให้บริการไม่ได้")),
        "[mock:partial]" => Some(("partial", "งานจำลองเสร็จเพียงบางส่วน")),
        "[mock:failed]" => Some(("failed", "งานจำลองล้มเหลว")),
        _ => None,
    };
    if let Some((code, message)) = failure {
        if code == "partial" {
            write_output(
                output,
                provider,
                1,
                &format!("[mock:{label}] งานเสร็จบางส่วน"),
            )?;
        }
        let event = match provider {
            Provider::Gpt => {
                json!({ "type": "turn.failed", "error": { "code": code, "message": message } })
            }
            Provider::Antigravity => json!({ "event": "result", "result": {
                "conversation_id": session_id, "status": "ERROR", "error": message, "error_code": code
            } }),
        };
        write_event(output, event)?;
        return Ok(false);
    }

    if matches!(request.kind, RunKind::Plan) {
        if request.prompt == "[mock:slow]" {
            thread::sleep(Duration::from_secs(5));
        }
        write_output(output, provider, 1, &plan(request))?;
    } else {
        write_output(output, provider, 1, &format!("[mock:{label}] รับงานแล้ว\n"))?;
        if request.prompt == "[mock:slow]" {
            thread::sleep(Duration::from_secs(5));
        }
        let mut response = format!("โจทย์: {}", request.prompt);
        if let Some(handoff) = request.handoff.as_deref() {
            response.push_str("\nข้อมูลส่งต่อ: ");
            response.push_str(handoff);
        }
        write_output(output, provider, 2, &response)?;
    }

    write_event(
        output,
        match provider {
            Provider::Gpt => json!({ "type": "turn.completed" }),
            Provider::Antigravity => json!({ "event": "result", "result": {
                "conversation_id": session_id, "status": "SUCCESS"
            } }),
        },
    )?;
    Ok(true)
}

fn plan(request: &RunRequest) -> String {
    json!({ "tasks": [
        {
            "id": "backend",
            "title": "วางโครงส่วนประมวลผล",
            "provider": "gpt",
            "access": "read_only",
            "scope": ["src/"],
            "depends_on": [],
            "done_when": format!("กำหนดข้อมูลและขั้นตอนให้รองรับโจทย์: {}", request.prompt)
        },
        {
            "id": "desktop",
            "title": "สร้างส่วนติดต่อผู้ใช้",
            "provider": "antigravity",
            "access": "read_only",
            "scope": ["src/ui/"],
            "depends_on": ["backend"],
            "done_when": "หน้าจอรับข้อมูลและแสดงผลจากส่วนประมวลผลได้"
        }
    ] })
    .to_string()
}

fn write_output(
    output: &mut impl Write,
    provider: &Provider,
    item: u8,
    text: &str,
) -> io::Result<()> {
    write_event(
        output,
        match provider {
            Provider::Gpt => json!({ "type": "item.completed", "item": {
                "id": format!("item_{item}"), "type": "agent_message", "text": text
            } }),
            Provider::Antigravity => json!({ "event": "step_update", "step_update": {
                "step_index": item, "state": "DONE", "step_type": "agent_response", "text_delta": text
            } }),
        },
    )
}

fn write_event(output: &mut impl Write, value: Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, &value).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}
