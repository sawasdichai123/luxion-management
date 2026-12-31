use crate::{
    app::Coordinator,
    domain::{AccessMode, Plan, Provider, RunKind, RunStatus},
    readiness::Readiness,
};
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, RichText};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Chat,
    Plan,
}

pub struct DesktopApp {
    coordinator: Coordinator,
    view: View,
    provider: Provider,
    access: AccessMode,
    prompt: String,
    other_mode_prompt: String,
    plan_draft: Option<Plan>,
    handoff_task: Option<String>,
    handoff_run: Option<u64>,
    handoff_content: String,
}

impl DesktopApp {
    pub fn new(coordinator: Coordinator, cc: &eframe::CreationContext<'_>) -> Self {
        configure_fonts(&cc.egui_ctx);
        Self {
            coordinator,
            view: View::Chat,
            provider: Provider::Gpt,
            access: AccessMode::ReadOnly,
            prompt: String::new(),
            other_mode_prompt: String::new(),
            plan_draft: None,
            handoff_task: None,
            handoff_run: None,
            handoff_content: String::new(),
        }
    }

    fn report(&mut self, result: Result<(), String>) -> bool {
        match result {
            Ok(()) => true,
            Err(message) => {
                self.coordinator.notice = Some(message);
                false
            }
        }
    }

