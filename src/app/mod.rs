use crate::domain::{
    AccessMode, Handoff, Plan, PlanTask, ProjectState, Provider, RunEvent, RunKind, RunRecord,
    RunRequest, RunResult, RunStatus, SavedWorkspace, WorkspaceMode,
};
use crate::planning;
use crate::providers::{self, ActiveRun};
use crate::readiness::{self, CheckHandle, Readiness, Verified};
use crate::storage::Store;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

const READINESS_WINDOW: Duration = Duration::from_secs(90);
const SAVE_COALESCE_INTERVAL: Duration = Duration::from_millis(600);

pub struct Coordinator {
    pub state: ProjectState,
    pub notice: Option<String>,
    store: Store,
    executable: PathBuf,
    active: Option<CurrentRun>,
    dirty: bool,
    dirty_since: Option<Instant>,
    flush_immediately: bool,
    live_checks: [PendingCheck; 2],
    codex_billing_confirmed: bool,
}

#[derive(Default)]
enum PendingCheck {
    #[default]
    Unchecked,
    Checking(CheckHandle),
    Ready(Verified),
    Blocked(String),
}

struct CurrentRun {
    id: u64,
    process: ActiveRun,
}

impl Coordinator {
    pub fn open(database: &Path, mock_executable: PathBuf) -> Result<Self, String> {
        let store = Store::open(database).map_err(database_error)?;
        let mut state = store.load().map_err(database_error)?;
        let reset_mode = state.plan_live;
        let mut recovered = false;
        if state.plan_live {
            swap_plan_mode(&mut state);
        }
        for run in state.runs.iter_mut().filter(|run| run.result.is_none()) {
            run.result = Some(result_for(run, RunStatus::Interrupted, "แอปปิดก่อนงานเสร็จ"));
            recovered = true;
        }
        if recovered || reset_mode {
            store.save(&state).map_err(database_error)?;
        }
        Ok(Self {
            state,
            notice: recovered.then(|| "กู้ประวัติงานที่ขาดตอนแล้ว".into()),
            store,
            executable: mock_executable,
            active: None,
            dirty: false,
            dirty_since: None,
            flush_immediately: false,
            live_checks: Default::default(),
            codex_billing_confirmed: false,
        })
    }

    pub fn live_enabled(&self) -> bool {
        self.state.plan_live
    }

