use std::env;
use std::ffi::OsStr;
use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use luxion_management::app::Coordinator;
use luxion_management::domain::{AccessMode, Handoff, Provider, RunKind, RunRecord, RunStatus};
use luxion_management::readiness::Readiness;

use super::TestProject;

const PROMPT: &str = "Reply with LUXION_UAT_OK only. Do not use tools or read/write files.";
const MARKER: &str = "LUXION_UAT_OK";
const FIXTURE_PATH: &str = "src/luxion-uat.txt";
const BEFORE: &str = "LUXION_UAT_BEFORE";
const AFTER: &str = "LUXION_UAT_AFTER";
const REVIEW_OK: &str = "LUXION_UAT_REVIEW_OK";

#[test]
#[ignore = "requires separately authorized usage and verified Codex billing settings"]
fn gpt_read_only() {
    run(Provider::Gpt);
}

#[test]
#[ignore = "requires separately authorized usage of Antigravity subscription quota"]
fn antigravity_read_only() {
    run(Provider::Antigravity);
}

#[test]
#[ignore = "requires verified subscriptions and three explicitly authorized live UAT requests"]
fn cross_provider_plan_workspace_edit_and_review() {
    let (_project, mut app) = open_live(true);
    let workspace = app.state.workspace.as_ref().unwrap().clone();
    let fixture = workspace.join(FIXTURE_PATH);
    let proof_source = tempfile::Builder::new()
        .prefix("LUXION_UAT_PROOF_")
        .tempfile()
        .unwrap();
    let proof = proof_source.path().file_name().unwrap().to_str().unwrap();
    let initial_content = format!("{BEFORE}\n{proof}\n");
    fs::write(&fixture, &initial_content).unwrap();

    let antigravity = Provider::Antigravity;
    let gpt = Provider::Gpt;
    check(&mut app, antigravity, AccessMode::ReadOnly);
    let planning_prompt = format!(
        "Return exactly two tasks for this disposable UAT workspace.
         The first task has id edit, provider gpt and no dependencies. Its only scope is
         {FIXTURE_PATH}. Replace its first line {BEFORE} with {AFTER}, preserving the second line.
         The second task has id review, provider antigravity, depends_on [edit], and the same
         single-file scope. It must read that file and verify the changed content against the
         selected handoff without editing. Do not execute either task. Use the specified schema."
    );
    app.propose_plan(antigravity, planning_prompt)
        .expect("start one Antigravity planning turn");
    let planning_run = finish(&mut app, antigravity, AccessMode::ReadOnly, RunKind::Plan);
    assert!(planning_run.request.handoff.is_none());
    assert_eq!(
        app.state.runs.len(),
        1,
        "planning must leave both workers idle"
    );
    assert_eq!(fs::read_to_string(&fixture).unwrap(), initial_content);

    let mut plan = app.state.plan.clone().expect("valid live plan");
    assert_eq!(plan.tasks.len(), 2);
    assert_eq!(plan.tasks[0].id, "edit");
    assert_eq!(plan.tasks[1].id, "review");
    assert_eq!(plan.tasks[0].provider, gpt);
    assert_eq!(plan.tasks[1].provider, antigravity);
    assert!(plan.tasks[0].depends_on.is_empty());
    assert_eq!(plan.tasks[1].depends_on, ["edit"]);
    assert!(plan.tasks.iter().all(|task| task.scope == [FIXTURE_PATH]));
    // Review and confirm fixed instructions rather than executing free-form planner text.
    plan.tasks[0].access = AccessMode::WorkspaceWrite;
    plan.tasks[1].access = AccessMode::ReadOnly;
    plan.tasks[0].title = format!(
        "In this workspace change the first line of {FIXTURE_PATH} from {BEFORE} to {AFTER}.
         Preserve the existing second line verbatim. Use apply_patch or an available workspace
         edit tool. Do not edit any other file."
    );
    plan.tasks[0].done_when = format!(
        "The first line is {AFTER}, the second line is unchanged, and you reply with {AFTER}."
    );
    plan.tasks[1].title = format!(
        "Read the actual file {FIXTURE_PATH} and compare its first line with the selected handoff.
         Do not edit any file."
    );
    plan.tasks[1].done_when = format!(
        "Verify the file's first line and the handoff both contain {AFTER}, then reply with
         {REVIEW_OK} followed by the entire second line of the file verbatim."
    );
    app.update_plan(plan).unwrap();
    assert!(
        app.start_task("review", AccessMode::ReadOnly, None)
            .is_err()
    );
    assert_eq!(
        app.state.runs.len(),
        1,
        "blocked dependency must not start another run"
    );
    eprintln!(
        "UAT planner: two validated tasks, explicit confirmation, and dependency gate passed."
    );

    check(&mut app, gpt, AccessMode::WorkspaceWrite);
    app.start_task("edit", AccessMode::WorkspaceWrite, None)
        .expect("start confirmed Codex edit");
    let edit = finish(&mut app, gpt, AccessMode::WorkspaceWrite, RunKind::Task);
    assert_eq!(edit.task_id.as_deref(), Some("edit"));
    let edit_id = edit.request.id;
    assert!(
        edit.output.contains(AFTER),
        "Codex returned no handoff marker"
    );
    let edited_content = fs::read_to_string(&fixture).unwrap();
    assert!(
        edited_content.lines().eq([AFTER, proof]),
        "unexpected workspace file contents"
    );
    eprintln!("UAT Codex: verified actual bytes changed in the disposable workspace.");

    check(&mut app, antigravity, AccessMode::ReadOnly);
    app.start_task(
        "review",
        AccessMode::ReadOnly,
        Some(Handoff {
            run_id: edit_id,
            text: AFTER.to_owned(),
        }),
    )
    .expect("start confirmed read-only review");
    let review = finish(&mut app, antigravity, AccessMode::ReadOnly, RunKind::Task);
    assert_eq!(review.task_id.as_deref(), Some("review"));
    assert_eq!(review.request.handoff.as_deref(), Some(AFTER));
    assert!(!review.request.prompt.contains(proof));
    assert!(
        review.output.contains(REVIEW_OK),
        "review did not confirm the actual file and handoff"
    );
    assert!(
        review.output.contains(proof),
        "Antigravity did not return the proof held only in the workspace file"
    );
    assert_eq!(fs::read_to_string(&fixture).unwrap(), edited_content);
    assert_eq!(
        app.state.runs.len(),
        3,
        "expected one planner and two confirmed tasks"
    );
    eprintln!("UAT Antigravity: read-only review matched the handoff and the file-only proof.");
}

