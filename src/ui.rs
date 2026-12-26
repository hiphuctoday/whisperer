//! The window.

use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use eframe::egui::{
    self, Align, Align2, Button, CentralPanel, Color32, ComboBox, Frame, Id, Key, Layout, Margin,
    Modal, Panel, Popup, PopupCloseBehavior, Rect, RichText, Role, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui, WidgetInfo, pos2, vec2,
};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState, hotkey::HotKey};

use crate::{
    audio::engine::{self, Choices, DeviceInfo, Engine, Slot},
    cable::{self, Progress},
    config::{self, Config, Selection, Sound, SoundId},
    controller::{Action, Controller},
    hotkeys::{self, Capture, Captured, Hotkeys},
    library::{EXTENSIONS, Job, Loader, Outcome},
    theme::{
        self, ACCENT, BACKGROUND, BORDER, CARD, DANGER, MUTED, ON_ACCENT, PANEL, RAISED, TEXT,
        WARNING, icon, icon_text, volume_slider,
    },
    update::{self, Update},
};

/// Pads grow from this width to fill the row.
const PAD_WIDTH: f32 = 184.0;
const PAD_HEIGHT: f32 = 104.0;
const GAP: f32 = 12.0;
const UPDATE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const SAVE_DELAY: Duration = Duration::from_millis(500);

pub struct App {
    data_dir: PathBuf,
    config: Config,
    unsaved_since: Option<Instant>,
    controller: Arc<Controller>,
    engine: Engine,
    loader: Loader,
    outcomes: mpsc::Receiver<Outcome>,
    picked: (mpsc::Sender<Vec<PathBuf>>, mpsc::Receiver<Vec<PathBuf>>),
    importing: usize,
    next_id: SoundId,
    hotkeys: Hotkeys,
    hotkey_problems: HashMap<u32, String>,
    settings_open: bool,
    cable_dialog: bool,
    /// Whether the driver was there at startup or after installing it.
    cable_installed: bool,
    cable_progress: Arc<Mutex<Option<Progress>>>,
    update: Arc<Mutex<update::State>>,
    update_checked: Option<Instant>,
    capture: Option<CaptureDialog>,
    /// When the last capture ended, so its last key press is ignored too.
    captured_at: Option<Instant>,
    load_errors: HashMap<SoundId, String>,
    confirm_remove: Option<SoundId>,
    messages: Vec<String>,
}

