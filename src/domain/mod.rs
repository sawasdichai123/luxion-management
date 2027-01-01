use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Gpt,
    Antigravity,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    #[default]
    ReadOnly,
    WorkspaceWrite,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    Chat,
    Plan,
    Task,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Succeeded,
    Partial,
    Failed,
    Cancelled,
    QuotaExceeded,
    AuthRequired,
    NetworkError,
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunRequest {
    pub id: u64,
    pub provider: Provider,
    pub kind: RunKind,
    pub workspace: PathBuf,
    pub access: AccessMode,
    pub prompt: String,
    pub handoff: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RunEvent {
    Started { id: u64 },
    Output { id: u64, text: String },
    Finished(RunResult),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunResult {
    pub id: u64,
    pub status: RunStatus,
    #[serde(default)]
    pub output: String,
    pub message: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunRecord {
    pub request: RunRequest,
    pub output: String,
    pub result: Option<RunResult>,
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_run_id: Option<u64>,
    #[serde(default)]
    pub live: bool,
}

pub struct Handoff {
    pub run_id: u64,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub tasks: Vec<PlanTask>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanTask {
    pub id: String,
    pub title: String,
    pub provider: Provider,
    #[serde(default)]
    pub access: AccessMode,
    pub scope: Vec<String>,
    pub depends_on: Vec<String>,
    pub done_when: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectState {
    pub workspace: Option<PathBuf>,
    pub runs: Vec<RunRecord>,
    pub plan: Option<Plan>,
    #[serde(default)]
    pub plan_revision_run_id: u64,
    #[serde(default)]
    pub plan_live: bool,
    #[serde(default)]
    pub inactive_plan: Option<Plan>,
    #[serde(default)]
    pub inactive_plan_revision_run_id: u64,
    #[serde(default)]
    pub prompt_drafts: [String; 2],
    #[serde(default)]
    pub parked_workspaces: Vec<SavedWorkspace>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SavedWorkspace {
    pub path: PathBuf,
    pub mock: WorkspaceMode,
    pub live: WorkspaceMode,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceMode {
    pub plan: Option<Plan>,
    pub revision: u64,
    pub prompt: String,
}
