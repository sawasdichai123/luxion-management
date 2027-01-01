use crate::{
    app::Coordinator,
    domain::{AccessMode, Handoff, Plan, Provider, RunKind, RunStatus},
    readiness::Readiness,
};
use eframe::egui::{self, Align, FontData, FontDefinitions, FontFamily, Layout, Margin, RichText};
use std::{collections::HashSet, path::PathBuf, time::Duration};

mod theme;
use theme::{AMBER, BLUE, CANVAS, INPUT, LIME, LINE, MUTED, RAIL, RED, SURFACE};

pub fn app_icon() -> Option<egui::IconData> {
    theme::icon(96)
}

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
    plan_draft: Option<Plan>,
    handoff_task: Option<String>,
    handoff_run: Option<u64>,
    handoff_content: String,
    write_confirmed: bool,
    logo: Option<egui::TextureHandle>,
    show_quota: bool,
    startup_smoke: Option<StartupSmoke>,
}

struct StartupSmoke {
    marker: PathBuf,
    capture_requested: bool,
}

impl DesktopApp {
    pub fn new(
        coordinator: Coordinator,
        cc: &eframe::CreationContext<'_>,
        startup_marker: Option<PathBuf>,
    ) -> Self {
        configure_fonts(&cc.egui_ctx);
        theme::configure(&cc.egui_ctx);
        let logo = app_icon().map(|icon| {
            cc.egui_ctx.load_texture(
                "luxion-logo",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            )
        });
        Self {
            coordinator,
            view: View::Chat,
            provider: Provider::Gpt,
            access: AccessMode::ReadOnly,
            plan_draft: None,
            handoff_task: None,
            handoff_run: None,
            handoff_content: String::new(),
            write_confirmed: false,
            logo,
            show_quota: false,
            startup_smoke: startup_marker.map(|marker| StartupSmoke {
                marker,
                capture_requested: false,
            }),
        }
    }

