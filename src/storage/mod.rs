use crate::domain::{Plan, ProjectState, RunRequest, RunStatus, SavedWorkspace};
use rusqlite::{Connection, OptionalExtension, params, types::Type};
use serde::Serialize;
#[cfg(test)]
use std::cell::Cell;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Store {
    connection: Connection,
    #[cfg(test)]
    saves: Cell<usize>,
}

#[derive(Serialize)]
struct PersistedState<'a> {
    workspace: &'a Option<PathBuf>,
    runs: Vec<PersistedRun<'a>>,
    plan: &'a Option<Plan>,
    plan_revision_run_id: u64,
    plan_live: bool,
    inactive_plan: &'a Option<Plan>,
    inactive_plan_revision_run_id: u64,
    prompt_drafts: &'a [String; 2],
    parked_workspaces: &'a [SavedWorkspace],
}

#[derive(Serialize)]
struct PersistedRun<'a> {
    request: &'a RunRequest,
    output: &'a str,
    result: Option<PersistedResult<'a>>,
    task_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff_run_id: Option<u64>,
    live: bool,
}

#[derive(Serialize)]
struct PersistedResult<'a> {
    id: u64,
    status: RunStatus,
    output: &'a str,
    message: &'a Option<String>,
    session_id: &'a Option<String>,
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS project_state (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 snapshot TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            connection,
            #[cfg(test)]
            saves: Cell::new(0),
        })
    }

    pub fn load(&self) -> rusqlite::Result<ProjectState> {
        let snapshot: Option<String> = self
            .connection
            .query_row(
                "SELECT snapshot FROM project_state WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;

        let mut state: ProjectState = match snapshot {
            Some(json) => serde_json::from_str(&json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
            })?,
            None => ProjectState::default(),
        };
        for run in &mut state.runs {
            if let Some(result) = run.result.as_mut() {
                if result.output.is_empty() && !run.output.is_empty() {
                    result.output.clone_from(&run.output);
                } else if run.output.is_empty() && !result.output.is_empty() {
                    run.output.clone_from(&result.output);
                }
            }
        }
        Ok(state)
    }

    pub fn save(&self, state: &ProjectState) -> rusqlite::Result<()> {
        let persisted = PersistedState {
            workspace: &state.workspace,
            runs: state
                .runs
                .iter()
                .map(|run| PersistedRun {
                    request: &run.request,
                    output: &run.output,
                    result: run.result.as_ref().map(|result| PersistedResult {
                        id: result.id,
                        status: result.status,
                        output: if result.output == run.output {
                            ""
                        } else {
                            &result.output
                        },
                        message: &result.message,
                        session_id: &result.session_id,
                    }),
                    task_id: &run.task_id,
                    handoff_run_id: run.handoff_run_id,
                    live: run.live,
                })
                .collect(),
            plan: &state.plan,
            plan_revision_run_id: state.plan_revision_run_id,
            plan_live: state.plan_live,
            inactive_plan: &state.inactive_plan,
            inactive_plan_revision_run_id: state.inactive_plan_revision_run_id,
            prompt_drafts: &state.prompt_drafts,
            parked_workspaces: &state.parked_workspaces,
        };
        let snapshot = serde_json::to_string(&persisted)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        self.connection.execute(
            "INSERT INTO project_state (id, snapshot) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET snapshot = excluded.snapshot",
            params![snapshot],
        )?;
        #[cfg(test)]
        self.saves.set(self.saves.get() + 1);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn save_count(&self) -> usize {
        self.saves.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{AccessMode, Provider, RunKind, RunRecord, RunResult};

    #[test]
    fn new_store_returns_the_default_state_and_round_trips_a_unicode_path() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("project.sqlite");
        let store = Store::open(&database).unwrap();
        assert!(store.load().unwrap().workspace.is_none());
        let mut state = ProjectState {
            workspace: Some(PathBuf::from("โครงการ Luxion")),
            ..Default::default()
        };
        store.save(&state).unwrap();
        drop(store);

        let store = Store::open(&database).unwrap();
        assert_eq!(store.load().unwrap().workspace, state.workspace);

        state.workspace = None;
        store.save(&state).unwrap();
        assert!(store.load().unwrap().workspace.is_none());
    }

    #[test]
    fn file_store_uses_wal_and_deduplicates_persisted_run_output() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("project.sqlite");
        let store = Store::open(&database).unwrap();
        let journal_mode: String = store
            .connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        let synchronous: i64 = store
            .connection
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert!(journal_mode.eq_ignore_ascii_case("wal"));
        assert_eq!(synchronous, 1);

        let state = ProjectState {
            runs: vec![RunRecord {
                request: RunRequest {
                    id: 1,
                    provider: Provider::Gpt,
                    kind: RunKind::Chat,
                    workspace: PathBuf::from("project"),
                    access: AccessMode::ReadOnly,
                    prompt: "คำถาม".into(),
                    handoff: None,
                },
                output: "ผลลัพธ์ยาวสำหรับทดสอบ".into(),
                result: Some(RunResult {
                    id: 1,
                    status: RunStatus::Succeeded,
                    output: "ผลลัพธ์ยาวสำหรับทดสอบ".into(),
                    message: None,
                    session_id: Some("session-1".into()),
                }),
                task_id: None,
                handoff_run_id: None,
                live: false,
            }],
            ..Default::default()
        };
        store.save(&state).unwrap();

        let raw: String = store
            .connection
            .query_row(
                "SELECT snapshot FROM project_state WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["runs"][0]["output"], "ผลลัพธ์ยาวสำหรับทดสอบ");
        assert_eq!(json["runs"][0]["result"]["output"], "");

        let loaded = store.load().unwrap();
        assert_eq!(loaded, state);

        // Legacy snapshots storing output only inside result remain readable.
        let mut legacy = json;
        legacy["runs"][0]["output"] = serde_json::json!("");
        legacy["runs"][0]["result"]["output"] = serde_json::json!("ผลลัพธ์แบบเดิม");
        store
            .connection
            .execute(
                "UPDATE project_state SET snapshot = ?1 WHERE id = 1",
                params![legacy.to_string()],
            )
            .unwrap();
        let loaded_legacy = store.load().unwrap();
        assert_eq!(loaded_legacy.runs[0].output, "ผลลัพธ์แบบเดิม");
        assert_eq!(
            loaded_legacy.runs[0].result.as_ref().unwrap().output,
            "ผลลัพธ์แบบเดิม"
        );
    }

    #[test]
    fn invalid_snapshot_is_reported_instead_of_returning_empty_history() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store
            .connection
            .execute("INSERT INTO project_state VALUES (1, 'invalid')", [])
            .unwrap();
        assert!(matches!(
            store.load(),
            Err(rusqlite::Error::FromSqlConversionFailure(..))
        ));
    }
}
