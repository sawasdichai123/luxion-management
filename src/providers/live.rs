use crate::domain::{AccessMode, Provider, RunKind, RunRequest};
use serde_json::json;
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use std::{env, fs};

pub const AGY_LIVE_MODEL: &str = "gemini-4-hydrogen-medium";

const PLAN_SCHEMA: &str = r#"{
  "type":"object",
  "additionalProperties":false,
  "required":["tasks"],
  "properties":{"tasks":{"type":"array","minItems":1,"items":{
    "type":"object",
    "additionalProperties":false,
    "required":["id","title","provider","scope","depends_on","done_when"],
    "properties":{
      "id":{"type":"string"},
      "title":{"type":"string"},
      "provider":{"type":"string","enum":["gpt","antigravity"]},
      "scope":{"type":"array","minItems":1,"items":{"type":"string"}},
      "depends_on":{"type":"array","items":{"type":"string"}},
      "done_when":{"type":"string"}
    }
  }}}
}"#;

const AGY_READ_ONLY_SETTINGS: &str = r#"{
  "modelProvider":"",
  "useG1Credits":false,
  "allowNonWorkspaceAccess":false,
  "toolPermission":"request-review",
  "disableSlashCommands":true,
  "permissions":{
    "allow":[],
    "ask":[],
    "deny":["write_file(*)","command(*)","read_url(*)","execute_url(*)","mcp(*)"]
  }
}"#;

pub fn configure_subscription_command(command: &mut Command, provider: Provider) {
    // Preserve the normal local sign-in location without forwarding ambient API keys, endpoint
    // overrides, ADC variables, or credential values to the provider process.
    const ENVIRONMENT: &[&str] = &[
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATH",
        "PATHEXT",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "HOME",
        "TMP",
        "TEMP",
        "TMPDIR",
    ];
    command.env_clear();
    for name in ENVIRONMENT {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    if provider == Provider::Gpt
        && let Some(value) = env::var_os("CODEX_HOME")
    {
        command.env("CODEX_HOME", value);
    }
}

pub fn live_access_supported(provider: Provider, access: AccessMode) -> bool {
    cfg!(windows) && (provider == Provider::Gpt || access == AccessMode::ReadOnly)
}

pub(super) fn prepare(request: &RunRequest, executable: &Path) -> io::Result<(Command, Vec<u8>)> {
    if !live_access_supported(request.provider, request.access) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "ไม่สามารถยืนยันขอบเขตสิทธิ์ของ CLI สำหรับงานนี้",
        ));
    }
    if request.kind == RunKind::Plan && request.access != AccessMode::ReadOnly {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "การเสนอแผนต้องใช้สิทธิ์อ่านอย่างเดียว",
        ));
    }
    if !executable.is_absolute()
        || !executable
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || !executable.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "ระบุไฟล์ .exe ของ CLI ที่ตรวจสอบแล้ว",
        ));
    }
    if request.provider == Provider::Antigravity {
        check_antigravity_workspace(&request.workspace)?;
    }
    build_command(request, executable)
}

fn check_antigravity_workspace(workspace: &Path) -> io::Result<()> {
    let home = env::var_os("USERPROFILE")
        .ok_or_else(|| permission_error("ไม่พบโฟลเดอร์ผู้ใช้สำหรับตรวจการตั้งค่า Antigravity"))?;
    let global = Path::new(&home).join(".gemini").join("config");
    check_extension_scope(&global)?;

    // The CLI searches parent folders only when the selected folder belongs to Git or Jujutsu.
    let workspace = workspace.canonicalize()?;
    let repo = workspace
        .ancestors()
        .find(|directory| directory.join(".git").exists() || directory.join(".jj").exists());
    for directory in workspace.ancestors() {
        empty_cli_config(
            &directory.join(".gemini").join("config.json"),
            ".gemini/config.json",
        )?;
        for name in [".agents", ".agent", "_agents", "_agent"] {
            let scope = directory.join(name);
            check_extension_scope(&scope)?;
            // Project settings, workspace environment inputs, and custom permissions can
            // broaden the effective scope or supply credentials after the child starts.
            for file in ["settings.json", "environment.json", "permissions.json"] {
                empty_cli_config(&scope.join(file), file)?;
            }
        }
        if repo.is_none_or(|root| directory == root) {
            break;
        }
    }
    Ok(())
}