struct CaptureDialog {
    action: Action,
    capture: Capture,
    error: Option<String>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        data_dir: PathBuf,
        config: Config,
        warning: Option<String>,
    ) -> Result<Self> {
        let controller = Arc::new(Controller::default());
        let ctx = cc.egui_ctx.clone();
        theme::install(&ctx);

        // Called by Windows directly, so hotkeys work even while minimized.
        let (hotkey_controller, hotkey_ctx) = (controller.clone(), ctx.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                hotkey_controller.on_hotkey(event.id);
                hotkey_ctx.request_repaint();
            }
        }));

        let (sender, outcomes) = mpsc::channel();
        let clip_controller = controller.clone();
        let loader = Loader::new(
            move |id, clip| clip_controller.set_clip(id, clip),
            move |outcome| {
                let _ = sender.send(outcome);
                ctx.request_repaint();
            },
        );
        for sound in &config.sounds {
            controller.set_volume(sound.id, sound.volume);
            let path = config::sounds_dir(&data_dir).join(&sound.file);
            loader.submit(Job::Load { id: sound.id, path });
        }

        let mut app = Self {
            engine: Engine::start(controller.clone(), choices(&config)),
            next_id: config.new_sound_id(),
            data_dir,
            config,
            unsaved_since: None,
            controller,
            loader,
            outcomes,
            picked: mpsc::channel(),
            importing: 0,
            hotkeys: Hotkeys::new()?,
            hotkey_problems: HashMap::new(),
            settings_open: false,
            cable_dialog: false,
            cable_installed: cable::is_driver_installed(),
            cable_progress: Arc::default(),
            update: Arc::default(),
            update_checked: None,
            capture: None,
            captured_at: None,
            load_errors: HashMap::new(),
            confirm_remove: None,
            messages: warning.into_iter().collect(),
        };
        update::clean_up(&app.data_dir);
        app.apply_volumes();
        app.apply_hotkeys();
        Ok(app)
    }

    fn changed(&mut self) {
        self.unsaved_since.get_or_insert_with(Instant::now);
    }

    fn save(&mut self) {
        self.unsaved_since = None;
        if let Err(e) = self.config.save(&self.data_dir) {
            self.messages.push(format!("Could not save settings: {e:#}"));
        }
    }

    fn apply_volumes(&self) {
        let levels = &self.controller.levels;
        levels.sounds.set(self.config.sound_volume);
        levels.monitor.set(self.config.monitor_volume);
        levels.mic.set(self.config.mic_volume);
        levels.mic_muted.store(self.config.mic_muted, Relaxed);
    }

    fn assigned_hotkeys(&self) -> impl Iterator<Item = (HotKey, Action)> {
        let sounds = self.config.sounds.iter();
        sounds
            .filter_map(|s| Some((s.hotkey?, Action::Toggle(s.id))))
            .chain(self.config.stop_all.map(|hotkey| (hotkey, Action::StopAll)))
    }

    fn apply_hotkeys(&mut self) {
        let wanted: Vec<_> = self.assigned_hotkeys().collect();
        self.hotkey_problems = self.hotkeys.set(wanted, &self.controller);
    }

    fn assign_hotkey(&mut self, action: Action, hotkey: Option<HotKey>) {
        match action {
            Action::StopAll => self.config.stop_all = hotkey,
            Action::Toggle(id) => {
                if let Some(sound) = self.config.sounds.iter_mut().find(|s| s.id == id) {
                    sound.hotkey = hotkey;
                }
            }
        }
        self.changed();
    }

    fn action_name(&self, action: Action) -> String {
        match action {
            Action::StopAll => "Stop all".into(),
            Action::Toggle(id) => {
                let sound = self.config.sounds.iter().find(|s| s.id == id);
                sound.map(|s| s.name.clone()).unwrap_or_default()
            }
        }
    }

    fn import(&mut self, paths: Vec<PathBuf>) {
        for source in paths {
            let id = self.next_id;
            self.next_id += 1;
            self.importing += 1;
            let into = config::sounds_dir(&self.data_dir);
            self.loader.submit(Job::Import { id, source, into });
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(paths) = self.picked.1.try_recv() {
            self.import(paths);
        }
        let dropped = ctx
            .input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect::<Vec<_>>());
        self.import(dropped);

        while let Ok(outcome) = self.outcomes.try_recv() {
            match outcome {
                Outcome::Loaded => {}
                Outcome::Imported { id, name, file } => {
                    self.importing -= 1;
                    self.controller.set_volume(id, 1.0);
                    self.config.sounds.push(Sound { id, name, file, volume: 1.0, hotkey: None });
                    self.changed();
                }
                Outcome::Failed { id, name, error } => {
                    if self.config.sounds.iter().any(|s| s.id == id) {
                        self.load_errors.insert(id, error);
                    } else {
                        self.importing -= 1;
                        self.messages.push(format!("Could not add \"{name}\": {error}"));
                    }
                }
            }
        }
    }

    fn header(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let status = self.engine.status();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.heading("Soundboard");
                let (color, text) = match &status.output {
                    Slot::Open(name) => (ACCENT, format!("Live on {name}")),
                    Slot::Off => (MUTED, "Not sending to friends".into()),
                    Slot::Problem(_) if !status.scanned => (MUTED, "Starting…".into()),
                    Slot::Problem(_) => (WARNING, "Friends can't hear you".into()),
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = 18.0;
                    let (dot, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, color);
                    ui.label(RichText::new(text).small().color(MUTED));
                });
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let settings = ui.add(Button::new(icon_text(icon::SETTINGS, 16.0)));
                if named(settings, "Settings").clicked() {
                    self.settings_open = true;
                }
                self.add_button(ui, frame);
                let playing =
                    self.config.sounds.iter().any(|s| self.controller.progress(s.id).is_some());
                let stop = ui.add_enabled(playing, icon_button(icon::STOP, "Stop all"));
                let hint = match self.config.stop_all {
                    Some(hotkey) => format!("Hotkey: {}", hotkeys::describe(&hotkey)),
                    None => "You can give this a hotkey in the settings".into(),
                };
                if stop.on_hover_text(&hint).on_disabled_hover_text(hint).clicked() {
                    self.controller.perform(Action::StopAll);
                }
                if self.importing > 0 {
                    ui.label(RichText::new(format!("Adding {}…", self.importing)).color(MUTED));
                    ui.spinner();
                }
            });
        });
    }

    fn add_button(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let clicked = accent(ui, |ui| ui.add(icon_button(icon::ADD, "Add sounds")))
            .on_hover_text("Or drop files anywhere on this window")
            .clicked();
        if !clicked {
            return;
        }
        let sender = self.picked.0.clone();
        let ctx = ui.ctx().clone();
        let dialog = rfd::FileDialog::new()
            .set_title("Add sounds")
            .add_filter("Audio", EXTENSIONS)
            .set_parent(frame);
        // On its own thread, so the window keeps running meanwhile.
        thread::spawn(move || {
            if let Some(paths) = dialog.pick_files() {
                let _ = sender.send(paths);
                ctx.request_repaint();
            }
        });
    }

    /// Problems that need the user, shown under the header.
    fn notices(&mut self, ui: &mut Ui) {
        let status = self.engine.status();
        let no_cable = !status.outputs.iter().any(|d| engine::is_cable_input(&d.name));
        if status.scanned && no_cable && self.config.output == Selection::Auto {
            notice(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button =
                        if self.cable_installed { "Install again" } else { "Install VB-CABLE" };
                    if ui.button(button).clicked() {
                        self.cable_dialog = true;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let text = if self.cable_installed {
                            "VB-CABLE is installed but not active yet. Restart your PC to finish."
                        } else {
                            "Discord and games need a virtual microphone to hear your sounds. \
                             VB-CABLE is a free one."
                        };
                        ui.add(egui::Label::new(text).wrap());
                    });
                });
            });
        } else if status.scanned {
            for (what, slot) in [
                ("Output to friends", &status.output),
                ("Microphone", &status.mic),
                ("Your headphones", &status.monitor),
            ] {
                let Slot::Problem(problem) = slot else { continue };
                notice(ui, |ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Settings").clicked() {
                            self.settings_open = true;
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(format!("{what}: {problem}")).wrap());
                        });
                    });
                });
            }
        }
        self.update_notice(ui);
        let mut dismissed = None;
        for (index, message) in self.messages.iter().enumerate() {
            notice(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = ui.add(Button::new(icon_text(icon::CLOSE, 12.0)));
                    if named(close, "Dismiss").clicked() {
                        dismissed = Some(index);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(message).wrap());
                    });
                });
            });
        }
        if let Some(index) = dismissed {
            self.messages.remove(index);
        }
    }

    fn check_for_updates(&mut self, ctx: &egui::Context) {
        self.update_checked = Some(Instant::now());
        let (state, ctx) = (self.update.clone(), ctx.clone());
        *state.lock().unwrap() = update::State::Checking;
        thread::spawn(move || {
            let found = update::check();
            *state.lock().unwrap() = found;
            ctx.request_repaint();
        });
    }

    fn install_update(&self, ctx: &egui::Context, new: Update) {
        let (state, ctx, data_dir) = (self.update.clone(), ctx.clone(), self.data_dir.clone());
        *state.lock().unwrap() = update::State::Downloading(new.clone());
        thread::spawn(move || {
            let result = update::start(&new, &data_dir);
            *state.lock().unwrap() = match result {
                Ok(()) => update::State::Closing,
                Err(e) => update::State::Failed(new, format!("{e:#}")),
            };
            ctx.request_repaint();
        });
    }

    fn update_notice(&mut self, ui: &mut Ui) {
        let state = self.update.lock().unwrap().clone();
        let (new, text, button) = match state {
            update::State::Available(new) if update::is_installed() => {
                let text = format!(
                    "Version {} is ready. Updating restarts Whisperer, so friends won't hear you \
                     for a few seconds.",
                    new.version
                );
                (Some(new), text, Some("Update now"))
            }
            update::State::Available(new) => {
                (None, format!("Version {} is available.", new.version), Some("Download"))
            }
            update::State::Downloading(new) => {
                (None, format!("Downloading version {}…", new.version), None)
            }
            update::State::Failed(new, error) => {
                (Some(new), format!("The update didn't work: {error}."), Some("Try again"))
            }
            _ => return,
        };
        notice_with(ui, icon::UPDATE, ACCENT, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match button {
                    None => {
                        ui.spinner();
                    }
                    Some(button) => {
                        if ui.button(button).clicked() {
                            match new {
                                Some(new) => self.install_update(ui.ctx(), new),
                                None => {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(update::RELEASES));
                                }
                            }
                        }
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(text).wrap());
                });
            });
        });
    }

    fn update_settings(&mut self, ui: &mut Ui) {
        let state = self.update.lock().unwrap().clone();
        let status = match &state {
            update::State::Unknown | update::State::Closing => String::new(),
            update::State::Checking => "checking…".into(),
            update::State::UpToDate => "up to date".into(),
            update::State::CheckFailed(_) => "couldn't check for updates".into(),
            update::State::Available(new)
            | update::State::Downloading(new)
            | update::State::Failed(new, _) => format!("version {} is available", new.version),
        };
        let separator = if status.is_empty() { "" } else { ", " };
        let status = format!("Version {}{separator}{status}", update::CURRENT);
        let busy = matches!(
            state,
            update::State::Checking | update::State::Downloading(_) | update::State::Closing
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new("Updates").font(theme::bold(14.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let check = Button::new("Check now").min_size(vec2(140.0, 0.0));
                if ui.add_enabled(!busy, check).clicked() {
                    self.check_for_updates(ui.ctx());
                }
            });
        });
        if ui.checkbox(&mut self.config.check_for_updates, "Check automatically").changed() {
            self.changed();
        }
        let status = ui.label(RichText::new(status).small().color(MUTED));
        if let update::State::CheckFailed(error) = &state {
            status.on_hover_text(error);
        }
    }

    /// The three volumes along the bottom.
    fn mixer(&mut self, ui: &mut Ui) {
        let levels = self.controller.levels.clone();
        let config = &mut self.config;
        let mut changed = false;
        ui.spacing_mut().item_spacing.x = 28.0;
        ui.columns(3, |columns| {
            for ui in columns.iter_mut() {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            }
            let ui = &mut columns[0];
            let (symbol, hint) = match config.mic_muted {
                true => (icon_text(icon::MICROPHONE_OFF, 16.0).color(DANGER), "Unmute your voice"),
                false => (icon_text(icon::MICROPHONE, 16.0), "Mute your voice"),
            };
            let title = if config.mic_muted { "Your voice (muted)" } else { "Your voice" };
            let mute = channel_title(ui, symbol, title, config.mic_volume);
            if named(mute, hint).clicked() {
                config.mic_muted = !config.mic_muted;
                changed = true;
            }
            changed |= volume_slider(ui, &mut config.mic_volume, 2.0).changed();
            meter(ui, levels.mic_peak.get());

            let ui = &mut columns[1];
            let symbol = icon_text(icon::SPEAKER, 16.0);
            channel_title(ui, symbol, "Sounds for friends", config.sound_volume);
            changed |= volume_slider(ui, &mut config.sound_volume, 1.0).changed();
            meter(ui, levels.output_peak.get());

            let ui = &mut columns[2];
            let symbol = icon_text(icon::HEADPHONES, 16.0);
            channel_title(ui, symbol, "Sounds for you", config.monitor_volume);
            changed |= volume_slider(ui, &mut config.monitor_volume, 1.0).changed();
        });
        if changed {
            self.apply_volumes();
            self.changed();
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let status = self.engine.status();
        let headphones: Vec<DeviceInfo> =
            status.outputs.iter().filter(|d| !engine::leads_to_cable(&d.name)).cloned().collect();
        let before = choices(&self.config);
        let response = Modal::new(Id::unique("settings")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(420.0);
            // Scrolls when the window is too small for all of it.
            let height = ui.ctx().content_rect().height() - 140.0;
            ScrollArea::vertical().max_height(height).show(ui, |ui| {
            ui.heading("Settings");
            ui.add_space(4.0);
            let config = &mut self.config;
            for (id, title, hint, selection, devices, auto, slot) in [
                (
                    "output",
                    "Send to Discord and games",
                    "Choose CABLE Input here, and CABLE Output as the microphone over there.",
                    &mut config.output,
                    &status.outputs,
                    "Automatic (VB-CABLE)",
                    &status.output,
                ),
                (
                    "mic",
                    "Your microphone",
                    "Mixed with the sounds, so friends still hear you talk.",
                    &mut config.mic,
                    &status.inputs,
                    "Windows default",
                    &status.mic,
                ),
                (
                    "monitor",
                    "Hear sounds on",
                    "Headphones are best. With speakers, your microphone picks the sounds up again.",
                    &mut config.monitor,
                    &headphones,
                    "Windows default",
                    &status.monitor,
                ),
            ] {
                ui.label(RichText::new(title).font(theme::bold(14.0)));
                device_picker(ui, id, selection, devices, auto);
                let note = match slot {
                    Slot::Open(name) if *selection == Selection::Auto => {
                        RichText::new(format!("Using {name}")).color(MUTED)
                    }
                    Slot::Problem(problem) => RichText::new(problem).color(WARNING),
                    _ => RichText::new(hint).color(MUTED),
                };
                ui.label(note.small());
                ui.add_space(8.0);
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Stop all sounds").font(theme::bold(14.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.hotkey_button(ui, Action::StopAll, self.config.stop_all);
                });
            });
            self.hotkey_note(ui, self.config.stop_all);
            ui.add_space(8.0);
            self.update_settings(ui);
            });
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Done").clicked())
                .inner
        });
        if response.inner || (response.should_close() && self.capture.is_none()) {
            self.settings_open = false;
        }
        let after = choices(&self.config);
        if after != before {
            self.engine.choose(after);
            self.changed();
        }
    }

    fn install_cable(&mut self, ctx: &egui::Context) {
        let (progress, ctx) = (self.cable_progress.clone(), ctx.clone());
        *progress.lock().unwrap() = Some(Progress::Downloading);
        let (data_dir, window) = (self.data_dir.clone(), cable::active_window());
        thread::spawn(move || {
            cable::install(&data_dir, window, |step| {
                *progress.lock().unwrap() = Some(step);
                ctx.request_repaint();
            });
        });
    }

    fn cable_dialog(&mut self, ctx: &egui::Context) {
        let progress = self.cable_progress.lock().unwrap().clone();
        let busy = matches!(progress, Some(Progress::Downloading | Progress::Installing));
        if progress == Some(Progress::Installed) {
            self.cable_installed = true;
        }
        if !self.cable_dialog {
            return;
        }
        let (mut close, mut start) = (false, false);
        let response = Modal::new(Id::unique("cable")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Install VB-CABLE");
            ui.add_space(4.0);
            let mut confirm = None;
            match &progress {
                None => {
                    ui.label(
                        "VB-CABLE is a virtual microphone made by VB-Audio. Whisperer plays into \
                         it, and Discord and games listen to it.",
                    );
                    ui.label(
                        "Whisperer will download it from vb-audio.com and open VB-Audio's own \
                         installer. Windows asks for your permission first. Then click \
                         \"Install Driver\", and restart your PC afterwards.",
                    );
                    ui.label(
                        "It is donationware: free to use, and you can pay if you find it useful.",
                    );
                    confirm = Some("Download and install");
                }
                Some(Progress::Downloading) => working(ui, "Downloading from vb-audio.com…"),
                Some(Progress::Installing) => {
                    working(ui, "Waiting for VB-Audio's installer…");
                    ui.label("Allow it when Windows asks, then click \"Install Driver\".");
                }
                Some(Progress::Installed) => {
                    ui.label(RichText::new("VB-CABLE is installed.").color(ACCENT));
                    ui.label(
                        "Restart your PC to finish. Then choose \"CABLE Output\" as the \
                         microphone in Discord and in your games.",
                    );
                    ui.label(
                        "If your PC goes quiet afterwards, Windows has switched to the cable. \
                         Pick your headphones again in the Windows sound settings.",
                    );
                }
                Some(Progress::NotInstalled) => {
                    ui.label("The installer was closed before VB-CABLE was installed.");
                    confirm = Some("Try again");
                }
                Some(Progress::Failed(error)) => {
                    ui.label(RichText::new(format!("That didn't work: {error}.")).color(WARNING));
                    ui.label("You can try again, or install it yourself from the website.");
                    confirm = Some("Try again");
                }
            }
            ui.horizontal(|ui| {
                ui.hyperlink_to("VB-Audio website", cable::WEBSITE);
                ui.hyperlink_to("Donate or license", cable::LICENSING);
            });
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(text) = confirm {
                    start = accent(ui, |ui| ui.button(text)).clicked();
                }
                close = ui.button(if confirm.is_some() { "Cancel" } else { "Close" }).clicked();
            });
        });
        if start {
            self.install_cable(ctx);
        } else if close || response.should_close() {
            self.cable_dialog = false;
            // Start from the explanation next time, unless still running.
            if !busy {
                *self.cable_progress.lock().unwrap() = None;
            }
        }
    }

    /// Why a hotkey deserves attention, if it does.
    fn hotkey_warning(&self, hotkey: &HotKey) -> Option<(Color32, String)> {
        if let Some(problem) = self.hotkey_problems.get(&hotkey.id()) {
            return Some((DANGER, problem.clone()));
        }
        hotkeys::is_risky(hotkey).then(|| {
            let text = "Games and other apps won't receive this key while Whisperer runs. \
                        Adding Ctrl or Alt, or using the numpad, avoids that.";
            (WARNING, text.to_owned())
        })
    }

    fn hotkey_note(&self, ui: &mut Ui, hotkey: Option<HotKey>) {
        if let Some((color, warning)) = hotkey.and_then(|h| self.hotkey_warning(&h)) {
            ui.add(egui::Label::new(RichText::new(warning).small().color(color)).wrap());
        }
    }

    fn hotkey_button(&mut self, ui: &mut Ui, action: Action, hotkey: Option<HotKey>) {
        let mut text = RichText::new(hotkey.map_or("Set hotkey".into(), |h| hotkeys::describe(&h)));
        if let Some((color, _)) = hotkey.and_then(|h| self.hotkey_warning(&h)) {
            text = text.color(color);
        }
        let button = Button::new(text).min_size(vec2(140.0, 0.0));
        if ui.add(button).clicked() {
            // Otherwise pressing a hotkey already in use would play its sound.
            self.hotkeys.clear();
            ui.memory_mut(|m| m.stop_text_input());
            Popup::close_all(ui.ctx());
            self.capture = Some(CaptureDialog { action, capture: Capture::new(), error: None });
        }
    }

    fn pads(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        if self.config.sounds.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 90.0).max(0.0));
                ui.label(icon_text(icon::MUSIC, 40.0).color(MUTED));
                ui.label(RichText::new("No sounds yet").font(theme::bold(18.0)));
                ui.label(RichText::new("Drop audio files here, or pick some.").color(MUTED));
                ui.add_space(8.0);
                self.add_button(ui, frame);
            });
            return;
        }
        let mut removed = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(GAP, GAP);
            let available = ui.available_width() - 12.0; // room for the scroll bar
            let columns = ((available + GAP) / (PAD_WIDTH + GAP)).floor().max(1.0);
            let width = (available - GAP * (columns - 1.0)) / columns;
            let indices: Vec<usize> = (0..self.config.sounds.len()).collect();
            for row in indices.chunks(columns as usize) {
                ui.horizontal(|ui| {
                    for &index in row {
                        if self.pad(ui, index, width) {
                            removed = Some(self.config.sounds[index].id);
                        }
                    }
                });
            }
            ui.add_space(GAP);
        });
        if let Some(id) = removed {
            self.remove(id);
        }
    }

    /// One sound. Returns true if the user removed it.
    fn pad(&mut self, ui: &mut Ui, index: usize, width: f32) -> bool {
        let sound = self.config.sounds[index].clone();
        let duration = self.controller.duration(sound.id);
        let progress = self.controller.progress(sound.id);
        let error = self.load_errors.get(&sound.id).cloned();

        let (_, rect) = ui.allocate_space(vec2(width, PAD_HEIGHT));
        let pad = ui.interact(rect, Id::unique(("pad", sound.id)), Sense::click());
        pad.widget_info(|| {
            WidgetInfo::selected(Role::Button, duration.is_some(), progress.is_some(), &sound.name)
        });
        let more_rect = Rect::from_min_size(rect.right_top() + vec2(-38.0, 8.0), vec2(30.0, 28.0));
        // Added after the pad, so it gets the clicks where they overlap.
        let more = ui
            .interact(more_rect, Id::unique(("more", sound.id)), Sense::click())
            .on_hover_text("Name, volume and hotkey");
        more.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Edit sound"));
        let menu_id = Popup::default_response_id(&more);
        let menu_open = Popup::is_id_open(ui.ctx(), menu_id);
        if pad.clicked() {
            self.controller.perform(Action::Toggle(sound.id));
        }
        if pad.secondary_clicked() {
            Popup::toggle_id(ui.ctx(), menu_id);
        }

        let hovered = pad.hovered() || more.hovered() || menu_open;
        let painter = ui.painter_at(rect);
        let fill = if hovered { RAISED } else { CARD };
        painter.rect_filled(rect, 12, fill);
        if let Some(progress) = progress {
            let mut done = rect;
            done.set_width(rect.width() * progress.clamp(0.0, 1.0));
            let tint = fill.lerp_to_gamma(ACCENT, 0.22);
            painter.with_clip_rect(done).rect_filled(rect, 12, tint);
        }
        let outline = if progress.is_some() {
            Stroke::new(2.0, ACCENT)
        } else if pad.has_focus() {
            Stroke::new(2.0, TEXT)
        } else {
            Stroke::new(1.0, if hovered { BORDER } else { CARD })
        };
        painter.rect_stroke(rect, 12, outline, StrokeKind::Inside);

        let inner = rect.shrink(14.0);
        let (symbol, color) = match (&error, progress) {
            (Some(_), _) => (icon::WARNING, DANGER),
            (None, Some(_)) => (icon::STOP, ACCENT),
            (None, None) => (icon::PLAY, if hovered { TEXT } else { MUTED }),
        };
        painter.text(inner.left_top(), Align2::LEFT_TOP, symbol, theme::icons(16.0), color);
        if hovered {
            let color = if more.hovered() || menu_open { TEXT } else { MUTED };
            let font = theme::icons(16.0);
            painter.text(more_rect.center(), Align2::CENTER_CENTER, icon::MORE, font, color);
        }

        let mut name =
            egui::text::LayoutJob::simple_singleline(sound.name.clone(), theme::bold(15.0), TEXT);
        name.wrap = egui::text::TextWrapping::truncate_at_width(inner.width());
        let name = painter.layout_job(name);
        painter.galley(pos2(inner.left(), inner.top() + 25.0), name, TEXT);

        let length = match (duration, &error) {
            (_, Some(_)) => "Can't play".into(),
            (Some(seconds), _) => {
                // Counts down while playing.
                let left = (seconds * (1.0 - progress.unwrap_or(0.0))).ceil() as u32;
                format!("{}:{:02}", left / 60, left % 60)
            }
            (None, None) => "Loading…".into(),
        };
        let font = egui::FontId::proportional(12.0);
        let bottom = inner.bottom() - 8.0;
        painter.text(pos2(inner.left(), bottom), Align2::LEFT_CENTER, length, font.clone(), MUTED);
        let warning = sound.hotkey.and_then(|h| self.hotkey_warning(&h));
        if let Some(hotkey) = sound.hotkey {
            let color = warning.as_ref().map_or(TEXT, |(color, _)| *color);
            let text = hotkeys::describe(&hotkey).replace(" + ", "+");
            let text = painter.layout_no_wrap(text, font, color);
            let size = text.size() + vec2(14.0, 6.0);
            let key =
                Rect::from_min_size(pos2(inner.right() - size.x, bottom - size.y / 2.0), size);
            painter.rect(key, 6, BACKGROUND, Stroke::new(1.0, BORDER), StrokeKind::Inside);
            painter.galley(key.min + vec2(7.0, 3.0), text, color);
        }
        if let Some(problem) = error.or(warning.map(|(_, text)| text)) {
            pad.on_hover_text(problem);
        }

        // Not `Popup::menu`, whose buttons look like plain text.
        Popup::from_toggle_button_response(&more)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.sound_menu(ui, index))
            .is_some_and(|menu| menu.inner)
    }

    /// Returns true if the user removed the sound.
    fn sound_menu(&mut self, ui: &mut Ui, index: usize) -> bool {
        ui.set_width(260.0);
        let mut changed = false;
        let sound = &mut self.config.sounds[index];
        let (id, hotkey) = (sound.id, sound.hotkey);
        ui.label(RichText::new("Name").small().color(MUTED));
        let name = TextEdit::singleline(&mut sound.name)
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(10, 7));
        changed |= ui.add(name).changed();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Volume").small().color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(percent(sound.volume)).small());
            });
        });
        if volume_slider(ui, &mut sound.volume, 2.0).changed() {
            self.controller.set_volume(id, sound.volume);
            changed = true;
        }
        if changed {
            self.changed();
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Hotkey").small().color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.hotkey_button(ui, Action::Toggle(id), hotkey);
            });
        });
        self.hotkey_note(ui, hotkey);
        ui.separator();
        if self.confirm_remove != Some(id) {
            let remove = icon_button(icon::DELETE, "Remove sound");
            if ui.add(remove).clicked() {
                self.confirm_remove = Some(id);
            }
            return false;
        }
        ui.horizontal(|ui| {
            let remove = ui.button(RichText::new("Really remove").color(DANGER)).clicked();
            if ui.button("Keep").clicked() {
                self.confirm_remove = None;
            }
            remove
        })
        .inner
    }

    fn remove(&mut self, id: SoundId) {
        self.confirm_remove = None;
        self.controller.remove(id);
        let Some(index) = self.config.sounds.iter().position(|s| s.id == id) else { return };
        let sound = self.config.sounds.remove(index);
        self.load_errors.remove(&id);
        self.apply_hotkeys();
        self.save();
        // Only the app's own copy; the file it was added from is untouched.
        let _ = fs::remove_file(config::sounds_dir(&self.data_dir).join(sound.file));
    }

    fn capture_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.capture.take() else { return };
        let focused = ctx.input(|i| i.focused);
        let captured =
            if focused { dialog.capture.poll() } else { Captured::Waiting(Default::default()) };
        let mut open = true;
        let mut held = String::new();
        match captured {
            Captured::Waiting(mods) => held = hotkeys::describe_modifiers(mods),
            Captured::Cancelled => open = false,
            Captured::Key(hotkey) => {
                let user = self
                    .assigned_hotkeys()
                    .find(|(h, action)| h.id() == hotkey.id() && *action != dialog.action)
                    .map(|(_, action)| self.action_name(action));
                if let Some(name) = user {
                    let hotkey = hotkeys::describe(&hotkey);
                    dialog.error = Some(format!("{hotkey} is already used by \"{name}\""));
                    dialog.capture = Capture::new();
                } else {
                    self.assign_hotkey(dialog.action, Some(hotkey));
                    open = false;
                }
            }
        }
        if open {
            let response = Modal::new(Id::unique("hotkey")).frame(dialog_frame()).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("Set a hotkey for").color(MUTED));
                    ui.add(egui::Label::new(
                        RichText::new(self.action_name(dialog.action)).font(theme::bold(18.0)),
                    ));
                    ui.add_space(8.0);
                    Frame::new().fill(BACKGROUND).corner_radius(10).inner_margin(18).show(
                        ui,
                        |ui| {
                            ui.set_width(ui.available_width());
                            let text = if held.is_empty() { "Press a key" } else { &held };
                            ui.label(RichText::new(text).font(theme::bold(20.0)).color(ACCENT));
                        },
                    );
                    if let Some(error) = &dialog.error {
                        ui.label(RichText::new(error).color(WARNING));
                    }
                    ui.label(
                        RichText::new(
                            "Numpad keys and Ctrl or Alt combinations work best in games.",
                        )
                        .small()
                        .color(MUTED),
                    );
                    ui.add_space(8.0);
                });
                ui.horizontal(|ui| {
                    if ui.button("Clear hotkey").clicked() {
                        self.assign_hotkey(dialog.action, None);
                        open = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel (Esc)").clicked() {
                            open = false;
                        }
                    });
                });
            });
            open &= !response.should_close();
        }
        if open {
            self.capture = Some(dialog);
            ctx.request_repaint_after(Duration::from_millis(15));
        } else {
            self.captured_at = Some(Instant::now());
            self.apply_hotkeys();
        }
    }
}

