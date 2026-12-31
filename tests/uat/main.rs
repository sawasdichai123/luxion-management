use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use luxion_management::app::Coordinator;
use luxion_management::domain::{AccessMode, Provider, RunKind, RunStatus};
use luxion_management::readiness::Readiness;
use tempfile::TempDir;

#[cfg(windows)]
mod live_smoke;

struct TestProject {
    _root: TempDir,
    database: PathBuf,
}

impl TestProject {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("luxion.sqlite3");
        let workspace = root.path().join("Luxion UAT project");
        fs::create_dir_all(workspace.join("src").join("ui")).unwrap();
        let mut app = open(&database);
        app.set_workspace(workspace).unwrap();
        Self {
            _root: root,
            database,
        }
    }

    fn open(&self) -> Coordinator {
        let app = open(&self.database);
        assert_eq!(
            app.state
                .workspace
                .as_ref()
                .and_then(|path| path.file_name()),
            Some(std::ffi::OsStr::new("Luxion UAT project"))
        );
        app
    }
}

fn open(database: &Path) -> Coordinator {
    Coordinator::open(
        database,
        PathBuf::from(env!("CARGO_BIN_EXE_luxion-management")),
    )
    .unwrap()
}

fn wait_for_run(app: &mut Coordinator) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.is_running() && Instant::now() < deadline {
        app.poll();
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !app.is_running(),
        "mock CLI did not finish before the deadline"
    );
}

#[test]
fn selected_provider_and_thai_chat_are_persisted() {
    let project = TestProject::new();
    let mut app = project.open();
    assert!(!app.live_enabled());

    let cases = [
        (Provider::Antigravity, "[mock:antigravity]"),
        (Provider::Gpt, "[mock:gpt]"),
    ];
    for (index, (provider, marker)) in cases.into_iter().enumerate() {
        let prompt = format!("ทดสอบโปรเจกต์ Luxion {index}");
        app.submit(provider, AccessMode::ReadOnly, prompt.clone())
            .unwrap();
        wait_for_run(&mut app);

        assert_eq!(app.state.runs.len(), index + 1);
        let run = app.state.runs.last().unwrap();
        assert!(!run.live);
        assert_eq!(run.request.provider, provider);
        assert_eq!(run.request.kind, RunKind::Chat);
        assert_eq!(run.request.prompt, prompt);
        assert_eq!(run.result.as_ref().unwrap().status, RunStatus::Succeeded);
        assert!(run.output.contains(marker));
        assert!(run.output.contains(prompt.as_str()));
    }

    drop(app);
    let reopened = project.open();
    assert_eq!(reopened.state.runs.len(), 2);
    assert_eq!(
        reopened.state.runs[0].request.prompt,
        "ทดสอบโปรเจกต์ Luxion 0"
    );
    assert_eq!(reopened.state.runs[1].request.provider, Provider::Gpt);
    assert!(!reopened.is_running());
}

#[test]
fn planner_waits_for_confirmation_and_handoff_is_explicit() {
    let project = TestProject::new();
    let mut app = project.open();

    app.propose_plan(Provider::Antigravity, "ออกแบบงาน backend และ UI".into())
        .unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 1);
    assert_eq!(app.state.runs[0].request.kind, RunKind::Plan);
    assert_eq!(app.state.runs[0].request.provider, Provider::Antigravity);
    assert_eq!(app.state.runs[0].request.access, AccessMode::ReadOnly);

    let mut plan = app
        .state
        .plan
        .clone()
        .expect("mock planner should produce a plan");
    assert_eq!(plan.tasks.len(), 2);
    let first = plan.tasks[0].id.clone();
    let second = plan.tasks[1].id.clone();
    assert!(plan.tasks[1].depends_on.contains(&first));
    plan.tasks[0].title = "สเปก backend ที่แก้แล้ว".into();
    app.update_plan(plan).unwrap();
    assert!(app.start_task(&second, None).is_err());
    assert_eq!(app.state.runs.len(), 1);

    drop(app);
    let mut app = project.open();
    assert_eq!(
        app.state.plan.as_ref().unwrap().tasks[0].title,
        "สเปก backend ที่แก้แล้ว"
    );
    assert_eq!(app.state.runs.len(), 1);
    assert!(!app.is_running());

    app.start_task(&first, None).unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 2);
    assert_eq!(app.state.runs[1].request.provider, Provider::Gpt);
    assert_eq!(
        app.state.runs[1].result.as_ref().unwrap().status,
        RunStatus::Succeeded
    );

    assert!(
        app.start_task(&second, Some("ข้อความที่ไม่มีในผลลัพธ์".into()))
            .is_err()
    );
    assert_eq!(app.state.runs.len(), 2);

    let handoff = "สเปก backend ที่แก้แล้ว".to_owned();
    assert!(app.state.runs[1].output.contains(handoff.as_str()));
    app.start_task(&second, Some(handoff.clone())).unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 3);
    let run = &app.state.runs[2];
    assert_eq!(run.request.kind, RunKind::Task);
    assert_eq!(run.request.provider, Provider::Antigravity);
    assert_eq!(run.request.handoff.as_deref(), Some(handoff.as_str()));
    assert_eq!(run.result.as_ref().unwrap().status, RunStatus::Succeeded);
    let received_handoff = format!("ข้อมูลส่งต่อ: {handoff}");
    assert!(run.output.contains(received_handoff.as_str()));
}