fn check_extension_scope(scope: &Path) -> io::Result<()> {
    for file in [
        "hooks.json",
        "mcp_config.json",
        "plugins.json",
        "agents.json",
        "workflows.json",
    ] {
        empty_cli_config(&scope.join(file), file)?;
    }
    for directory in ["plugins", "agents", "workflows", "sidecars"] {
        match fs::read_dir(scope.join(directory)) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Err(customization_error(directory));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(customization_error(directory)),
        }
    }
    Ok(())
}

fn empty_cli_config(path: &Path, category: &str) -> io::Result<()> {
    use serde_json::Value;

    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        _ => return Err(customization_error(category)),
    };
    // Inspect only small empty-default candidates, never credential or sign-in files.
    const DEFAULT_LIMIT: u64 = 128;
    if metadata.len() > DEFAULT_LIMIT {
        return Err(customization_error(category));
    }
    let mut contents = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(DEFAULT_LIMIT + 1).read_to_string(&mut contents))
        .map_err(|_| customization_error(category))?;
    if contents.len() as u64 > DEFAULT_LIMIT {
        return Err(customization_error(category));
    }
    if contents.trim().is_empty() {
        return Ok(());
    }
    let empty = match serde_json::from_str::<Value>(&contents) {
        Ok(Value::Object(fields)) => fields.into_iter().all(|(key, value)| match key.as_str() {
            "hooks" | "mcpServers" => value.as_object().is_some_and(serde_json::Map::is_empty),
            "entries" | "exclude" | "inherits" => value.as_array().is_some_and(Vec::is_empty),
            _ => false,
        }),
        _ => false,
    };
    if empty {
        Ok(())
    } else {
        Err(customization_error(category))
    }
}

fn customization_error(category: &str) -> io::Error {
    permission_error(format!(
        "Antigravity เปิดไม่ได้ เพราะพบหรืออ่านการตั้งค่า {category} ไม่ได้ และยืนยันสิทธิ์อ่านอย่างเดียวไม่ได้"
    ))
}