impl eframe::App for App {
    // Unlike `ui`, this also runs while the window is minimized.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let due = self.update_checked.is_none_or(|at| at.elapsed() > UPDATE_INTERVAL);
        let state = self.update.lock().unwrap().clone();
        match state {
            update::State::Closing => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            update::State::Unknown | update::State::UpToDate | update::State::CheckFailed(_)
                if due && self.config.check_for_updates =>
            {
                self.check_for_updates(ctx);
            }
            _ => {}
        }
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        // While capturing, keys must not also press buttons or close things.
        let just_ended =
            self.captured_at.is_some_and(|at| at.elapsed() < Duration::from_millis(300));
        if self.capture.is_some() || just_ended {
            input.events.retain(|e| {
                !matches!(e, egui::Event::Key { key, .. } if *key != Key::F4)
                    && !matches!(e, egui::Event::Text(_))
            });
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);

        let bar = |fill| Frame::new().fill(fill).inner_margin(Margin::symmetric(20, 14));
        Panel::top("header").frame(bar(BACKGROUND)).show_separator_line(false).show(ui, |ui| {
            self.header(ui, frame);
            self.notices(ui);
        });
        Panel::bottom("mixer").frame(bar(PANEL)).show(ui, |ui| self.mixer(ui));
        let margin = Margin { left: 20, right: 8, top: 0, bottom: 0 };
        CentralPanel::default()
            .frame(Frame::new().fill(BACKGROUND).inner_margin(margin))
            .show(ui, |ui| self.pads(ui, frame));
        self.settings_dialog(&ctx);
        self.cable_dialog(&ctx);
        // After the settings, to appear on top of them.
        self.capture_dialog(&ctx);
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            drop_hint(&ctx);
        }

        if self.unsaved_since.is_some_and(|since| since.elapsed() >= SAVE_DELAY) {
            self.save();
        }
        // Keeps the meters moving, but stays light while a game has focus.
        let focused = ctx.input(|i| i.focused);
        ctx.request_repaint_after(Duration::from_millis(if focused { 33 } else { 500 }));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.unsaved_since.is_some() {
            self.save();
        }
    }
}