    fn check_first_frame(&mut self, ctx: &egui::Context) {
        let Some(smoke) = &mut self.startup_smoke else {
            return;
        };
        if !smoke.capture_requested {
            smoke.capture_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(event, egui::Event::Screenshot { viewport_id, image, .. }
                    if *viewport_id == egui::ViewportId::ROOT && !image.pixels.is_empty())
            })
        }) {
            if let Err(error) = std::fs::write(&smoke.marker, "desktop-frame-rendered\n") {
                eprintln!("Could not write desktop smoke result: {error}");
            }
            self.startup_smoke = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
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
        self.write_confirmed = false;
    }

    fn navigation(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), egui::vec2(32.0, 32.0)));
            }
            ui.label(RichText::new("Luxion").size(26.0).strong());
        });
        ui.add_space(24.0);
        for (view, label) in [(View::Chat, "สนทนา"), (View::Plan, "แผนงาน")] {
            let selected = view == self.view;
            let label = RichText::new(label).color(if selected { LIME } else { MUTED });
            let button = egui::Button::new(label)
                .fill(if selected { SURFACE } else { RAIL })
                .stroke(egui::Stroke::NONE)
                .min_size(egui::vec2(ui.available_width(), 36.0));
            if ui.add(button).clicked() {
                self.view = view;
            }
        }
        if ui
            .add(
                egui::Button::new(RichText::new("บัญชีและโควต้า").color(MUTED))
                    .fill(RAIL)
                    .stroke(egui::Stroke::NONE)
                    .min_size(egui::vec2(ui.available_width(), 36.0)),
            )
            .clicked()
        {
            self.show_quota = true;
        }
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.label(
                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .small()
                    .color(MUTED),
            );
            ui.add_space(4.0);
            if ui
                .add_enabled(
                    !self.coordinator.is_running(),
                    egui::Button::new("เลือกโฟลเดอร์")
                        .min_size(egui::vec2(ui.available_width(), 34.0)),
                )
                .clicked()
            {
                self.choose_workspace();
            }
        });
    }

    fn choose_workspace(&mut self) {
        let mut picker = rfd::FileDialog::new();
        if let Some(workspace) = &self.coordinator.state.workspace {
            picker = picker.set_directory(workspace);
        }
        if let Some(workspace) = picker.pick_folder() {
            let previous = self.coordinator.state.workspace.clone();
            let result = self.coordinator.set_workspace(workspace);
            if self.report(result) && previous != self.coordinator.state.workspace {
                self.access = AccessMode::ReadOnly;
                self.plan_draft = None;
                self.clear_handoff();
            }
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let live = self.coordinator.live_enabled();
        let (name, full_path) = workspace_title(self.coordinator.state.workspace.as_deref());
        ui.horizontal_wrapped(|ui| {
            let title = egui::Label::new(RichText::new(&name).size(20.0).strong()).truncate();
            ui.add_sized(
                [ui.available_width().clamp(112.0, 350.0) * 0.75, 32.0],
                title,
            )
            .on_hover_text(full_path.as_deref().unwrap_or(name.as_str()));
            if live {
                theme::tag(ui, "โหมดจริง · ใช้โควต้า", RED);
            } else {
                theme::tag(ui, "โหมดจำลอง", BLUE);
            }
            let label = if live {
                "กลับโหมดจำลอง"
            } else {
                "เปิดโหมดจริง"
            };
            if ui
                .add_enabled(!self.coordinator.is_running(), egui::Button::new(label))
                .clicked()
            {
                let result = self.coordinator.set_live_enabled(!live);
                if self.report(result) {
                    self.access = AccessMode::ReadOnly;
                    self.plan_draft = None;
                    self.clear_handoff();
                }
            }
            if self.coordinator.is_running() {
                ui.spinner();
                if ui.button(RichText::new("ยกเลิกงาน").color(RED)).clicked() {
                    self.coordinator.cancel();
                }
            }
        });
        if let Some(message) = &self.coordinator.notice {
            ui.colored_label(AMBER, message);
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let has_workspace = self.coordinator.state.workspace.is_some();
        let mut prompt = self.coordinator.prompt().to_owned();
        let response = ui.add_enabled(
            has_workspace,
            egui::TextEdit::multiline(&mut prompt)
                .id_salt((
                    &self.coordinator.state.workspace,
                    self.coordinator.live_enabled(),
                ))
                .hint_text("พิมพ์ข้อความหรืออธิบายงานที่ต้องการแบ่ง")
                .desired_width(f32::INFINITY)
                .desired_rows(3),
        );
        if response.changed() {
            self.coordinator.set_prompt(prompt);
            ui.ctx().request_repaint();
        }
        let can_send = !self.coordinator.is_running()
            && has_workspace
            && !self.coordinator.prompt().trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            provider_picker(ui, "prompt_provider", &mut self.provider);
            access_picker(ui, "prompt_access", &mut self.access);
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
                .add_enabled(submit_enabled, theme::primary(send, submit_enabled))
                .clicked()
            {
                let result = self.coordinator.submit(
                    self.provider,
                    self.access,
                    self.coordinator.prompt().to_owned(),
                );
                if self.report(result) {
                    self.coordinator.set_prompt(String::new());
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
                    .propose_plan(self.provider, self.coordinator.prompt().to_owned());
                if self.report(result) {
                    self.coordinator.set_prompt(String::new());
                    self.plan_draft = None;
                    self.clear_handoff();
                    if !wide_layout(ui.ctx()) {
                        self.view = View::Plan;
                    }
                }
            }
        });
        if self.coordinator.live_enabled() {
            ui.horizontal_wrapped(|ui| {
                match self.coordinator.live_status(self.provider) {
                    Readiness::Ready(_) if self.run_allowed(self.provider, self.access) => {
                        theme::tag(ui, "พร้อมส่งงานจริง", LIME);
                    }
                    Readiness::Ready(_) => {
                        ui.colored_label(AMBER, "เปลี่ยนสิทธิ์หรือผู้รับงานก่อนส่ง");
                    }
                    Readiness::Checking => {
                        ui.spinner();
                        ui.label("กำลังตรวจบัญชี");
                    }
                    Readiness::Blocked(reason) => {
                        ui.colored_label(AMBER, reason);
                    }
                    Readiness::Unchecked => {
                        ui.label(RichText::new("ตรวจบัญชีและโควต้าก่อนส่ง").small().color(MUTED));
                    }
                }
                if ui.button("บัญชีและโควต้า").clicked() {
                    self.show_quota = true;
                }
            });
        }
    }

    fn quota_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.show_quota;
        egui::Window::new("บัญชีและโควต้า")
            .open(&mut open)
            .collapsible(false)
            .default_width(425.0)
            .show(ctx, |ui| {
                if self.coordinator.live_enabled() {
                    provider_picker(ui, "quota_provider", &mut self.provider);
                    self.live_readiness(ui, self.provider);
                } else {
                    ui.label("เปิดโหมดจริงจากแถบด้านบนเพื่อตรวจบัญชีที่เชื่อมไว้");
                }
            });
        self.show_quota = open;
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
                    ui.colored_label(AMBER, reason);
                }
            }
        });
        Some(status)
    }

    fn chat(&self, ui: &mut egui::Ui) {
        let workspace = self.coordinator.state.workspace.as_ref();
        ui.heading("สนทนา");
        ui.add_space(7.0);
        egui::ScrollArea::vertical()
            .id_salt("conversation_scroll")
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let mut has_history = false;
                for run in &self.coordinator.state.runs {
                    if Some(&run.request.workspace) != workspace {
                        continue;
                    }
                    has_history = true;
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() * 0.14).min(90.0));
                        theme::card(INPUT).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("คุณ").small().strong().color(MUTED));
                            ui.add(
                                egui::Label::new(&run.request.prompt)
                                    .wrap()
                                    .selectable(true),
                            );
                            if let Some(handoff) = &run.request.handoff {
                                ui.collapsing("ข้อความที่แนบ", |ui| {
                                    ui.add(egui::Label::new(handoff).wrap().selectable(true));
                                });
                            }
                        });
                    });
                    theme::card(SURFACE).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let provider = run.request.provider;
                        let accent = if provider == Provider::Gpt {
                            LIME
                        } else {
                            BLUE
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(provider_label(&provider))
                                    .strong()
                                    .color(accent),
                            );
                            theme::tag(ui, kind_label(&run.request.kind), MUTED);
                            theme::tag(
                                ui,
                                if run.live {
                                    "รันจริง"
                                } else {
                                    "จำลอง"
                                },
                                if run.live { RED } else { BLUE },
                            );
                            ui.label(
                                RichText::new(access_label(&run.request.access))
                                    .small()
                                    .color(MUTED),
                            );
                            let (status, color) =
                                match run.result.as_ref().map(|result| result.status) {
                                    Some(RunStatus::Succeeded) => ("สำเร็จ", LIME),
                                    Some(status) => (status_label(&status), AMBER),
                                    None => ("กำลังทำงาน", BLUE),
                                };
                            theme::tag(ui, status, color);
                        });
                        if !run.output.is_empty() {
                            ui.add_space(3.0);
                            if run.request.kind == RunKind::Plan
                                && run
                                    .result
                                    .as_ref()
                                    .is_some_and(|result| result.status == RunStatus::Succeeded)
                            {
                                ui.collapsing(
                                    "ผลลัพธ์การเสนอแผน",
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(&run.output).wrap().selectable(true),
                                        );
                                    },
                                );
                            } else {
                                ui.add(egui::Label::new(&run.output).wrap().selectable(true));
                            }
                        }
                        if let Some(message) = run.result.as_ref().and_then(|r| r.message.as_ref())
                        {
                            ui.colored_label(AMBER, message);
                        }
                    });
                    ui.add_space(12.0);
                }
                if !has_history {
                    theme::card(SURFACE).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("เริ่มสนทนา").size(21.0).strong());
                        if workspace.is_some() {
                            ui.label(
                                RichText::new("เลือก GPT หรือ Antigravity แล้วพิมพ์งานที่ต้องการด้านล่าง")
                                    .color(MUTED),
                            );
                        } else {
                            ui.label(
                                RichText::new("เลือกโฟลเดอร์โปรเจกต์จากแถบซ้ายเพื่อเริ่มงาน").color(MUTED),
                            );
                        }
                    });
                }
            });
    }

    fn plan(&mut self, ui: &mut egui::Ui) {
        let completed: HashSet<String> = self
            .coordinator
            .effective_task_runs()
            .into_keys()
            .map(str::to_owned)
            .collect();
        ui.horizontal_wrapped(|ui| {
            ui.heading("แผนงาน");
            if let Some(plan) = &self.coordinator.state.plan {
                let done = plan
                    .tasks
                    .iter()
                    .filter(|task| completed.contains(&task.id))
                    .count();
                theme::tag(ui, &format!("{done}/{} เสร็จ", plan.tasks.len()), LIME);
            }
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .id_salt("plan_scroll")
            .show(ui, |ui| {
                if self.plan_draft.is_some() {
                    self.edit_plan(ui);
                } else if let Some(plan) = self.coordinator.state.plan.clone() {
                    self.review_plan(ui, plan, &completed);
                } else {
                    theme::card(SURFACE).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.coordinator.is_running() {
                            ui.label("กำลังประมวลผลงาน");
                        } else {
                            ui.strong("ยังไม่มีแผนงาน");
                            ui.label(
                                RichText::new("พิมพ์โจทย์ในหน้าสนทนาแล้วกดเสนอแบ่งงาน").color(MUTED),
                            );
                        }
                    });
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
                theme::card(SURFACE).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    theme::tag(ui, &task.id, MUTED);
                    ui.label("ชื่องาน");
                    ui.text_edit_singleline(&mut task.title);
                    provider_picker(ui, "task_picker", &mut task.provider);
                    access_picker(ui, "task_access", &mut task.access);
                    ui.label("ขอบเขตไฟล์หรือโฟลเดอร์ (หนึ่งรายการต่อบรรทัด)");
                    edit_list(ui, &mut task.scope);
                    ui.label("รหัสงานที่ต้องเสร็จก่อน (หนึ่งรายการต่อบรรทัด)");
                    edit_list(ui, &mut task.depends_on);
                    ui.label("เกณฑ์เสร็จ");
                    ui.text_edit_multiline(&mut task.done_when);
                });
            });
        }
        let can_save = !self.coordinator.is_running();
        let (save, cancel) = ui
            .horizontal(|ui| {
                let save = ui
                    .add_enabled(can_save, theme::primary("บันทึกแผน", can_save))
                    .clicked();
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

    fn review_plan(&mut self, ui: &mut egui::Ui, plan: Plan, completed: &HashSet<String>) {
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
                .filter(|dependency| !completed.contains(dependency.as_str()))
                .map(String::as_str)
                .collect();
            let ready = waiting.is_empty();
            let access = task.access;
            ui.push_id(&task.id, |ui| {
                theme::card(SURFACE).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let color = if task.provider == Provider::Gpt {
                            LIME
                        } else {
                            BLUE
                        };
                        theme::tag(ui, provider_label(&task.provider), color);
                        if !ready {
                            theme::tag(ui, "รอขั้นก่อนหน้า", AMBER);
                        } else if completed.contains(&task.id) {
                            theme::tag(ui, "เสร็จแล้ว", LIME);
                        } else {
                            theme::tag(ui, "พร้อมเริ่ม", BLUE);
                        }
                    });
                    ui.label(RichText::new(&task.title).size(17.0).strong());
                    ui.label(RichText::new(access_label(&access)).small().color(MUTED));
                    ui.label(
                        RichText::new(format!("ไฟล์ที่ระบุในคำสั่ง · {}", task.scope.join(", ")))
                            .small()
                            .color(MUTED),
                    );
                    if !ready {
                        ui.label(
                            RichText::new(format!("ต้องทำก่อน · {}", waiting.join(", ")))
                                .small()
                                .color(AMBER),
                        );
                    }
                    ui.label(format!("เสร็จเมื่อ {}", task.done_when));
                    if self.handoff_task.as_deref() == Some(&task.id) {
                        if self.coordinator.live_enabled()
                            && !crate::providers::live_access_supported(task.provider, access)
                        {
                            ui.colored_label(AMBER, "ผู้รับงานนี้ไม่รองรับสิทธิ์ที่เลือกในโหมดจริง กรุณาแก้แผน");
                        } else {
                            self.live_readiness(ui, task.provider);
                        }
                        let allowed = self.run_allowed(task.provider, access);
                        self.handoff(ui, &task.id, access, ready && allowed);
                    } else if ui
                        .add_enabled(!running && ready, egui::Button::new("ตรวจข้อมูลก่อนเริ่ม"))
                        .clicked()
                    {
                        self.clear_handoff();
                        self.handoff_task = Some(task.id.clone());
                    }
                });
                ui.add_space(8.0);
            });
        }
    }

    fn handoff(&mut self, ui: &mut egui::Ui, task_id: &str, access: AccessMode, task_ready: bool) {
        let candidates: Vec<_> = self
            .coordinator
            .handoff_sources()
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
        if access == AccessMode::WorkspaceWrite {
            ui.checkbox(
                &mut self.write_confirmed,
                "อนุญาตให้รอบนี้แก้ไขไฟล์ได้ทั้งโฟลเดอร์โปรเจกต์",
            );
        }
        let confirm = if self.coordinator.live_enabled() {
            "ยืนยันรันงานจริง"
        } else {
            "ยืนยันเริ่มงาน"
        };
        ui.horizontal(|ui| {
            let enabled = task_ready
                && valid_handoff
                && (access == AccessMode::ReadOnly || self.write_confirmed)
                && !self.coordinator.is_running();
            if ui
                .add_enabled(enabled, theme::primary(confirm, enabled))
                .clicked()
            {
                let handoff = self.handoff_run.map(|run_id| Handoff {
                    run_id,
                    text: self.handoff_content.clone(),
                });
                self.write_confirmed = false;
                let result = self.coordinator.start_task(task_id, access, handoff);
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
        } else if let Some(delay) = [
            self.coordinator.next_flush_in(),
            self.coordinator.next_readiness_expiry(),
        ]
        .into_iter()
        .flatten()
        .min()
        {
            ctx.request_repaint_after(delay);
        }

        let wide = wide_layout(ctx);
        egui::SidePanel::left("luxion_navigation")
            .resizable(false)
            .exact_width(if wide { 174.0 } else { 142.0 })
            .frame(theme::panel(RAIL, Margin::symmetric(12, 16)))
            .show(ctx, |ui| self.navigation(ui));
        egui::TopBottomPanel::top("project_header")
            .frame(
                theme::panel(RAIL, Margin::symmetric(16, 10))
                    .stroke(egui::Stroke::new(1.0_f32, LINE)),
            )
            .show(ctx, |ui| self.header(ui));
        if self.view == View::Chat {
            if wide {
                let width = (ctx.screen_rect().width() * 0.29).clamp(300.0, 460.0);
                egui::SidePanel::right("plan_inspector")
                    .resizable(false)
                    .exact_width(width)
                    .frame(theme::panel(RAIL, Margin::symmetric(14, 16)))
                    .show(ctx, |ui| self.plan(ui));
            }
            egui::TopBottomPanel::bottom("chat_composer")
                .frame(
                    theme::panel(RAIL, Margin::symmetric(20, 12))
                        .stroke(egui::Stroke::new(1.0_f32, LINE)),
                )
                .show(ctx, |ui| self.composer(ui));
        }
        egui::CentralPanel::default()
            .frame(theme::panel(CANVAS, Margin::symmetric(20, 16)))
            .show(ctx, |ui| match self.view {
                View::Chat => self.chat(ui),
                View::Plan => self.plan(ui),
            });
        if self.show_quota {
            self.quota_dialog(ctx);
        }
        self.check_first_frame(ctx);
    }
}

fn workspace_title(path: Option<&std::path::Path>) -> (String, Option<String>) {
    let Some(path) = path else {
        return ("ยังไม่ได้เลือกโปรเจกต์".to_owned(), None);
    };
    let full_path = path.display().to_string();
    let title = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| full_path.clone());
    (title, Some(full_path))
}

