use crate::domain::{AccessMode, Provider, RunKind, RunRequest};
use serde_json::json;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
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
    "required":["id","title","provider","access","scope","depends_on","done_when"],
    "properties":{
      "id":{"type":"string"},
      "title":{"type":"string"},
      "provider":{"type":"string","enum":["gpt","antigravity"]},
      "access":{"type":"string","enum":["read_only","workspace_write"]},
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

pub(crate) const CODEX_ISOLATION_ARGS: &[&str] = &[
    "-c",
    r#"forced_login_method="chatgpt""#,
    "-c",
    r#"model_provider="openai""#,
    "-c",
    r#"web_search="disabled""#,
    "-c",
    "mcp_servers={}",
    "-c",
    "features.fast_mode=false",
    "-c",
    "features.multi_agent=false",
    "-c",
    "features.goals=false",
    "-c",
    "features.hooks=false",
];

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
    let homes = antigravity_homes(
        env::var_os("USERPROFILE"),
        env::var_os("HOME"),
        env::var_os("HOMEDRIVE"),
        env::var_os("HOMEPATH"),
    )?;
    check_antigravity_workspace_in(workspace, &homes)
}

fn antigravity_homes(
    user_profile: Option<OsString>,
    home: Option<OsString>,
    home_drive: Option<OsString>,
    home_path: Option<OsString>,
) -> io::Result<Vec<PathBuf>> {
    let mut candidates = Vec::new();
    if let Some(profile) = user_profile.filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(profile));
    } else {
        return Err(permission_error(
            "ไม่พบโฟลเดอร์ผู้ใช้สำหรับตรวจการตั้งค่า Antigravity",
        ));
    }
    if let Some(home) = home.filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(home));
    }
    if let (Some(drive), Some(path)) = (
        home_drive.filter(|value| !value.is_empty()),
        home_path.filter(|value| !value.is_empty()),
    ) {
        let mut combined = drive;
        combined.push(path);
        candidates.push(PathBuf::from(combined));
    }
    let mut seen = HashSet::new();
    let mut resolved = Vec::new();
    for candidate in candidates {
        let canonical = candidate
            .canonicalize()
            .map_err(|_| permission_error("เปิดโฟลเดอร์ผู้ใช้สำหรับตรวจการตั้งค่า Antigravity ไม่ได้"))?;
        if seen.insert(canonical.clone()) {
            resolved.push(canonical);
        }
    }
    Ok(resolved)
}

fn check_antigravity_workspace_in(workspace: &Path, homes: &[PathBuf]) -> io::Result<()> {
    for home in homes {
        check_antigravity_home(home)?;
    }

    let workspace = workspace.canonicalize()?;
    let repo = find_repo_root(&workspace);
    check_antigravity_workspace_scopes(&workspace, repo)
}

fn find_repo_root(workspace: &Path) -> Option<&Path> {
    // The CLI searches parent folders only when the selected folder belongs to Git or Jujutsu.
    workspace
        .ancestors()
        .find(|directory| directory.join(".git").exists() || directory.join(".jj").exists())
}