    pub fn set_live_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.require_idle()?;
        if self.live_enabled() != enabled {
            let mut updated = self.state.clone();
            swap_plan_mode(&mut updated);
            self.commit(updated)?;
            self.live_checks = Default::default();
            self.codex_billing_confirmed = false;
            self.notice = None;
        }
        Ok(())
    }

    pub fn codex_billing_confirmed(&self) -> bool {
        self.codex_billing_confirmed
    }

    pub fn confirm_codex_billing(&mut self, confirmed: bool) -> Result<(), String> {
        self.require_idle()?;
        if !self.live_enabled() {
            return Err("เลือกโหมดจริงก่อนตรวจการตั้งค่า Codex".into());
        }
        if self.codex_billing_confirmed != confirmed {
            self.codex_billing_confirmed = confirmed;
            self.live_checks[provider_index(Provider::Gpt)] = PendingCheck::Unchecked;
        }
        Ok(())
    }

    pub fn refresh_live_readiness(&mut self, provider: Provider) -> Result<(), String> {
        self.require_idle()?;
        if !self.live_enabled() {
            return Err("เลือกโหมดจริงก่อนตรวจบัญชี".into());
        }
        let check = &mut self.live_checks[provider_index(provider)];
        if matches!(check, PendingCheck::Checking(_)) {
            return Ok(());
        }
        *check = PendingCheck::Checking(readiness::begin(provider, self.codex_billing_confirmed));
        Ok(())
    }

    pub fn live_status(&self, provider: Provider) -> Readiness {
        match &self.live_checks[provider_index(provider)] {
            PendingCheck::Unchecked => Readiness::Unchecked,
            PendingCheck::Checking(_) => Readiness::Checking,
            PendingCheck::Ready(verified) if verified.checked.elapsed() < READINESS_WINDOW => {
                Readiness::Ready(verified.summary.clone())
            }
            PendingCheck::Ready(_) => Readiness::Blocked("ผลตรวจเกิน 90 วินาที กรุณาตรวจใหม่".into()),
            PendingCheck::Blocked(message) => Readiness::Blocked(message.clone()),
        }
    }

    pub fn live_allows(&self, provider: Provider, access: AccessMode) -> bool {
        self.live_enabled()
            && providers::live_access_supported(provider, access)
            && matches!(self.live_status(provider), Readiness::Ready(_))
    }

    pub fn prompt(&self) -> &str {
        &self.state.prompt_drafts[usize::from(self.live_enabled())]
    }

    pub fn set_prompt(&mut self, prompt: String) {
        if self.state.workspace.is_some() && self.prompt() != prompt {
            let mode = usize::from(self.live_enabled());
            self.state.prompt_drafts[mode] = prompt;
            self.mark_dirty(false);
        }
    }

    pub fn next_flush_in(&self) -> Option<Duration> {
        if !self.dirty {
            return None;
        }
        if self.flush_immediately {
            return Some(Duration::ZERO);
        }
        let elapsed = self
            .dirty_since
            .map_or(Duration::ZERO, |since| since.elapsed());
        Some(SAVE_COALESCE_INTERVAL.saturating_sub(elapsed))
    }

    pub fn next_readiness_expiry(&self) -> Option<Duration> {
        if !self.live_enabled() {
            return None;
        }
        self.live_checks
            .iter()
            .filter_map(|check| match check {
                PendingCheck::Ready(verified) => {
                    let elapsed = verified.checked.elapsed();
                    (elapsed < READINESS_WINDOW).then(|| READINESS_WINDOW - elapsed)
                }
                _ => None,
            })
            .min()
    }

    pub fn set_workspace(&mut self, path: PathBuf) -> Result<(), String> {
        self.require_idle()?;
        let path = path
            .canonicalize()
            .map_err(|error| format!("เปิดโฟลเดอร์ไม่ได้ ({error})"))?;
        if !path.is_dir() {
            return Err("เลือกโฟลเดอร์โปรเจกต์".into());
        }
        if self.state.workspace.as_ref() == Some(&path) {
            return Ok(());
        }
        let mut updated = self.state.clone();
        let [mock_prompt, live_prompt] = std::mem::take(&mut updated.prompt_drafts);
        let mut mock = WorkspaceMode {
            plan: updated.plan.take(),
            revision: updated.plan_revision_run_id,
            prompt: mock_prompt,
        };
        let mut live = WorkspaceMode {
            plan: updated.inactive_plan.take(),
            revision: updated.inactive_plan_revision_run_id,
            prompt: live_prompt,
        };
        if updated.plan_live {
            std::mem::swap(&mut mock.plan, &mut live.plan);
            std::mem::swap(&mut mock.revision, &mut live.revision);
        }
        if let Some(previous) = updated.workspace.replace(path.clone()) {
            updated.parked_workspaces.push(SavedWorkspace {
                path: previous,
                mock,
                live,
            });
        }
        let restored = updated
            .parked_workspaces
            .iter()
            .position(|saved| saved.path == path)
            .map(|index| updated.parked_workspaces.swap_remove(index));
        let (mock, live) = restored.map_or_else(Default::default, |saved| (saved.mock, saved.live));
        updated.prompt_drafts = [mock.prompt, live.prompt];
        updated.plan = mock.plan;
        updated.plan_revision_run_id = mock.revision;
        updated.inactive_plan = live.plan;
        updated.inactive_plan_revision_run_id = live.revision;
        if updated.plan_live {
            swap_plans(&mut updated);
        }
        self.commit(updated)?;
        self.notice = None;
        Ok(())
    }

    pub fn submit(
        &mut self,
        provider: Provider,
        access: AccessMode,
        prompt: String,
    ) -> Result<(), String> {
        self.launch(provider, access, RunKind::Chat, prompt, None, None)
    }

    pub fn propose_plan(&mut self, provider: Provider, prompt: String) -> Result<(), String> {
        self.launch(
            provider,
            AccessMode::ReadOnly,
            RunKind::Plan,
            prompt,
            None,
            None,
        )
    }

    pub fn update_plan(&mut self, plan: Plan) -> Result<(), String> {
        self.require_idle()?;
        if self.state.plan.is_none() {
            return Err("ขอแผนก่อนแก้รายการงาน".into());
        }
        planning::validate(&plan)?;
        if self.state.plan.as_ref() == Some(&plan) {
            return Ok(());
        }
        let mut updated = self.state.clone();
        updated.plan = Some(plan);
        updated.plan_revision_run_id = self.last_run_id().saturating_add(1);
        self.commit(updated)
    }

    pub fn effective_task_runs(&self) -> HashMap<&str, u64> {
        let Some(plan) = &self.state.plan else {
            return HashMap::new();
        };
        let mut latest: HashMap<&str, &RunRecord> = HashMap::new();
        for run in &self.state.runs {
            if self.in_current_project(run)
                && run.request.kind == RunKind::Task
                && run.request.id >= self.state.plan_revision_run_id
                && let Some(task_id) = run.task_id.as_deref()
            {
                latest
                    .entry(task_id)
                    .and_modify(|current| {
                        if run.request.id >= current.request.id {
                            *current = run;
                        }
                    })
                    .or_insert(run);
            }
        }
        let tasks: HashMap<&str, &PlanTask> = plan
            .tasks
            .iter()
            .map(|task| (task.id.as_str(), task))
            .collect();
        let mut memo: HashMap<&str, Option<u64>> = HashMap::new();
        let mut visiting: HashSet<&str> = HashSet::new();
        for task in &plan.tasks {
            resolve_effective_run(task.id.as_str(), &tasks, &latest, &mut memo, &mut visiting);
        }
        memo.into_iter()
            .filter_map(|(id, run_id)| run_id.map(|run_id| (id, run_id)))
            .collect()
    }

    pub fn task_succeeded(&self, id: &str) -> bool {
        self.effective_task_runs().contains_key(id)
    }

    pub fn handoff_sources(&self) -> impl Iterator<Item = &RunRecord> {
        let effective = self.effective_task_runs();
        self.state
            .runs
            .iter()
            .rev()
            .filter(|run| self.in_current_project(run))
            .filter(move |run| match run.request.kind {
                RunKind::Chat => true,
                RunKind::Plan => false,
                RunKind::Task => run
                    .task_id
                    .as_deref()
                    .is_some_and(|id| effective.get(id).copied() == Some(run.request.id)),
            })
            .filter(|run| succeeded(run) && !run.output.trim().is_empty())
    }

    pub fn start_task(
        &mut self,
        id: &str,
        approved_access: AccessMode,
        handoff: Option<Handoff>,
    ) -> Result<(), String> {
        self.require_idle()?;
        let task = self
            .state
            .plan
            .as_ref()
            .and_then(|plan| plan.tasks.iter().find(|task| task.id == id))
            .ok_or_else(|| "ไม่พบงานในแผนปัจจุบัน".to_owned())?;
        if approved_access != task.access {
            return Err("ยืนยันสิทธิ์ตามที่ระบุในแผนก่อนเริ่มงาน".into());
        }
        if let Some(dependency) = task
            .depends_on
            .iter()
            .find(|dependency| !self.task_succeeded(dependency))
        {
            return Err(format!("รอให้งาน {dependency} เสร็จก่อน"));
        }
        if let Some(handoff) = &handoff
            && (handoff.text.trim().is_empty()
                || !self.handoff_sources().any(|run| {
                    run.request.id == handoff.run_id && run.output.contains(&handoff.text)
                }))
        {
            return Err("เลือกข้อความจากผลสำเร็จของโปรเจกต์นี้ก่อนส่งต่อ".into());
        }
        let prompt = format!(
            "{}\nขอบเขตไฟล์: {}\nเกณฑ์เสร็จ: {}",
            task.title,
            task.scope.join(", "),
            task.done_when
        );
        self.launch(
            task.provider,
            task.access,
            RunKind::Task,
            prompt,
            handoff,
            Some(id.into()),
        )
    }

    fn in_current_project(&self, run: &RunRecord) -> bool {
        Some(&run.request.workspace) == self.state.workspace.as_ref()
            && run.live == self.live_enabled()
    }

    pub fn is_running(&self) -> bool {
        self.active.is_some()
    }

    pub fn cancel(&mut self) {
        if let Some(active) = &self.active {
            active.process.cancel.store(true, Ordering::Release);
        }
    }

    pub fn poll(&mut self) {
        for check in &mut self.live_checks {
            if let PendingCheck::Checking(check_handle) = check {
                match check_handle.receiver.try_recv() {
                    Ok(Ok(verified)) => *check = PendingCheck::Ready(verified),
                    Ok(Err(message)) => *check = PendingCheck::Blocked(message),
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => {
                        *check = PendingCheck::Blocked("การตรวจบัญชีจบโดยไม่มีผล".into())
                    }
                }
            }
        }
        for _ in 0..128 {
            let Some(active) = &self.active else { break };
            let id = active.id;
            let result = match active.process.events.try_recv() {
                Ok(RunEvent::Started { .. }) => continue,
                Ok(RunEvent::Output {
                    id: output_id,
                    text,
                }) if output_id == id => {
                    self.current_record(id).output.push_str(&text);
                    self.mark_dirty(false);
                    continue;
                }
                Ok(RunEvent::Finished(result)) if result.id == id => result,
                Ok(_) => continue,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => result_for(
                    self.current_record(id),
                    RunStatus::Failed,
                    "CLI จบโดยไม่มีผลลัพธ์",
                ),
            };
            self.finish(id, result);
            break;
        }
        let should_flush = self.dirty
            && (self.flush_immediately
                || self
                    .dirty_since
                    .is_some_and(|since| since.elapsed() >= SAVE_COALESCE_INTERVAL));
        if should_flush {
            self.flush();
        }
    }

    fn launch(
        &mut self,
        provider: Provider,
        access: AccessMode,
        kind: RunKind,
        prompt: String,
        handoff: Option<Handoff>,
        task_id: Option<String>,
    ) -> Result<(), String> {
        self.require_idle()?;
        if prompt.trim().is_empty() {
            return Err("กรอกข้อความก่อนส่ง".into());
        }
        let live = self.live_enabled();
        let path = if live {
            if !providers::live_access_supported(provider, access) {
                return Err("CLI นี้ยังยืนยันสิทธิ์สำหรับโหมดที่เลือกไม่ได้".into());
            }
            match &self.live_checks[provider_index(provider)] {
                PendingCheck::Ready(verified) if verified.checked.elapsed() < READINESS_WINDOW => {
                    verified.executable.clone()
                }
                _ => return Err("ตรวจบัญชี โควต้า และเครดิตของผู้รับงานก่อนส่งจริง".into()),
            }
        } else {
            self.executable.clone()
        };
        let workspace = self.workspace()?.clone();
        if !workspace.is_dir() {
            return Err("โฟลเดอร์โปรเจกต์ไม่พร้อมใช้งาน".into());
        }
        let id = self
            .last_run_id()
            .checked_add(1)
            .ok_or_else(|| "ไม่สามารถสร้างรหัสงานใหม่ได้".to_owned())?;
        let handoff_run_id = handoff.as_ref().map(|source| source.run_id);
        let request = RunRequest {
            id,
            provider,
            kind,
            workspace,
            access,
            prompt,
            handoff: handoff.map(|source| source.text),
        };
        let mut updated = self.state.clone();
        updated.runs.push(RunRecord {
            request: request.clone(),
            output: String::new(),
            result: None,
            task_id,
            handoff_run_id,
            live,
        });
        self.commit(updated)?;
        self.notice = None;
        let process = if live {
            self.live_checks[provider_index(provider)] = PendingCheck::Unchecked;
            providers::start_live(request, &path)
        } else {
            providers::start_mock(request, &path)
        };
        match process {
            Ok(process) => {
                self.active = Some(CurrentRun { id, process });
                Ok(())
            }
            Err(error) => {
                let message = format!("เริ่ม CLI ไม่ได้ ({error})");
                let result = result_for(self.current_record(id), RunStatus::Failed, &message);
                self.finish(id, result);
                self.poll();
                Err(message)
            }
        }
    }

    fn finish(&mut self, id: u64, mut result: RunResult) {
        let record = self.current_record(id);
        if result.output.is_empty() {
            result.output.clone_from(&record.output);
        }
        if record.request.kind == RunKind::Plan && result.status == RunStatus::Succeeded {
            match planning::parse(&result.output) {
                Ok(plan) => {
                    self.state.plan = Some(plan);
                    self.state.plan_revision_run_id = id.saturating_add(1);
                }
                Err(error) => {
                    result.status = RunStatus::Failed;
                    result.message = Some(error);
                }
            }
        }
        let record = self.current_record(id);
        record.output.clone_from(&result.output);
        record.result = Some(result);
        self.active = None;
        self.mark_dirty(true);
    }

    fn mark_dirty(&mut self, immediate: bool) {
        self.dirty = true;
        self.dirty_since.get_or_insert_with(Instant::now);
        if immediate {
            self.flush_immediately = true;
        }
    }

    fn flush(&mut self) {
        match self.store.save(&self.state) {
            Ok(()) => {
                self.dirty = false;
                self.dirty_since = None;
                self.flush_immediately = false;
            }
            Err(error) => {
                self.notice = Some(database_error(error));
                // Back off retries if the database is temporarily unavailable.
                self.dirty_since = Some(Instant::now());
                self.flush_immediately = false;
            }
        }
    }

    fn current_record(&mut self, id: u64) -> &mut RunRecord {
        self.state
            .runs
            .last_mut()
            .filter(|record| record.request.id == id)
            .expect("active run is the latest record")
    }

    fn workspace(&self) -> Result<&PathBuf, String> {
        self.state
            .workspace
            .as_ref()
            .ok_or_else(|| "เลือกโฟลเดอร์โปรเจกต์ก่อน".into())
    }

    fn last_run_id(&self) -> u64 {
        self.state.runs.last().map_or(0, |run| run.request.id)
    }

    fn require_idle(&self) -> Result<(), String> {
        if self.is_running() {
            Err("รอให้งานปัจจุบันเสร็จหรือยกเลิกก่อน".into())
        } else {
            Ok(())
        }
    }

    fn commit(&mut self, state: ProjectState) -> Result<(), String> {
        self.store.save(&state).map_err(database_error)?;
        self.state = state;
        self.dirty = false;
        self.dirty_since = None;
        self.flush_immediately = false;
        Ok(())
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.cancel();
        if self.dirty {
            let _ = self.store.save(&self.state);
        }
    }
}