#[test]
fn provider_failures_stop_without_retry_or_fallback() {
    let project = TestProject::new();
    let mut app = project.open();
    let cases = [
        (Provider::Gpt, "[mock:quota]", RunStatus::QuotaExceeded),
        (
            Provider::Antigravity,
            "[mock:quota]",
            RunStatus::QuotaExceeded,
        ),
        (Provider::Gpt, "[mock:auth]", RunStatus::AuthRequired),
        (
            Provider::Antigravity,
            "[mock:network]",
            RunStatus::NetworkError,
        ),
        (Provider::Antigravity, "[mock:partial]", RunStatus::Partial),
    ];

    for (index, (provider, prompt, expected)) in cases.into_iter().enumerate() {
        app.submit(provider, AccessMode::ReadOnly, prompt.into())
            .unwrap();
        wait_for_run(&mut app);
        app.poll();
        assert_eq!(app.state.runs.len(), index + 1);

        let run = app.state.runs.last().unwrap();
        assert_eq!(run.request.provider, provider);
        assert_eq!(run.result.as_ref().unwrap().status, expected);
    }
}

#[test]
fn duplicate_submission_is_rejected_and_active_run_can_be_cancelled() {
    let project = TestProject::new();
    let mut app = project.open();

    app.submit(Provider::Gpt, AccessMode::ReadOnly, "[mock:slow]".into())
        .unwrap();
    assert!(app.is_running());
    assert!(app.set_live_enabled(true).is_err());
    assert!(!app.live_enabled());
    assert!(
        app.submit(
            Provider::Antigravity,
            AccessMode::ReadOnly,
            "duplicate".into()
        )
        .is_err()
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while app.state.runs[0].output.is_empty() && app.is_running() && Instant::now() < deadline {
        app.poll();
        thread::sleep(Duration::from_millis(10));
    }
    let streamed_output = app.state.runs[0].output.clone();
    assert!(
        app.is_running(),
        "expected text to stream before the mock CLI exits"
    );
    assert!(streamed_output.contains("[mock:gpt]"));

    app.cancel();
    wait_for_run(&mut app);

    assert_eq!(app.state.runs.len(), 1);
    assert_eq!(
        app.state.runs[0].result.as_ref().unwrap().status,
        RunStatus::Cancelled
    );
    assert!(app.state.runs[0].output.contains(streamed_output.as_str()));
}

#[test]
fn reopening_an_interrupted_run_does_not_replay_it() {
    let project = TestProject::new();
    let mut app = project.open();
    app.submit(
        Provider::Antigravity,
        AccessMode::ReadOnly,
        "[mock:slow]".into(),
    )
    .unwrap();
    assert!(app.is_running());
    drop(app);

    let mut reopened = project.open();
    reopened.poll();
    assert!(!reopened.is_running());
    assert_eq!(reopened.state.runs.len(), 1);
    assert_eq!(
        reopened.state.runs[0].result.as_ref().unwrap().status,
        RunStatus::Interrupted
    );
}

#[test]
fn enabling_live_mode_keeps_unchecked_providers_idle_and_blocks_submission() {
    let project = TestProject::new();
    let mut app = project.open();
    assert!(!app.live_enabled());

    app.set_live_enabled(true).unwrap();
    app.poll();
    assert!(app.live_enabled());
    assert!(!app.is_running());
    assert!(app.state.runs.is_empty());

    for provider in [Provider::Gpt, Provider::Antigravity] {
        assert!(matches!(app.live_status(provider), Readiness::Unchecked));
        for access in [AccessMode::ReadOnly, AccessMode::WorkspaceWrite] {
            assert!(!app.live_allows(provider, access));
            assert!(
                app.submit(provider, access, "UAT: blocked chat".into())
                    .is_err()
            );
        }
        assert!(
            app.propose_plan(provider, "UAT: blocked plan".into())
                .is_err()
        );
    }

    app.poll();
    assert!(!app.is_running());
    assert!(app.state.runs.is_empty());
    assert!(app.state.plan.is_none());

    app.set_live_enabled(false).unwrap();
    assert!(!app.is_running());
    assert!(app.state.runs.is_empty());
    app.submit(Provider::Gpt, AccessMode::ReadOnly, "UAT: mock only".into())
        .unwrap();
    wait_for_run(&mut app);

    assert_eq!(app.state.runs.len(), 1);
    assert!(!app.state.runs[0].live);
    assert!(app.state.runs[0].output.contains("[mock:gpt]"));
}

#[test]
fn live_gate_blocks_sample_tasks_and_handoffs_without_replaying_them() {
    let project = TestProject::new();
    let mut app = project.open();
    app.propose_plan(Provider::Gpt, "UAT: task gate using fixtures".into())
        .unwrap();
    wait_for_run(&mut app);

    let plan = app.state.plan.as_ref().unwrap();
    let first = plan.tasks[0].id.clone();
    let second = plan.tasks[1].id.clone();
    let handoff = plan.tasks[0].title.clone();
    app.start_task(&first, None).unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 2);
    assert!(app.state.runs[1].output.contains(handoff.as_str()));

    app.set_live_enabled(true).unwrap();
    assert!(app.start_task(&first, None).is_err());
    assert!(app.start_task(&second, Some(handoff)).is_err());
    app.poll();
    assert!(!app.is_running());
    assert_eq!(app.state.runs.len(), 2);
    assert!(app.state.runs.iter().all(|run| !run.live));

    app.set_live_enabled(false).unwrap();
    app.poll();
    assert!(!app.is_running());
    assert_eq!(app.state.runs.len(), 2);
}