fn check_antigravity_workspace_scopes(workspace: &Path, repo: Option<&Path>) -> io::Result<()> {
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

fn check_antigravity_home(home: &Path) -> io::Result<()> {
    empty_cli_config(
        &home.join(".gemini").join("config.json"),
        ".gemini/config.json",
    )?;
    let global = home.join(".gemini").join("config");
    check_extension_scope(&global)?;
    for file in ["environment.json", "permissions.json"] {
        empty_cli_config(&global.join(file), file)?;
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
            command
                .args(["--ask-for-approval", "never"])
                .args(CODEX_ISOLATION_ARGS)
                .args([
                    "-c",
                    r#"windows.sandbox="unelevated""#,
                    "-c",
                    "sandbox_workspace_write.writable_roots=[]",
                    "-c",
                    "sandbox_workspace_write.network_access=false",
                    "-c",
                    "sandbox_workspace_write.exclude_slash_tmp=true",
                    "-c",
                    "sandbox_workspace_write.exclude_tmpdir_env_var=true",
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
        prompt.push_str("Propose a Luxion task plan without editing any files. Set access to read_only for reading, reviewing, or planning. Use workspace_write only for tasks that must edit files, and assign those tasks to gpt. Assign read_only tasks to either gpt or antigravity. Give each task a unique ID, relative paths under this project, dependencies as task IDs, and a verifiable completion criterion. Respond in the language of the request. Return a single plain JSON object matching this schema, without Markdown fences or surrounding text.\n");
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

    #[test]
    fn antigravity_checks_distinct_inherited_homes_and_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let alt_home = root.path().join("alt_home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(alt_home.join(".gemini").join("config")).unwrap();
        fs::create_dir_all(&workspace).unwrap();

        let deduped = antigravity_homes(
            Some(profile.clone().into_os_string()),
            Some(profile.clone().into_os_string()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(deduped.len(), 1);

        let distinct = antigravity_homes(
            Some(profile.clone().into_os_string()),
            Some(alt_home.clone().into_os_string()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(distinct.len(), 2);

        let missing_profile =
            antigravity_homes(None, Some(alt_home.clone().into_os_string()), None, None);
        assert_eq!(
            missing_profile.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        let missing_home = antigravity_homes(
            Some(profile.into_os_string()),
            Some(root.path().join("missing-home").into_os_string()),
            None,
            None,
        );
        assert_eq!(
            missing_home.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        fs::write(
            alt_home
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
            r#"{"mcpServers":{"fixture":{"command":"demo"}}}"#,
        )
        .unwrap();
        let error = check_antigravity_workspace_in(&workspace, &distinct).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("mcp_config.json"));
    }

    #[test]
    fn antigravity_blocks_global_config_environment_and_permissions_files() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let global = home.join(".gemini").join("config");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&global).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        let homes = vec![home.canonicalize().unwrap()];

        // User settings.json remains allowed when explicitly overridden by --settings.
        fs::write(global.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
        check_antigravity_workspace_in(&workspace, &homes).unwrap();

        for (path, category) in [
            (
                home.join(".gemini").join("config.json"),
                ".gemini/config.json",
            ),
            (global.join("environment.json"), "environment.json"),
            (global.join("permissions.json"), "permissions.json"),
        ] {
            fs::write(&path, r#"{"custom":true}"#).unwrap();
            let error = check_antigravity_workspace_in(&workspace, &homes).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains(category));
            fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn antigravity_checks_git_and_jj_parent_workspaces_only() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let homes = vec![home.canonicalize().unwrap()];

        let plain_parent = root.path().join("plain");
        let plain_child = plain_parent.join("child");
        fs::create_dir_all(plain_parent.join(".agents")).unwrap();
        fs::create_dir_all(&plain_child).unwrap();
        fs::write(
            plain_parent.join(".agents").join("permissions.json"),
            r#"{"allow":["command(*)"]}"#,
        )
        .unwrap();
        // Pass an explicit no-repo boundary so %TEMP% living under a real .git ancestor
        // on the host cannot make this unit test depend on ambient filesystem layout.
        let plain_child_canonical = plain_child.canonicalize().unwrap();
        check_antigravity_workspace_scopes(&plain_child_canonical, None).unwrap();

        let git_parent = root.path().join("git_repo");
        let git_child = git_parent.join("child");
        fs::create_dir_all(git_parent.join(".git")).unwrap();
        fs::create_dir_all(git_parent.join(".agents")).unwrap();
        fs::create_dir_all(&git_child).unwrap();
        fs::write(
            git_parent.join(".agents").join("environment.json"),
            r#"{"EXTRA":"1"}"#,
        )
        .unwrap();
        let git_parent_canonical = git_parent.canonicalize().unwrap();
        let git_child_canonical = git_child.canonicalize().unwrap();
        assert_eq!(
            find_repo_root(&git_child_canonical),
            Some(git_parent_canonical.as_path())
        );
        let error = check_antigravity_workspace_in(&git_child, &homes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("environment.json"));

        let jj_parent = root.path().join("jj_repo");
        let jj_child = jj_parent.join("child");
        fs::create_dir_all(jj_parent.join(".jj")).unwrap();
        fs::create_dir_all(jj_parent.join(".gemini")).unwrap();
        fs::create_dir_all(&jj_child).unwrap();
        fs::write(
            jj_parent.join(".gemini").join("config.json"),
            r#"{"override":true}"#,
        )
        .unwrap();
        let jj_parent_canonical = jj_parent.canonicalize().unwrap();
        let jj_child_canonical = jj_child.canonicalize().unwrap();
        assert_eq!(
            find_repo_root(&jj_child_canonical),
            Some(jj_parent_canonical.as_path())
        );
        let error = check_antigravity_workspace_in(&jj_child, &homes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains(".gemini/config.json"));
    }
}