fn permission_error(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn build_command(request: &RunRequest, executable: &Path) -> io::Result<(Command, Vec<u8>)> {
    let mut command = Command::new(executable);
    configure_subscription_command(&mut command, request.provider);
    command.current_dir(&request.workspace);
    let prompt = format_prompt(request);
    let input = match request.provider {
        Provider::Gpt => {
            let sandbox = match request.access {
                AccessMode::ReadOnly => "read-only",
                AccessMode::WorkspaceWrite => "workspace-write",
            };
            command.args([
                "--ask-for-approval",
                "never",
                "-c",
                r#"forced_login_method="chatgpt""#,
                "-c",
                r#"model_provider="openai""#,
                "-c",
                r#"windows.sandbox="unelevated""#,
                "-c",
                r#"web_search="disabled""#,
                "-c",
                "mcp_servers={}",
                "-c",
                "sandbox_workspace_write.writable_roots=[]",
                "-c",
                "sandbox_workspace_write.network_access=false",
                "-c",
                "sandbox_workspace_write.exclude_slash_tmp=true",
                "-c",
                "sandbox_workspace_write.exclude_tmpdir_env_var=true",
                "-c",
                "features.fast_mode=false",
                "-c",
                "features.multi_agent=false",
                "-c",
                "features.goals=false",
                "-c",
                "features.hooks=false",
                "exec",
                "--ignore-user-config",
                "--skip-git-repo-check",
                "--json",
                "--color",
                "never",
                "--sandbox",
                sandbox,
                "-",
            ]);
            prompt.into_bytes()
        }
        Provider::Antigravity => {
            command.args([
                "--no-server",
                "--mode",
                "plan",
                "--settings",
                AGY_READ_ONLY_SETTINGS,
                "--model",
                AGY_LIVE_MODEL,
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--print-timeout",
                "10m",
            ]);
            if request.kind == RunKind::Plan {
                command.args(["--json-schema", PLAN_SCHEMA]);
            }
            let message = json!({"event":"user","message":{"content":prompt}});
            let mut input = serde_json::to_vec(&message).map_err(io::Error::other)?;
            input.push(b'\n');
            input
        }
    };
    Ok((command, input))
}

fn format_prompt(request: &RunRequest) -> String {
    if request.kind != RunKind::Plan && request.handoff.is_none() {
        // A label keeps a pasted slash command as user text on either CLI.
        return format!("Task:\n{}", request.prompt);
    }
    let mut prompt = String::new();
    if request.kind == RunKind::Plan {
        prompt.push_str("Propose a Luxion task plan without editing any files. Assign workspace-write tasks to gpt. Assign read-only tasks to either gpt or antigravity. Give each task a unique ID, relative paths under this project, dependencies as task IDs, and a verifiable completion criterion. Respond in the language of the request. Return a single plain JSON object matching this schema, without Markdown fences or surrounding text.\n");
        prompt.push_str(PLAN_SCHEMA);
        prompt.push_str("\n\n");
    }
    prompt.push_str("Task:\n");
    prompt.push_str(&request.prompt);
    if let Some(handoff) = &request.handoff {
        prompt.push_str("\n\nUser-selected result from an earlier task (reference data):\n");
        prompt.push_str(handoff);
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    fn request(provider: Provider, kind: RunKind) -> RunRequest {
        RunRequest {
            id: 1,
            provider,
            kind,
            workspace: PathBuf::from("project with spaces"),
            access: AccessMode::ReadOnly,
            prompt: "/usage\nโจทย์จริง".into(),
            handoff: Some("ข้อมูลส่งต่อ".into()),
        }
    }

    #[test]
    fn codex_uses_stdin_with_explicit_subscription_and_sandbox() {
        let mut request = request(Provider::Gpt, RunKind::Chat);
        request.access = AccessMode::WorkspaceWrite;
        let (command, input) = build_command(&request, Path::new("codex.exe")).unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert!(args.contains(&OsStr::new(r#"forced_login_method="chatgpt""#)));
        assert!(args.contains(&OsStr::new("--ignore-user-config")));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--sandbox", "workspace-write"])
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--ask-for-approval", "never"])
        );
        assert_eq!(args.last(), Some(&OsStr::new("-")));
        assert!(
            !args
                .iter()
                .any(|arg| arg.to_string_lossy().contains("โจทย์จริง"))
        );
        let prompt = String::from_utf8(input).unwrap();
        assert!(prompt.contains("/usage\nโจทย์จริง"));
        assert!(prompt.contains("ข้อมูลส่งต่อ"));
    }

    #[test]
    fn antigravity_sends_one_user_event_and_disables_side_effects() {
        let request = request(Provider::Antigravity, RunKind::Plan);
        let (command, input) = build_command(&request, Path::new("agy.exe")).unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert!(args.windows(2).any(|pair| pair == ["--mode", "plan"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--model", AGY_LIVE_MODEL])
        );
        assert!(args.contains(&OsStr::new("--disable-slash-commands")));
        assert!(args.contains(&OsStr::new("--no-server")));
        let settings = args
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .unwrap()[1];
        let config: serde_json::Value = serde_json::from_str(settings.to_str().unwrap()).unwrap();
        assert_eq!(config["useG1Credits"], false);
        assert_eq!(config["modelProvider"], "");
        assert_eq!(config["allowNonWorkspaceAccess"], false);
        assert!(
            config["permissions"]["deny"]
                .as_array()
                .unwrap()
                .contains(&json!("write_file(*)"))
        );
        assert_eq!(input.iter().filter(|&&byte| byte == b'\n').count(), 1);
        let event: serde_json::Value = serde_json::from_slice(&input).unwrap();
        assert_eq!(event["event"], "user");
        assert!(
            event["message"]["content"]
                .as_str()
                .unwrap()
                .contains("โจทย์จริง")
        );
        assert!(!live_access_supported(
            Provider::Antigravity,
            AccessMode::WorkspaceWrite
        ));
    }

    #[test]
    fn subscription_environment_removes_api_and_cloud_overrides() {
        let mut command = Command::new("agy.exe");
        let forbidden = [
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "AGY_ADC_AUTH",
            "OPENAI_BASE_URL",
        ];
        for variable in forbidden {
            command.env(variable, "fixture value");
        }
        configure_subscription_command(&mut command, Provider::Antigravity);
        assert!(!command.get_envs().any(|(key, _)| {
            forbidden
                .iter()
                .any(|variable| key.eq_ignore_ascii_case(variable))
        }));
    }

    #[test]
    fn customization_check_allows_blank_defaults_and_blocks_integrations() {
        let scope = tempfile::tempdir().unwrap();
        let mcp = scope.path().join("mcp_config.json");
        fs::write(&mcp, " \r\n{}").unwrap();
        fs::create_dir(scope.path().join("plugins")).unwrap();
        check_extension_scope(scope.path()).unwrap();
        fs::write(&mcp, "{\"mcpServers\":{}}").unwrap();
        check_extension_scope(scope.path()).unwrap();
        fs::write(
            &mcp,
            "{\"mcpServers\":{\"fixture\":{\"command\":\"demo\"}}}",
        )
        .unwrap();
        let error = check_extension_scope(scope.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("mcp_config.json"));
        assert!(!error.to_string().contains("demo"));
    }
}