fn resolve_effective_run<'a>(
    id: &'a str,
    tasks: &HashMap<&'a str, &'a PlanTask>,
    latest: &HashMap<&'a str, &'a RunRecord>,
    memo: &mut HashMap<&'a str, Option<u64>>,
    visiting: &mut HashSet<&'a str>,
) -> Option<u64> {
    if let Some(&cached) = memo.get(id) {
        return cached;
    }
    if !visiting.insert(id) {
        return None;
    }
    let mut resolved = None;
    if let Some(task) = tasks.get(id)
        && let Some(run) = latest.get(id)
        && succeeded(run)
    {
        let run_id = run.request.id;
        let deps_valid = task.depends_on.iter().all(|dependency| {
            resolve_effective_run(dependency.as_str(), tasks, latest, memo, visiting)
                .is_some_and(|dep_run_id| dep_run_id < run_id)
        });
        if deps_valid {
            resolved = Some(run_id);
        }
    }
    visiting.remove(id);
    memo.insert(id, resolved);
    resolved
}

fn succeeded(run: &RunRecord) -> bool {
    run.result
        .as_ref()
        .is_some_and(|result| result.status == RunStatus::Succeeded)
}

fn swap_plan_mode(state: &mut ProjectState) {
    swap_plans(state);
    state.plan_live = !state.plan_live;
}

