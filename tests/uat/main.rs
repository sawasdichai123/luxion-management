use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use luxion_management::app::Coordinator;
use luxion_management::domain::{AccessMode, Handoff, Plan, Provider, RunKind, RunStatus};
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
    assert!(app.start_task(&second, AccessMode::ReadOnly, None).is_err());
    assert_eq!(app.state.runs.len(), 1);

    drop(app);
    let mut app = project.open();
    assert_eq!(
        app.state.plan.as_ref().unwrap().tasks[0].title,
        "สเปก backend ที่แก้แล้ว"
    );
    assert_eq!(app.state.runs.len(), 1);
    assert!(!app.is_running());

    app.start_task(&first, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 2);
    assert_eq!(app.state.runs[1].request.provider, Provider::Gpt);
    assert_eq!(app.state.runs[1].request.access, AccessMode::ReadOnly);
    assert_eq!(
        app.state.runs[1].result.as_ref().unwrap().status,
        RunStatus::Succeeded
    );

    let source_id = app.state.runs[1].request.id;
    assert!(
        app.start_task(
            &second,
            AccessMode::ReadOnly,
            Some(Handoff {
                run_id: source_id,
                text: "ข้อความที่ไม่มีในผลลัพธ์".into(),
            })
        )
        .is_err()
    );
    assert_eq!(app.state.runs.len(), 2);

    let handoff = "สเปก backend ที่แก้แล้ว".to_owned();
    assert!(app.state.runs[1].output.contains(handoff.as_str()));
    app.start_task(
        &second,
        AccessMode::ReadOnly,
        Some(Handoff {
            run_id: source_id,
            text: handoff.clone(),
        }),
    )
    .unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 3);
    let run = &app.state.runs[2];
    assert_eq!(run.request.kind, RunKind::Task);
    assert_eq!(run.request.provider, Provider::Antigravity);
    assert_eq!(run.request.handoff.as_deref(), Some(handoff.as_str()));
    assert_eq!(run.handoff_run_id, Some(source_id));
    assert_eq!(run.result.as_ref().unwrap().status, RunStatus::Succeeded);
    let received_handoff = format!("ข้อมูลส่งต่อ: {handoff}");
    assert!(run.output.contains(received_handoff.as_str()));
}

#[test]
fn plan_writes_require_explicit_access_and_legacy_tasks_default_to_read_only() {
    let project = TestProject::new();
    let mut app = project.open();
    app.propose_plan(Provider::Antigravity, "แบ่งงาน".into())
        .unwrap();
    wait_for_run(&mut app);
    let mut legacy = serde_json::to_value(app.state.plan.as_ref().unwrap()).unwrap();
    legacy["tasks"][0].as_object_mut().unwrap().remove("access");
    let mut plan: Plan = serde_json::from_value(legacy).unwrap();
    assert_eq!(plan.tasks[0].access, AccessMode::ReadOnly);
    let first = plan.tasks[0].id.clone();
    assert!(
        app.start_task(&first, AccessMode::WorkspaceWrite, None)
            .is_err()
    );

    plan.tasks[0].access = AccessMode::WorkspaceWrite;
    app.update_plan(plan).unwrap();
    assert!(app.start_task(&first, AccessMode::ReadOnly, None).is_err());
    assert_eq!(app.state.runs.len(), 1);
    app.start_task(&first, AccessMode::WorkspaceWrite, None)
        .unwrap();
    wait_for_run(&mut app);
    assert_eq!(
        app.state.runs.last().unwrap().request.access,
        AccessMode::WorkspaceWrite
    );
}