    fn clear_handoff(&mut self) {
        self.handoff_task = None;
        self.handoff_run = None;
        self.handoff_content.clear();
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading("Luxion Management");
            let live = self.coordinator.live_enabled();
            let (mode, switch) = if live {
                ("โหมดจริง · ใช้โควต้าของบัญชีที่เลือก", "กลับไปโหมดจำลอง")
            } else {
                ("โหมดจำลอง · ไม่มีการเรียก AI จริง", "เปิดโหมดจริง")
            };
            ui.label(RichText::new(mode).strong());
            if ui
                .add_enabled(!self.coordinator.is_running(), egui::Button::new(switch))
                .clicked()
            {
                let result = self.coordinator.set_live_enabled(!live);
                if self.report(result) {
                    std::mem::swap(&mut self.prompt, &mut self.other_mode_prompt);
                    self.plan_draft = None;
                    self.clear_handoff();
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !self.coordinator.is_running(),
                    egui::Button::new("เลือกโฟลเดอร์โปรเจกต์"),
                )
                .clicked()
            {
                let mut picker = rfd::FileDialog::new();
                if let Some(workspace) = &self.coordinator.state.workspace {
                    picker = picker.set_directory(workspace);
                }
                if let Some(workspace) = picker.pick_folder() {
                    let result = self.coordinator.set_workspace(workspace);
                    if self.report(result) {
                        self.plan_draft = None;
                        self.clear_handoff();
                    }
                }
            }
            let workspace = self
                .coordinator
                .state
                .workspace
                .as_ref()
                .map(|path| path.to_string_lossy());
            ui.label(workspace.as_deref().unwrap_or("ยังไม่ได้เลือกโปรเจกต์"));
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.view, View::Chat, "แชต");
            ui.selectable_value(&mut self.view, View::Plan, "แผนงาน");
            if self.coordinator.is_running() {
                ui.spinner();
                ui.label("กำลังทำงาน");
                if ui.button("ยกเลิกงาน").clicked() {
                    self.coordinator.cancel();
                }
            }
        });
        if let Some(message) = &self.coordinator.notice {
            ui.colored_label(Color32::from_rgb(200, 113, 54), message);
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        ui.add(
            egui::TextEdit::multiline(&mut self.prompt)
                .hint_text("พิมพ์ข้อความหรืออธิบายงานที่ต้องการแบ่ง")
                .desired_width(f32::INFINITY)
                .desired_rows(3),
        );
        let can_send = !self.coordinator.is_running()
            && self.coordinator.state.workspace.is_some()
            && !self.prompt.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            provider_picker(ui, "prompt_provider", &mut self.provider);
            egui::ComboBox::from_id_salt("prompt_access")
                .selected_text(access_label(&self.access))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.access, AccessMode::ReadOnly, "อ่านอย่างเดียว");
                    ui.selectable_value(
                        &mut self.access,
                        AccessMode::WorkspaceWrite,
                        "แก้ไขในโปรเจกต์",
                    );
                });
            let live = self.coordinator.live_enabled();
            let send = if live {
                "ส่งจริง"
            } else {
                "ส่ง"
            };
            let propose = if live {
                "ขอแผนจาก AI"
            } else {
                "เสนอแบ่งงาน"
            };
            let submit_enabled = can_send && self.run_allowed(self.provider, self.access);
            if ui
                .add_enabled(submit_enabled, egui::Button::new(send))
                .clicked()
            {
                let result =
                    self.coordinator
                        .submit(self.provider, self.access, self.prompt.clone());
                if self.report(result) {
                    self.prompt.clear();
                }
            }
            let planning_enabled =
                can_send && self.run_allowed(self.provider, AccessMode::ReadOnly);
            if ui
                .add_enabled(planning_enabled, egui::Button::new(propose))
                .on_hover_text("ส่งให้ผู้วางแผนที่เลือกในโหมดอ่านอย่างเดียว")
                .clicked()
            {
                let result = self
                    .coordinator
                    .propose_plan(self.provider, self.prompt.clone());
                if self.report(result) {
                    self.prompt.clear();
                    self.plan_draft = None;
                    self.clear_handoff();
                    self.view = View::Plan;
                }
            }
        });
        let provider = self.provider;
        if let Some(Readiness::Ready(_)) = self.live_readiness(ui, provider) {
            if !self.coordinator.live_allows(provider, self.access) {
                ui.label(format!(
                    "{} ใช้สิทธิ์ {} ในโหมดจริงไม่ได้ เลือกสิทธิ์อื่นหรือเปลี่ยนผู้รับงาน",
                    provider_label(&provider),
                    access_label(&self.access)
                ));
            }
            if !self.coordinator.live_allows(provider, AccessMode::ReadOnly) {
                ui.label("การเสนอแบ่งงานต้องใช้สิทธิ์อ่านอย่างเดียว เลือกผู้วางแผนคนอื่น");
            }
        }
    }

    fn run_allowed(&self, provider: Provider, access: AccessMode) -> bool {
        !self.coordinator.live_enabled()
            || (matches!(self.coordinator.live_status(provider), Readiness::Ready(_))
                && (provider != Provider::Gpt || self.coordinator.codex_billing_confirmed())
                && self.coordinator.live_allows(provider, access))
    }

    fn live_readiness(&mut self, ui: &mut egui::Ui, provider: Provider) -> Option<Readiness> {
        if !self.coordinator.live_enabled() {
            return None;
        }
        if provider == Provider::Gpt {
            ui.label("ใน ChatGPT เปิด Settings > Usage ปิด Auto reload และปิดการอนุญาตให้ใช้ banked resets หากมีตัวเลือกนี้");
            let mut confirmed = self.coordinator.codex_billing_confirmed();
            let checkbox = egui::Checkbox::new(&mut confirmed, "ยืนยันว่าตรวจการตั้งค่าข้างต้นแล้ว");
            if ui
                .add_enabled(!self.coordinator.is_running(), checkbox)
                .changed()
            {
                let result = self.coordinator.confirm_codex_billing(confirmed);
                self.report(result);
            }
        }
        let status = self.coordinator.live_status(provider);
        ui.horizontal_wrapped(|ui| {
            ui.strong(provider_label(&provider));
            let allowed = !matches!(status, Readiness::Checking) && !self.coordinator.is_running();
            if ui
                .add_enabled(allowed, egui::Button::new("ตรวจบัญชีและโควต้า"))
                .on_hover_text("ตรวจสถานะผ่าน CLI โดยไม่ส่งข้อความให้ AI")
                .clicked()
            {
                let result = self.coordinator.refresh_live_readiness(provider);
                self.report(result);
            }
            match &status {
                Readiness::Unchecked => {
                    ui.label("ตรวจความพร้อมก่อนส่งงานจริง");
                }
                Readiness::Checking => {
                    ui.spinner();
                    ui.label("กำลังตรวจความพร้อม");
                }
                Readiness::Ready(detail) => {
                    ui.strong("พร้อมส่งงานจริง");
                    ui.label(detail);
                }
                Readiness::Blocked(reason) => {
                    ui.colored_label(Color32::from_rgb(200, 113, 54), reason);
                }
            }
        });
        Some(status)
    }

    fn chat(&self, ui: &mut egui::Ui) {
        let workspace = self.coordinator.state.workspace.as_ref();
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let mut has_history = false;
                for run in &self.coordinator.state.runs {
                    if Some(&run.request.workspace) != workspace {
                        continue;
                    }
                    has_history = true;
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(provider_label(&run.request.provider));
                            ui.label(kind_label(&run.request.kind));
                            ui.label(if run.live {
                                "รันจริง"
                            } else {
                                "จำลอง"
                            });
                            ui.label(access_label(&run.request.access));
                            ui.label(match &run.result {
                                Some(result) => status_label(&result.status),
                                None => "กำลังทำงาน",
                            });
                        });
                        ui.add(egui::Label::new(&run.request.prompt).selectable(true));
                        if let Some(handoff) = &run.request.handoff {
                            ui.collapsing("ข้อความที่แนบ", |ui| {
                                ui.add(egui::Label::new(handoff).selectable(true));
                            });
                        }
                        if !run.output.is_empty() {
                            ui.separator();
                            ui.add(egui::Label::new(&run.output).selectable(true));
                        }
                        if let Some(message) = run.result.as_ref().and_then(|r| r.message.as_ref())
                        {
                            ui.label(message);
                        }
                    });
                    ui.add_space(6.0);
                }
                if !has_history {
                    ui.label("เลือกโปรเจกต์และผู้รับงาน แล้วส่งข้อความจากช่องด้านล่าง");
                }
            });
    }

    fn plan(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            if self.plan_draft.is_some() {
                self.edit_plan(ui);
            } else if let Some(plan) = self.coordinator.state.plan.clone() {
                self.review_plan(ui, plan);
            } else if self.coordinator.is_running() {
                ui.label("กำลังรอแผนจากผู้วางแผนที่เลือก");
            } else {
                ui.label("เปิดหน้าแชตแล้วกดเสนอแบ่งงาน เพื่อสร้างแผนสำหรับโปรเจกต์นี้");
            }
        });
    }

    fn edit_plan(&mut self, ui: &mut egui::Ui) {
        ui.heading("แก้ไขแผนงาน");
        let Some(draft) = self.plan_draft.as_mut() else {
            return;
        };
        for task in &mut draft.tasks {
            ui.push_id(&task.id, |ui| {
                ui.group(|ui| {
                    ui.label(format!("รหัสงาน {}", task.id));
                    ui.label("ชื่องาน");
                    ui.text_edit_singleline(&mut task.title);
                    provider_picker(ui, "task_picker", &mut task.provider);
                    ui.label("ขอบเขตไฟล์หรือโฟลเดอร์ (หนึ่งรายการต่อบรรทัด)");
                    edit_list(ui, &mut task.scope);
                    ui.label("รหัสงานที่ต้องเสร็จก่อน (หนึ่งรายการต่อบรรทัด)");
                    edit_list(ui, &mut task.depends_on);
                    ui.label("เกณฑ์เสร็จ");
                    ui.text_edit_multiline(&mut task.done_when);
                });
            });
        }
        let (save, cancel) = ui
            .horizontal(|ui| {
                let save = ui.button("บันทึกแผน").clicked();
                let cancel = ui.button("ยกเลิกการแก้ไข").clicked();
                (save, cancel)
            })
            .inner;
        if save {
            let mut plan = draft.clone();
            for task in &mut plan.tasks {
                normalize_list(&mut task.scope);
                normalize_list(&mut task.depends_on);
            }
            let result = self.coordinator.update_plan(plan);
            if self.report(result) {
                self.plan_draft = None;
                self.clear_handoff();
            }
        } else if cancel {
            self.plan_draft = None;
        }
    }

    fn review_plan(&mut self, ui: &mut egui::Ui, plan: Plan) {
        ui.heading("ตรวจและเริ่มงาน");
        let running = self.coordinator.is_running();
        if ui
            .add_enabled(!running, egui::Button::new("แก้ไขแผน"))
            .clicked()
        {
            self.plan_draft = Some(plan.clone());
        }

        for task in &plan.tasks {
            let waiting: Vec<_> = task
                .depends_on
                .iter()
                .filter(|dependency| !self.task_succeeded(dependency))
                .map(String::as_str)
                .collect();
            let ready = waiting.is_empty();
            let access = self.coordinator.task_access(task.provider);
            ui.push_id(&task.id, |ui| {
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(format!("{} · {}", task.id, task.title));
                    ui.label(format!("ผู้รับงาน {}", provider_label(&task.provider)));
                    ui.label(access_label(&access));
                    ui.label(format!("ขอบเขต {}", task.scope.join(", ")));
                    if !ready {
                        ui.label(format!("รอให้เสร็จ {}", waiting.join(", ")));
                    } else if self.task_succeeded(&task.id) {
                        ui.label("งานนี้เสร็จแล้ว");
                    }
                    ui.label(format!("เสร็จเมื่อ {}", task.done_when));
                    if self.handoff_task.as_deref() == Some(&task.id) {
                        self.live_readiness(ui, task.provider);
                        let allowed = self.run_allowed(task.provider, access);
                        self.handoff(ui, &task.id, ready && allowed);
                    } else if ui
                        .add_enabled(!running && ready, egui::Button::new("ตรวจข้อมูลก่อนเริ่ม"))
                        .clicked()
                    {
                        self.clear_handoff();
                        self.handoff_task = Some(task.id.clone());
                    }
                });
                ui.add_space(6.0);
            });
        }
    }

    fn task_succeeded(&self, task_id: &str) -> bool {
        let state = &self.coordinator.state;
        state.runs.iter().any(|run| {
            Some(&run.request.workspace) == state.workspace.as_ref()
                && run.live == self.coordinator.live_enabled()
                && run.request.id >= state.plan_revision_run_id
                && run.task_id.as_deref() == Some(task_id)
                && run
                    .result
                    .as_ref()
                    .is_some_and(|result| result.status == RunStatus::Succeeded)
        })
    }

    fn handoff(&mut self, ui: &mut egui::Ui, task_id: &str, task_ready: bool) {
        let candidates: Vec<_> = self
            .coordinator
            .state
            .runs
            .iter()
            .filter(|run| {
                Some(&run.request.workspace) == self.coordinator.state.workspace.as_ref()
                    && run.live == self.coordinator.live_enabled()
                    && run
                        .result
                        .as_ref()
                        .is_some_and(|result| result.status == RunStatus::Succeeded)
                    && !run.output.trim().is_empty()
                    && !matches!(run.request.kind, RunKind::Plan)
            })
            .map(|run| {
                (
                    run.request.id,
                    provider_label(&run.request.provider),
                    &run.output,
                )
            })
            .collect();
        let previous = self.handoff_run;
        egui::ComboBox::from_id_salt("handoff_source")
            .selected_text(match self.handoff_run {
                Some(id) => format!("ใช้ผลจากรอบ {id}"),
                None => "ไม่แนบผลจากรอบก่อน".to_owned(),
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.handoff_run, None, "ไม่แนบผลจากรอบก่อน");
                for (id, provider, _) in &candidates {
                    ui.selectable_value(
                        &mut self.handoff_run,
                        Some(*id),
                        format!("รอบ {id} · {provider}"),
                    );
                }
            });
        if previous != self.handoff_run {
            self.handoff_content = candidates
                .iter()
                .find(|(id, _, _)| Some(*id) == self.handoff_run)
                .map(|(_, _, output)| (*output).clone())
                .unwrap_or_default();
        }
        if self.handoff_run.is_some() {
            ui.label("ข้อความที่จะแนบ ตัดต้นหรือท้ายให้เหลือส่วนที่ต้องการได้");
            ui.add(
                egui::TextEdit::multiline(&mut self.handoff_content)
                    .desired_width(f32::INFINITY)
                    .desired_rows(3),
            );
        }
        let valid_handoff = self.handoff_run.is_none()
            || (!self.handoff_content.trim().is_empty()
                && candidates.iter().any(|(id, _, output)| {
                    Some(*id) == self.handoff_run && output.contains(&self.handoff_content)
                }));
        if !valid_handoff {
            ui.label("ข้อความที่แนบต้องเป็นช่วงข้อความต่อเนื่องจากผลที่เลือก");
        }
        let confirm = if self.coordinator.live_enabled() {
            "ยืนยันรันงานจริง"
        } else {
            "ยืนยันเริ่มงาน"
        };
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    task_ready && valid_handoff && !self.coordinator.is_running(),
                    egui::Button::new(confirm),
                )
                .clicked()
            {
                let handoff = self.handoff_run.map(|_| self.handoff_content.clone());
                let result = self.coordinator.start_task(task_id, handoff);
                if self.report(result) {
                    self.clear_handoff();
                    self.view = View::Chat;
                }
            }
            if ui.button("ปิด").clicked() {
                self.clear_handoff();
            }
        });
    }
}