fn wide_layout(ctx: &egui::Context) -> bool {
    ctx.screen_rect().width() >= 1050.0
}

fn windows_fonts_dir(
    windir: Option<std::ffi::OsString>,
    system_root: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    windir
        .filter(|value| !value.is_empty())
        .or_else(|| system_root.filter(|value| !value.is_empty()))
        .map(|root| PathBuf::from(root).join("Fonts"))
}

fn configure_fonts(ctx: &egui::Context) {
    let Some(fonts_dir) =
        windows_fonts_dir(std::env::var_os("WINDIR"), std::env::var_os("SystemRoot"))
    else {
        return;
    };
    let Some(data) = ["LeelawUI.ttf", "leelawad.ttf", "tahoma.ttf"]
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
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, name.clone());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push(name);
    if let Ok(segoe) = std::fs::read(fonts_dir.join("segoeui.ttf")) {
        let name = "windows-ui".to_owned();
        fonts
            .font_data
            .insert(name.clone(), FontData::from_owned(segoe).into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, name);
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

fn access_picker(ui: &mut egui::Ui, id: &'static str, access: &mut AccessMode) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(access_label(access))
        .show_ui(ui, |ui| {
            for option in [AccessMode::ReadOnly, AccessMode::WorkspaceWrite] {
                ui.selectable_value(access, option, access_label(&option));
            }
        });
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn font_directory_prefers_windir_and_falls_back_to_system_root() {
        assert_eq!(
            windows_fonts_dir(
                Some(OsString::from(r"C:\CustomWin")),
                Some(OsString::from(r"C:\Windows")),
            ),
            Some(PathBuf::from(r"C:\CustomWin").join("Fonts"))
        );
        assert_eq!(
            windows_fonts_dir(None, Some(OsString::from(r"C:\Windows"))),
            Some(PathBuf::from(r"C:\Windows").join("Fonts"))
        );
        assert_eq!(
            windows_fonts_dir(Some(OsString::new()), Some(OsString::from(r"C:\Windows"))),
            Some(PathBuf::from(r"C:\Windows").join("Fonts"))
        );
        assert_eq!(windows_fonts_dir(None, Some(OsString::new())), None);
        assert_eq!(windows_fonts_dir(None, None), None);
    }

    #[test]
    fn workspace_title_falls_back_to_full_path_for_drive_roots() {
        assert_eq!(
            workspace_title(None),
            ("ยังไม่ได้เลือกโปรเจกต์".to_owned(), None)
        );
        let root = std::path::Path::new(r"\\?\C:\");
        let (title, full) = workspace_title(Some(root));
        assert_eq!(title, full.clone().unwrap());
        assert_eq!(title, r"\\?\C:\");

        let nested = std::path::Path::new("project-folder");
        let (title, full) = workspace_title(Some(nested));
        assert_eq!(title, "project-folder");
        assert_eq!(full.as_deref(), Some("project-folder"));
    }
}
