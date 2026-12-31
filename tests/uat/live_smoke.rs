use std::env;
use std::ffi::OsStr;
use std::thread;
use std::time::{Duration, Instant};

use luxion_management::domain::{AccessMode, Provider, RunKind, RunStatus};
use luxion_management::readiness::Readiness;

use super::TestProject;

const PROMPT: &str = "Reply with LUXION_UAT_OK only. Do not use tools or read/write files.";
const MARKER: &str = "LUXION_UAT_OK";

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

fn run(provider: Provider) {
    assert!(
        flag_enabled("LUXION_LIVE_SMOKE"),
        "live smoke requires LUXION_LIVE_SMOKE=1"
    );
    if provider == Provider::Gpt {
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
    if provider == Provider::Gpt {
        assert!(
            app.confirm_codex_billing(true).is_ok(),
            "could not record the billing check"
        );
    }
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
    assert!(app.state.runs.is_empty(), "readiness check created a run");
    assert!(
        app.live_allows(provider, AccessMode::ReadOnly),
        "{provider:?} readiness did not grant read-only mode: {summary}"
    );
    app.submit(provider, AccessMode::ReadOnly, PROMPT.to_owned())
        .unwrap_or_else(|error| panic!("{provider:?} live run could not start: {error}"));
    assert!(matches!(app.live_status(provider), Readiness::Unchecked));
    assert!(!app.live_allows(provider, AccessMode::ReadOnly));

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
        panic!("{provider:?} live run timed out: {summary}");
    }
    app.poll();

    assert_eq!(app.state.runs.len(), 1, "expected exactly one live run");
    let run = &app.state.runs[0];
    assert!(run.live);
    assert_eq!(run.request.provider, provider);
    assert_eq!(run.request.access, AccessMode::ReadOnly);
    assert_eq!(run.request.kind, RunKind::Chat);
    let status = run.result.as_ref().map(|result| result.status);
    assert_eq!(
        status,
        Some(RunStatus::Succeeded),
        "{provider:?} live smoke returned an unsuccessful status: {:?}",
        run.result
            .as_ref()
            .and_then(|result| result.message.as_deref())
    );
    assert!(
        run.output.trim() == MARKER,
        "{provider:?} live smoke did not return the exact expected marker: {summary}"
    );
    assert!(matches!(app.live_status(provider), Readiness::Unchecked));
    eprintln!("{provider:?} live smoke passed; readiness: {summary}");
}

fn flag_enabled(name: &str) -> bool {
    env::var_os(name).as_deref() == Some(OsStr::new("1"))
}