impl eframe::App for DesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.coordinator.poll();
        let checking = [Provider::Gpt, Provider::Antigravity]
            .iter()
            .any(|provider| matches!(self.coordinator.live_status(*provider), Readiness::Checking));
        if self.coordinator.is_running() || checking {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        egui::TopBottomPanel::top("project_header").show(ctx, |ui| self.header(ui));
        if self.view == View::Chat {
            egui::TopBottomPanel::bottom("chat_composer").show(ctx, |ui| self.composer(ui));
        }
        egui::CentralPanel::default().show(ctx, |ui| match self.view {
            View::Chat => self.chat(ui),
            View::Plan => self.plan(ui),
        });
    }
}

fn configure_fonts(ctx: &egui::Context) {
    let Some(windows) = std::env::var_os("WINDIR").map(PathBuf::from) else {
        return;
    };
    let fonts_dir = windows.join("Fonts");
    let Some(data) = ["leelawad.ttf", "tahoma.ttf", "LeelawUI.ttf"]
        .iter()
        .find_map(|font| std::fs::read(fonts_dir.join(font)).ok())
    else {
        return;
    };

    let mut fonts = FontDefinitions::default();
    let name = "windows-thai".to_owned();
    fonts
        .font_data
        .insert(name.clone(), FontData::from_owned(data).into());
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push(name.clone());
    }
    ctx.set_fonts(fonts);
}

