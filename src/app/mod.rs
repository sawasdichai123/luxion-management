use crate::domain::{
    AccessMode, Plan, ProjectState, Provider, RunEvent, RunKind, RunRecord, RunRequest, RunResult,
    RunStatus,
};
use crate::planning;
use crate::providers::{self, ActiveRun};
use crate::readiness::{self, Readiness, Verified};
use crate::storage::Store;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

const READINESS_WINDOW: Duration = Duration::from_secs(90);

pub struct Coordinator {
    pub state: ProjectState,
    pub notice: Option<String>,
    store: Store,
    executable: PathBuf,
    active: Option<CurrentRun>,
    dirty: bool,
    live_checks: [PendingCheck; 2],
    codex_billing_confirmed: bool,
}

#[derive(Default)]
enum PendingCheck {
    #[default]
    Unchecked,
    Checking(Receiver<Result<Verified, String>>),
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

    pub fn task_access(&self, provider: Provider) -> AccessMode {
        if self.live_enabled()
            && !providers::live_access_supported(provider, AccessMode::WorkspaceWrite)
        {
            AccessMode::ReadOnly
        } else {
            AccessMode::WorkspaceWrite
        }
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
        updated.workspace = Some(path);
        updated.plan = None;
        updated.plan_revision_run_id = self.last_run_id();
        updated.inactive_plan = None;
        updated.inactive_plan_revision_run_id = self.last_run_id();
        self.commit(updated)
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

    pub fn start_task(&mut self, id: &str, handoff: Option<String>) -> Result<(), String> {
        self.require_idle()?;
        let task = self
            .state
            .plan
            .as_ref()
            .and_then(|plan| plan.tasks.iter().find(|task| task.id == id))
            .ok_or_else(|| "ไม่พบงานในแผนปัจจุบัน".to_owned())?;
        let workspace = self.workspace()?;
        let completed = |task_id: &str| {
            self.state.runs.iter().any(|run| {
                run.request.workspace == *workspace
                    && run.live == self.live_enabled()
                    && run.request.id >= self.state.plan_revision_run_id
                    && run.task_id.as_deref() == Some(task_id)
                    && succeeded(run)
            })
        };
        if let Some(dependency) = task
            .depends_on
            .iter()
            .find(|dependency| !completed(dependency))
        {
            return Err(format!("รอให้งาน {dependency} เสร็จก่อน"));
        }
        if let Some(excerpt) = &handoff
            && (excerpt.trim().is_empty()
                || !self.state.runs.iter().any(|run| {
                    run.request.workspace == *workspace
                        && run.live == self.live_enabled()
                        && succeeded(run)
                        && run.output.contains(excerpt)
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
            self.task_access(task.provider),
            RunKind::Task,
            prompt,
            handoff,
            Some(id.into()),
        )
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
            if let PendingCheck::Checking(receiver) = check {
                match receiver.try_recv() {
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
                    self.dirty = true;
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
        if self.dirty {
            match self.store.save(&self.state) {
                Ok(()) => self.dirty = false,
                Err(error) => self.notice = Some(database_error(error)),
            }
        }
    }

    fn launch(
        &mut self,
        provider: Provider,
        access: AccessMode,
        kind: RunKind,
        prompt: String,
        handoff: Option<String>,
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
        let request = RunRequest {
            id,
            provider,
            kind,
            workspace,
            access,
            prompt,
            handoff,
        };
        let mut updated = self.state.clone();
        updated.runs.push(RunRecord {
            request: request.clone(),
            output: String::new(),
            result: None,
            task_id,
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
        self.dirty = true;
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
        Ok(())
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn succeeded(run: &RunRecord) -> bool {
    run.result
        .as_ref()
        .is_some_and(|result| result.status == RunStatus::Succeeded)
}

fn swap_plan_mode(state: &mut ProjectState) {
    std::mem::swap(&mut state.plan, &mut state.inactive_plan);
    std::mem::swap(
        &mut state.plan_revision_run_id,
        &mut state.inactive_plan_revision_run_id,
    );
    state.plan_live = !state.plan_live;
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
