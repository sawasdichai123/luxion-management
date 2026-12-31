use eframe::egui::{
    self, Button, Color32, FontId, Frame, Margin, RichText, Stroke, TextStyle, Visuals,
};

pub const CANVAS: Color32 = Color32::from_rgb(11, 13, 16);
pub const RAIL: Color32 = Color32::from_rgb(17, 20, 25);
pub const SURFACE: Color32 = Color32::from_rgb(22, 26, 32);
pub const INPUT: Color32 = Color32::from_rgb(28, 33, 41);
pub const LINE: Color32 = Color32::from_rgb(38, 44, 54);
pub const TEXT: Color32 = Color32::from_rgb(237, 241, 245);
pub const MUTED: Color32 = Color32::from_rgb(148, 157, 168);
pub const LIME: Color32 = Color32::from_rgb(216, 248, 113);
pub const BLUE: Color32 = Color32::from_rgb(127, 188, 255);
pub const RED: Color32 = Color32::from_rgb(255, 130, 135);
pub const AMBER: Color32 = Color32::from_rgb(246, 194, 120);

const LOGO: &[u8] = include_bytes!("../../assets/luxion-logo.png");

pub fn icon(size: u32) -> Option<egui::IconData> {
    let image = image::load_from_memory_with_format(LOGO, image::ImageFormat::Png).ok()?;
    let rgba = image
        .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width: size,
        height: size,
    })
}

pub fn configure(ctx: &egui::Context) {
    let mut style = egui::Style {
        visuals: Visuals::dark(),
        ..Default::default()
    };
    style.visuals.window_fill = RAIL;
    style.visuals.panel_fill = CANVAS;
    style.visuals.faint_bg_color = SURFACE;
    style.visuals.extreme_bg_color = CANVAS;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.warn_fg_color = AMBER;
    style.visuals.error_fg_color = RED;
    style.visuals.hyperlink_color = BLUE;
    style.visuals.selection.bg_fill = Color32::from_rgb(52, 69, 31);
    style.visuals.selection.stroke = Stroke::new(1.0_f32, LIME);

    let widgets = &mut style.visuals.widgets;
    for widget in [
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
    ] {
        widget.corner_radius = 7.into();
        widget.bg_stroke = Stroke::new(1.0_f32, LINE);
        widget.fg_stroke = Stroke::new(1.0_f32, TEXT);
        widget.expansion = 0.0;
    }
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
    widgets.inactive.bg_fill = INPUT;
    widgets.inactive.weak_bg_fill = INPUT;
    widgets.hovered.bg_fill = Color32::from_rgb(36, 43, 53);
    widgets.hovered.weak_bg_fill = widgets.hovered.bg_fill;
    widgets.active.bg_fill = Color32::from_rgb(47, 56, 68);
    widgets.active.weak_bg_fill = widgets.active.bg_fill;

    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(27.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(15.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(11.0, 6.0);
    style.spacing.interact_size.y = 29.0;
    ctx.set_style(style);
}

pub fn panel(fill: Color32, margin: Margin) -> Frame {
    Frame::new().fill(fill).inner_margin(margin)
}

pub fn card(fill: Color32) -> Frame {
    panel(fill, Margin::same(12))
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
}

pub fn tag(ui: &mut egui::Ui, text: &str, color: Color32) {
    panel(SURFACE, Margin::symmetric(8, 3))
        .corner_radius(5)
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(color))
        });
}

pub fn primary(text: &str, enabled: bool) -> Button<'_> {
    let (fill, text_color) = if enabled {
        (LIME, CANVAS)
    } else {
        (INPUT, MUTED)
    };
    Button::new(RichText::new(text).strong().color(text_color)).fill(fill)
}