fn edit_list(ui: &mut egui::Ui, items: &mut Vec<String>) {
    let mut text = items.join("\n");
    if ui.text_edit_multiline(&mut text).changed() {
        *items = text.split('\n').map(str::to_owned).collect();
    }
}

fn normalize_list(items: &mut Vec<String>) {
    for item in &mut *items {
        *item = item.trim().to_owned();
    }
    items.retain(|item| !item.is_empty());
}

fn provider_picker(ui: &mut egui::Ui, id: &'static str, provider: &mut Provider) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(provider_label(provider))
        .show_ui(ui, |ui| {
            ui.selectable_value(provider, Provider::Gpt, "GPT");
            ui.selectable_value(provider, Provider::Antigravity, "Antigravity");
        });
}

fn provider_label(provider: &Provider) -> &'static str {
    match provider {
        Provider::Gpt => "GPT",
        Provider::Antigravity => "Antigravity",
    }
}

fn access_label(access: &AccessMode) -> &'static str {
    match access {
        AccessMode::ReadOnly => "อ่านอย่างเดียว",
        AccessMode::WorkspaceWrite => "แก้ไขในโปรเจกต์",
    }
}

fn kind_label(kind: &RunKind) -> &'static str {
    match kind {
        RunKind::Chat => "แชต",
        RunKind::Plan => "เสนอแผน",
        RunKind::Task => "งานจากแผน",
    }
}

fn status_label(status: &RunStatus) -> &'static str {
    match status {
        RunStatus::Succeeded => "สำเร็จ",
        RunStatus::Partial => "สำเร็จบางส่วน",
        RunStatus::Failed => "ล้มเหลว",
        RunStatus::Cancelled => "ยกเลิกแล้ว",
        RunStatus::QuotaExceeded => "โควต้าหมด",
        RunStatus::AuthRequired => "ต้องยืนยันบัญชี",
        RunStatus::NetworkError => "เครือข่ายขัดข้อง",
        RunStatus::Interrupted => "งานขาดตอน",
    }
}