fn choices(config: &Config) -> Choices {
    Choices {
        output: config.output.clone(),
        mic: config.mic.clone(),
        monitor: config.monitor.clone(),
    }
}

fn device_picker(
    ui: &mut Ui,
    id: &str,
    selection: &mut Selection,
    devices: &[DeviceInfo],
    auto: &str,
) {
    let current = match selection {
        Selection::Auto => auto,
        Selection::Off => "Off",
        Selection::Device { name, .. } => name,
    }
    .to_owned();
    let width = ui.available_width();
    ComboBox::from_id_salt(id).width(width).truncate().selected_text(current).show_ui(ui, |ui| {
        ui.selectable_value(selection, Selection::Auto, auto);
        ui.selectable_value(selection, Selection::Off, "Off");
        for DeviceInfo { id, name } in devices {
            let device = Selection::Device { id: id.clone(), name: name.clone() };
            ui.selectable_value(selection, device, name);
        }
    });
}

/// Draws buttons in the accent colour, for the main thing to do.
fn accent(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> egui::Response) -> egui::Response {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        for widget in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active] {
            widget.weak_bg_fill = ACCENT;
            widget.fg_stroke.color = ON_ACCENT;
        }
        add(ui)
    })
    .inner
}

fn working(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(text);
    });
}