#[test]
fn switching_projects_restores_plans_revisions_and_drafts_in_both_modes() {
    let project = TestProject::new();
    let mut app = project.open();
    let original = app.state.workspace.clone().unwrap();
    let other = project._root.path().join("another workspace");
    fs::create_dir(&other).unwrap();
    app.propose_plan(Provider::Gpt, "แผนเดิม".into()).unwrap();
    wait_for_run(&mut app);
    let mock = app.state.plan.clone().unwrap();
    let revision = app.state.plan_revision_run_id;
    let first = &mock.tasks[0].id;
    app.start_task(first, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    app.set_prompt("ร่างจำลอง A".into());

    let mut live = mock.clone();
    live.tasks[0].title = "แผนจริงที่บันทึกไว้".into();
    app.state.inactive_plan = Some(live.clone());
    app.state.inactive_plan_revision_run_id = 42;
    app.set_live_enabled(true).unwrap();
    assert!(app.prompt().is_empty());
    app.set_prompt("ร่างจริง A".into());
    app.set_workspace(other.clone()).unwrap();
    assert!(app.state.plan.is_none());
    assert!(app.prompt().is_empty());
    app.set_prompt("ร่างจริง B".into());
    app.set_live_enabled(false).unwrap();
    app.set_prompt("ร่างจำลอง B".into());
    drop(app);

    let mut app = open(&project.database);
    assert_eq!(app.prompt(), "ร่างจำลอง B");
    app.set_workspace(original).unwrap();
    assert_eq!(app.prompt(), "ร่างจำลอง A");
    assert_eq!(app.state.plan.as_ref(), Some(&mock));
    assert_eq!(app.state.plan_revision_run_id, revision);
    assert!(app.task_succeeded(first));
    app.set_live_enabled(true).unwrap();
    assert_eq!(app.prompt(), "ร่างจริง A");
    assert_eq!(app.state.plan.as_ref(), Some(&live));
    assert_eq!(app.state.plan_revision_run_id, 42);
    app.set_workspace(other).unwrap();
    assert_eq!(app.prompt(), "ร่างจริง B");
    assert!(app.state.plan.is_none());
}

#[test]
fn a_failed_latest_attempt_blocks_dependents_and_obsoletes_its_previous_output() {
    let project = TestProject::new();
    let mut app = project.open();
    app.propose_plan(Provider::Gpt, "แบ่งงาน".into()).unwrap();
    wait_for_run(&mut app);
    let tasks = app.state.plan.as_ref().unwrap().tasks.clone();
    let first = &tasks[0].id;
    let second = &tasks[1].id;
    app.start_task(first, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    let stale_id = app.state.runs.last().unwrap().request.id;
    assert!(app.task_succeeded(first));
    drop(app);

    let missing_mock = project._root.path().join("missing.exe");
    let mut app = Coordinator::open(&project.database, missing_mock).unwrap();
    assert!(app.start_task(first, AccessMode::ReadOnly, None).is_err());
    assert_eq!(
        app.state
            .runs
            .last()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .status,
        RunStatus::Failed
    );
    drop(app);

    let mut app = project.open();
    assert!(!app.task_succeeded(first));
    assert!(!app.handoff_sources().any(|run| run.request.id == stale_id));
    assert!(app.start_task(second, AccessMode::ReadOnly, None).is_err());
    app.start_task(first, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    let latest_id = app.state.runs.last().unwrap().request.id;
    assert!(app.task_succeeded(first));
    let handoff = |run_id| {
        Some(Handoff {
            run_id,
            text: tasks[0].title.clone(),
        })
    };
    assert!(
        app.start_task(second, AccessMode::ReadOnly, handoff(stale_id))
            .is_err()
    );
    app.start_task(second, AccessMode::ReadOnly, handoff(latest_id))
        .unwrap();
    wait_for_run(&mut app);
    assert_eq!(
        app.state.runs.last().unwrap().handoff_run_id,
        Some(latest_id)
    );
}

#[test]
fn rerunning_upstream_task_invalidates_transitive_dependents_and_handoffs() {
    let project = TestProject::new();
    let mut app = project.open();
    app.propose_plan(Provider::Gpt, "แผนสามขั้น".into()).unwrap();
    wait_for_run(&mut app);

    let mut plan = app.state.plan.clone().unwrap();
    let a = plan.tasks[0].id.clone();
    let b = plan.tasks[1].id.clone();
    let c = "verify".to_owned();
    let mut task_c = plan.tasks[1].clone();
    task_c.id = c.clone();
    task_c.title = "ตรวจผลรวมขั้นสุดท้าย".into();
    task_c.depends_on = vec![b.clone()];
    plan.tasks.push(task_c);
    app.update_plan(plan.clone()).unwrap();

    app.start_task(&a, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    let a_first = app.state.runs.last().unwrap().request.id;
    app.start_task(&b, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    let b_first = app.state.runs.last().unwrap().request.id;
    app.start_task(&c, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    let c_first = app.state.runs.last().unwrap().request.id;
    assert_eq!(app.effective_task_runs().len(), 3);
    assert!(app.task_succeeded(&a));
    assert!(app.task_succeeded(&b));
    assert!(app.task_succeeded(&c));
    assert!(app.handoff_sources().any(|run| run.request.id == b_first));
    assert!(app.handoff_sources().any(|run| run.request.id == c_first));

    // A fails on rerun -> A, B, and C are all invalidated and stale handoffs are rejected.
    drop(app);
    let missing_mock = project._root.path().join("missing.exe");
    let mut app = Coordinator::open(&project.database, missing_mock).unwrap();
    assert!(app.start_task(&a, AccessMode::ReadOnly, None).is_err());
    drop(app);

    let mut app = project.open();
    assert!(app.effective_task_runs().is_empty());
    assert!(!app.task_succeeded(&a));
    assert!(!app.task_succeeded(&b));
    assert!(!app.task_succeeded(&c));
    assert!(!app.handoff_sources().any(|run| run.request.id == a_first));
    assert!(!app.handoff_sources().any(|run| run.request.id == b_first));
    assert!(!app.handoff_sources().any(|run| run.request.id == c_first));
    assert!(app.start_task(&b, AccessMode::ReadOnly, None).is_err());
    assert!(app.start_task(&c, AccessMode::ReadOnly, None).is_err());

    // A succeeds on rerun -> A is effective again, but B and C stay invalidated until recomputed.
    app.start_task(&a, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    let a_second = app.state.runs.last().unwrap().request.id;
    assert!(a_second > c_first);
    assert!(app.task_succeeded(&a));
    assert!(!app.task_succeeded(&b));
    assert!(!app.task_succeeded(&c));
    assert_eq!(app.effective_task_runs().len(), 1);
    assert!(app.handoff_sources().any(|run| run.request.id == a_second));
    assert!(!app.handoff_sources().any(|run| run.request.id == a_first));
    assert!(!app.handoff_sources().any(|run| run.request.id == b_first));
    assert!(!app.handoff_sources().any(|run| run.request.id == c_first));
    assert!(app.start_task(&c, AccessMode::ReadOnly, None).is_err());
    assert!(
        app.start_task(
            &c,
            AccessMode::ReadOnly,
            Some(Handoff {
                run_id: b_first,
                text: plan.tasks[1].title.clone(),
            })
        )
        .is_err()
    );

    // Recompute B -> A and B are effective, C still waits until recomputed.
    app.start_task(
        &b,
        AccessMode::ReadOnly,
        Some(Handoff {
            run_id: a_second,
            text: plan.tasks[0].title.clone(),
        }),
    )
    .unwrap();
    wait_for_run(&mut app);
    let b_second = app.state.runs.last().unwrap().request.id;
    assert!(app.task_succeeded(&b));
    assert!(!app.task_succeeded(&c));
    assert_eq!(app.effective_task_runs().len(), 2);
    assert!(!app.handoff_sources().any(|run| run.request.id == b_first));
    assert!(app.handoff_sources().any(|run| run.request.id == b_second));

    // Recompute C -> full chain is valid again.
    app.start_task(
        &c,
        AccessMode::ReadOnly,
        Some(Handoff {
            run_id: b_second,
            text: plan.tasks[1].title.clone(),
        }),
    )
    .unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.effective_task_runs().len(), 3);
    assert!(app.task_succeeded(&c));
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
    app.start_task(&first, AccessMode::ReadOnly, None).unwrap();
    wait_for_run(&mut app);
    assert_eq!(app.state.runs.len(), 2);
    assert!(app.state.runs[1].output.contains(handoff.as_str()));

    app.set_live_enabled(true).unwrap();
    assert!(app.start_task(&first, AccessMode::ReadOnly, None).is_err());
    assert!(
        app.start_task(
            &second,
            AccessMode::ReadOnly,
            Some(Handoff {
                run_id: app.state.runs[1].request.id,
                text: handoff,
            })
        )
        .is_err()
    );
    app.poll();
    assert!(!app.is_running());
    assert_eq!(app.state.runs.len(), 2);
    assert!(app.state.runs.iter().all(|run| !run.live));

    app.set_live_enabled(false).unwrap();
    app.poll();
    assert!(!app.is_running());
    assert_eq!(app.state.runs.len(), 2);
}