fn swap_plans(state: &mut ProjectState) {
    std::mem::swap(&mut state.plan, &mut state.inactive_plan);
    std::mem::swap(
        &mut state.plan_revision_run_id,
        &mut state.inactive_plan_revision_run_id,
    );
}

fn provider_index(provider: Provider) -> usize {
    match provider {
        Provider::Gpt => 0,
        Provider::Antigravity => 1,
    }
}

fn result_for(run: &RunRecord, status: RunStatus, message: &str) -> RunResult {
    RunResult {
        id: run.request.id,
        status,
        output: run.output.clone(),
        message: Some(message.into()),
        session_id: None,
    }
}

fn database_error(error: rusqlite::Error) -> String {
    format!("ไม่สามารถใช้ประวัติในเครื่องได้ ({error})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_coordinator() -> (tempfile::TempDir, PathBuf, Coordinator) {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("luxion.sqlite3");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = Coordinator::open(&database, root.path().join("mock.exe")).unwrap();
        app.set_workspace(workspace).unwrap();
        (root, database, app)
    }

    #[test]
    fn rapid_prompt_edits_coalesce_writes_and_persist_on_commit_and_drop() {
        let (_root, database, mut app) = test_coordinator();
        let baseline = app.store.save_count();

        for draft in ["ก", "กข", "กขค"] {
            app.set_prompt(draft.into());
            app.poll();
        }
        assert_eq!(app.store.save_count(), baseline);
        assert!(app.next_flush_in().is_some());

        // State transitions commit synchronously and clear pending dirty state.
        app.set_live_enabled(true).unwrap();
        assert_eq!(app.store.save_count(), baseline + 1);
        assert!(app.next_flush_in().is_none());

        app.set_live_enabled(false).unwrap();
        let before_drop_draft = app.store.save_count();
        app.set_prompt("ข้อความก่อนปิด".into());
        app.poll();
        assert_eq!(app.store.save_count(), before_drop_draft);
        assert!(app.dirty);
        drop(app);

        let reopened = Coordinator::open(&database, database.with_file_name("mock.exe")).unwrap();
        assert_eq!(reopened.prompt(), "ข้อความก่อนปิด");
    }

    #[test]
    fn finish_flushes_immediately_while_incremental_updates_coalesce() {
        let (_root, _database, mut app) = test_coordinator();
        let workspace = app.state.workspace.clone().unwrap();
        app.state.runs.push(RunRecord {
            request: RunRequest {
                id: 1,
                provider: Provider::Gpt,
                kind: RunKind::Chat,
                workspace,
                access: AccessMode::ReadOnly,
                prompt: "งาน".into(),
                handoff: None,
            },
            output: "ส่วนที่ 1".into(),
            result: None,
            task_id: None,
            handoff_run_id: None,
            live: false,
        });
        let baseline = app.store.save_count();
        app.mark_dirty(false);
        app.poll();
        assert_eq!(app.store.save_count(), baseline);
        assert!(app.dirty);

        let result = RunResult {
            id: 1,
            status: RunStatus::Succeeded,
            output: "ส่วนที่ 1 ส่วนที่ 2".into(),
            message: None,
            session_id: None,
        };
        app.finish(1, result);
        assert_eq!(app.next_flush_in(), Some(Duration::ZERO));
        app.poll();
        assert_eq!(app.store.save_count(), baseline + 1);
        assert!(!app.dirty);
        assert!(app.next_flush_in().is_none());
    }

    #[test]
    fn next_readiness_expiry_tracks_live_ready_window_only() {
        let (_root, _database, mut app) = test_coordinator();
        assert!(app.next_readiness_expiry().is_none());

        app.set_live_enabled(true).unwrap();
        assert!(app.next_readiness_expiry().is_none());

        app.live_checks[provider_index(Provider::Gpt)] = PendingCheck::Ready(Verified {
            executable: PathBuf::from("codex.exe"),
            summary: "ok".into(),
            checked: Instant::now(),
        });
        let remaining = app.next_readiness_expiry().unwrap();
        assert!(remaining <= READINESS_WINDOW && !remaining.is_zero());

        app.live_checks[provider_index(Provider::Gpt)] = PendingCheck::Ready(Verified {
            executable: PathBuf::from("codex.exe"),
            summary: "expired".into(),
            checked: Instant::now() - READINESS_WINDOW,
        });
        assert!(app.next_readiness_expiry().is_none());
    }
}