/// Gives a button that only shows an icon a name, also for screen readers.
fn named(response: egui::Response, name: &str) -> egui::Response {
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    response.on_hover_text(name)
}

fn percent(volume: f32) -> String {
    format!("{:.0}%", volume * 100.0)
}

/// A button with an icon in front of its text.
fn icon_button<'a>(icon: &'a str, text: &'a str) -> Button<'a> {
    Button::new((icon_text(icon, 13.0), RichText::new(text)))
}

/// The line above a volume slider. Returns the icon, which may be clickable.
fn channel_title(ui: &mut Ui, icon: RichText, title: &str, volume: f32) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size.y = 24.0;
        let icon = ui.add(egui::Label::new(icon).selectable(false).sense(Sense::click()));
        ui.add(egui::Label::new(title).truncate());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(percent(volume)).small().color(MUTED));
        });
        icon
    })
    .inner
}

/// A thin bar showing how loud something is right now.
fn meter(ui: &mut Ui, peak: f32) {
    // In decibels, so that normal speech fills a good part of the bar.
    let level = (1.0 + 20.0 * peak.max(1e-6).log10() / 60.0).clamp(0.0, 1.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
    ui.painter().rect_filled(rect, 2, BACKGROUND);
    let mut filled = rect;
    filled.set_width(rect.width() * level);
    ui.painter().rect_filled(filled, 2, ACCENT);
}

fn notice(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    notice_with(ui, icon::WARNING, WARNING, contents);
}

fn notice_with(ui: &mut Ui, icon: &str, color: Color32, contents: impl FnOnce(&mut Ui)) {
    ui.add_space(4.0);
    Frame::new()
        .fill(BACKGROUND.lerp_to_gamma(color, 0.12))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(icon_text(icon, 16.0).color(color));
                contents(ui);
            });
        });
}

fn dialog_frame() -> Frame {
    Frame::new().fill(PANEL).stroke(Stroke::new(1.0, BORDER)).corner_radius(16).inner_margin(24)
}

/// Covers the window while files are dragged over it.
fn drop_hint(ctx: &egui::Context) {
    let layer = egui::LayerId::new(egui::Order::Foreground, Id::unique("drop"));
    let painter = ctx.layer_painter(layer);
    let rect = ctx.content_rect();
    painter.rect_filled(rect, 0, BACKGROUND.gamma_multiply(0.85));
    painter.rect_stroke(rect.shrink(16.0), 16, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
    let font = theme::bold(22.0);
    painter.text(rect.center(), Align2::CENTER_CENTER, "Drop to add sounds", font, TEXT);
}