fn open_live(codex: bool) -> (TestProject, Coordinator) {
    assert!(
        flag_enabled("LUXION_LIVE_SMOKE"),
        "live smoke requires LUXION_LIVE_SMOKE=1"
    );
    if codex {
        assert!(
            flag_enabled("LUXION_CODEX_BILLING_CHECKED"),
            "Codex live smoke requires LUXION_CODEX_BILLING_CHECKED=1 after checking billing"
        );
    }

    let project = TestProject::new();
    let mut app = project.open();
    assert!(
        app.set_live_enabled(true).is_ok(),
        "could not enter live mode"
    );
    if codex {
        assert!(
            app.confirm_codex_billing(true).is_ok(),
            "could not record the billing check"
        );
    }
    (project, app)
}

fn check(app: &mut Coordinator, provider: Provider, access: AccessMode) {
    let previous_runs = app.state.runs.len();
    assert!(
        app.refresh_live_readiness(provider).is_ok(),
        "could not start the readiness check"
    );

    let readiness_deadline = Instant::now() + Duration::from_secs(45);
    let summary = loop {
        app.poll();
        match app.live_status(provider) {
            Readiness::Ready(summary) => break summary,
            Readiness::Blocked(summary) => panic!("{provider:?} readiness blocked: {summary}"),
            Readiness::Checking if Instant::now() < readiness_deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            _ => panic!("{provider:?} readiness did not complete"),
        }
    };
    assert_eq!(
        app.state.runs.len(),
        previous_runs,
        "readiness check created a run"
    );
    assert!(
        app.live_allows(provider, access),
        "{provider:?} readiness did not grant {access:?}: {summary}"
    );
    eprintln!("{provider:?} before live {access:?}: {summary}");
}

fn finish(
    app: &mut Coordinator,
    provider: Provider,
    access: AccessMode,
    kind: RunKind,
) -> &RunRecord {
    assert!(matches!(app.live_status(provider), Readiness::Unchecked));
    assert!(!app.live_allows(provider, access));

    let run_deadline = Instant::now() + Duration::from_secs(90);
    while app.is_running() && Instant::now() < run_deadline {
        app.poll();
        thread::sleep(Duration::from_millis(25));
    }
    if app.is_running() {
        app.cancel();
        let cancel_deadline = Instant::now() + Duration::from_secs(5);
        while app.is_running() && Instant::now() < cancel_deadline {
            app.poll();
            thread::sleep(Duration::from_millis(25));
        }
        panic!("{provider:?} live run timed out");
    }
    app.poll();

    let run = app.state.runs.last().expect("expected confirmed live run");
    assert!(run.live);
    assert_eq!(run.request.provider, provider);
    assert_eq!(run.request.access, access);
    assert_eq!(run.request.kind, kind);
    let status = run.result.as_ref().map(|result| result.status);
    assert_eq!(
        status,
        Some(RunStatus::Succeeded),
        "{provider:?} live smoke returned an unsuccessful status: {:?}",
        run.result
            .as_ref()
            .and_then(|result| result.message.as_deref())
    );
    assert!(matches!(app.live_status(provider), Readiness::Unchecked));
    run
}

fn run(provider: Provider) {
    let (_project, mut app) = open_live(provider == Provider::Gpt);
    check(&mut app, provider, AccessMode::ReadOnly);
    app.submit(provider, AccessMode::ReadOnly, PROMPT.to_owned())
        .unwrap_or_else(|error| panic!("{provider:?} live run could not start: {error}"));
    let run = finish(&mut app, provider, AccessMode::ReadOnly, RunKind::Chat);
    assert!(
        run.output.trim() == MARKER,
        "{provider:?} live smoke did not return the exact expected marker"
    );
    assert_eq!(app.state.runs.len(), 1, "expected exactly one live run");
    eprintln!("{provider:?} live smoke passed.");
}

fn flag_enabled(name: &str) -> bool {
    env::var_os(name).as_deref() == Some(OsStr::new("1"))
}
