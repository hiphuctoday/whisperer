//! Colours, fonts and small shared pieces of the interface.

use std::{fs, path::Path, sync::Arc};

use eframe::egui::{
    self, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, IconData,
    Margin, RichText, Stroke, TextStyle, Theme, Ui, vec2,
};

pub const BACKGROUND: Color32 = Color32::from_rgb(17, 18, 22);
pub const PANEL: Color32 = Color32::from_rgb(25, 27, 33);
pub const CARD: Color32 = Color32::from_rgb(33, 36, 44);
pub const RAISED: Color32 = Color32::from_rgb(45, 49, 60);
pub const BORDER: Color32 = Color32::from_rgb(54, 58, 70);
pub const TEXT: Color32 = Color32::from_rgb(237, 239, 244);
pub const MUTED: Color32 = Color32::from_rgb(157, 163, 178);
/// Marks what is live: playing sounds, levels, and the main button.
pub const ACCENT: Color32 = Color32::from_rgb(190, 242, 80);
pub const ON_ACCENT: Color32 = Color32::from_rgb(20, 26, 6);
pub const WARNING: Color32 = Color32::from_rgb(255, 184, 92);
pub const DANGER: Color32 = Color32::from_rgb(255, 118, 118);

/// Characters in the icon font that comes with Windows.
pub mod icon {
    pub const PLAY: &str = "\u{F5B0}";
    pub const STOP: &str = "\u{EE95}";
    pub const ADD: &str = "\u{E710}";
    pub const MORE: &str = "\u{E712}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const CLOSE: &str = "\u{E711}";
    pub const DELETE: &str = "\u{E74D}";
    pub const UPDATE: &str = "\u{E896}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const MICROPHONE: &str = "\u{E720}";
    pub const MICROPHONE_OFF: &str = "\u{F781}";
    pub const SPEAKER: &str = "\u{E767}";
    pub const HEADPHONES: &str = "\u{E7F6}";
    pub const MUSIC: &str = "\u{E8D6}";
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

pub fn icon_text(icon: &str, size: f32) -> RichText {
    RichText::new(icon).font(icons(size))
}

pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let builtin = fonts.families[&FontFamily::Proportional].clone();
    let fonts_dir = std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into());
    let fonts_dir = Path::new(&fonts_dir).join("Fonts");
    // The first file that exists is used. Without any, egui's own font is.
    for (family, files) in [
        (FontFamily::Proportional, ["segoeui.ttf"].as_slice()),
        (FontFamily::Name("bold".into()), &["seguisb.ttf", "segoeuib.ttf"]),
        (FontFamily::Name("icons".into()), &["SegoeIcons.ttf", "segmdl2.ttf"]),
    ] {
        let mut names = builtin.clone();
        if let Some((file, data)) =
            files.iter().find_map(|file| Some((*file, fs::read(fonts_dir.join(file)).ok()?)))
        {
            fonts.font_data.insert(file.into(), Arc::new(FontData::from_owned(data)));
            names.insert(0, file.into());
        }
        fonts.families.insert(family, names);
    }
    ctx.set_fonts(fonts);

    ctx.set_theme(Theme::Dark);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, bold(20.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 7.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.menu_margin = Margin::same(14);
        style.spacing.combo_height = 320.0;

        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = PANEL;
        visuals.window_stroke = Stroke::new(1.0, BORDER);
        visuals.window_corner_radius = CornerRadius::same(14);
        visuals.menu_corner_radius = CornerRadius::same(12);
        visuals.extreme_bg_color = BACKGROUND;
        visuals.weak_text_color = Some(MUTED);
        visuals.hyperlink_color = ACCENT;
        visuals.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        let widgets = &mut visuals.widgets;
        for (widget, fill, stroke, text) in [
            (&mut widgets.noninteractive, PANEL, BORDER, TEXT),
            (&mut widgets.inactive, RAISED, Color32::TRANSPARENT, TEXT),
            (&mut widgets.hovered, BORDER, MUTED, Color32::WHITE),
            (&mut widgets.active, BORDER, ACCENT, Color32::WHITE),
            (&mut widgets.open, BORDER, Color32::TRANSPARENT, Color32::WHITE),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, stroke);
            widget.fg_stroke = Stroke::new(1.0, text);
            widget.corner_radius = CornerRadius::same(8);
            widget.expansion = 0.0;
        }
    });
}

/// A volume slider across the full width available. `max` 1.0 is 100%.
pub fn volume_slider(ui: &mut Ui, volume: &mut f32, max: f32) -> egui::Response {
    ui.scope(|ui| {
        ui.spacing_mut().slider_width = ui.available_width();
        ui.spacing_mut().slider_rail_height = 5.0;
        ui.spacing_mut().interact_size.y = 20.0;
        ui.visuals_mut().selection.bg_fill = MUTED;
        ui.visuals_mut().widgets.inactive.bg_fill = RAISED;
        ui.visuals_mut().widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        ui.add(egui::Slider::new(volume, 0.0..=max).show_value(false).trailing_fill(true))
    })
    .inner
}

/// The window icon: three bars of a sound wave.
pub fn window_icon() -> IconData {
    const SIZE: usize = 64;
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        for x in 0..SIZE {
            // Distance outside a square with rounded corners.
            let outside = |v: usize| (v as f32 + 0.5 - 32.0).abs() - 18.0;
            let corner = outside(x).max(0.0).hypot(outside(y).max(0.0));
            let height = [(15, 9.0), (28, 20.0), (41, 13.0)]
                .iter()
                .find(|(left, _)| (*left..left + 8).contains(&x))
                .map_or(0.0, |(_, height)| *height);
            let bar = (y as f32 + 0.5 - 32.0).abs() < height;
            let color = if bar { ON_ACCENT } else { ACCENT };
            let alpha = ((14.0 - corner).clamp(0.0, 1.0) * 255.0) as u8;
            rgba.extend([color.r(), color.g(), color.b(), alpha]);
        }
    }
    IconData { rgba, width: SIZE as u32, height: SIZE as u32 }
}
