//! What happens when a sound is triggered, from a hotkey or from the window.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use crate::{
    audio::{
        AtomicF32, Levels,
        mixer::{Clip, Playing, Sink, Voice},
    },
    config::SoundId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle(SoundId),
    StopAll,
}

/// The outputs that are open right now. The engine fills these in.
#[derive(Default)]
pub struct Sinks {
    pub output: Option<Sink>,
    pub monitor: Option<Sink>,
}

impl Sinks {
    fn open(&mut self) -> impl Iterator<Item = &mut Sink> {
        self.output.iter_mut().chain(self.monitor.iter_mut())
    }

    pub fn collect(&mut self) {
        self.open().for_each(Sink::collect);
    }
}

#[derive(Default)]
struct Sound {
    clip: Option<Arc<Clip>>,
    gain: Option<Arc<AtomicF32>>,
    playing: Option<Arc<Playing>>,
}

#[derive(Default)]
struct State {
    sounds: HashMap<SoundId, Sound>,
    hotkeys: HashMap<u32, Action>,
}

/// Shared by the window, the hotkey handler and the loader threads.
#[derive(Default)]
pub struct Controller {
    state: Mutex<State>,
    pub sinks: Mutex<Sinks>,
    pub levels: Arc<Levels>,
}

impl Controller {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn set_clip(&self, id: SoundId, clip: Arc<Clip>) {
        self.state().sounds.entry(id).or_default().clip = Some(clip);
    }

    /// Also changes the volume of the sound if it is playing.
    pub fn set_volume(&self, id: SoundId, volume: f32) {
        let mut state = self.state();
        let gain = &mut state.sounds.entry(id).or_default().gain;
        gain.get_or_insert_with(|| Arc::new(AtomicF32::new(volume))).set(volume);
    }

    /// Length in seconds, once the sound is ready to play.
    pub fn duration(&self, id: SoundId) -> Option<f32> {
        Some(self.state().sounds.get(&id)?.clip.as_ref()?.seconds())
    }

    pub fn remove(&self, id: SoundId) {
        if let Some(playing) = self.state().sounds.remove(&id).and_then(|s| s.playing) {
            playing.stop();
        }
    }

    pub fn set_hotkeys(&self, hotkeys: HashMap<u32, Action>) {
        self.state().hotkeys = hotkeys;
    }

    pub fn on_hotkey(&self, hotkey_id: u32) {
        let action = self.state().hotkeys.get(&hotkey_id).copied();
        if let Some(action) = action {
            self.perform(action);
        }
    }

    pub fn perform(&self, action: Action) {
        match action {
            Action::Toggle(id) => self.toggle(id),
            Action::StopAll => {
                for sound in self.state().sounds.values() {
                    sound.playing.iter().for_each(|p| p.stop());
                }
            }
        }
    }

    /// Starts a sound, or stops it if it is already playing.
    fn toggle(&self, id: SoundId) {
        let mut state = self.state();
        let Some(sound) = state.sounds.get_mut(&id) else { return };
        if let Some(playing) = sound.playing.take().filter(|p| p.is_active()) {
            playing.stop();
            return;
        }
        let Some(clip) = sound.clip.clone() else { return };
        let gain = sound.gain.get_or_insert_with(|| Arc::new(AtomicF32::new(1.0))).clone();
        let playing = Playing::new(clip, gain);
        for sink in self.sinks.lock().unwrap().open() {
            sink.play(Voice::new(&playing));
        }
        sound.playing = Some(playing);
    }

    /// How far a sound is, from 0 to 1, or nothing if it isn't playing.
    pub fn progress(&self, id: SoundId) -> Option<f32> {
        let state = self.state();
        let playing = state.sounds.get(&id)?.playing.as_ref()?;
        playing.is_active().then(|| playing.progress())
    }

    #[cfg(test)]
    pub fn is_playing(&self, id: SoundId) -> bool {
        self.progress(id).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::mixer::{Mixer, Role};

    fn setup() -> (Controller, Mixer, Mixer) {
        let controller = Controller::default();
        for id in [1, 2] {
            controller.set_clip(id, Arc::new(Clip { samples: vec![8192; 4000] }));
        }
        let (output, output_sink) = Mixer::new(Role::Output, controller.levels.clone(), None);
        let (monitor, monitor_sink) = Mixer::new(Role::Monitor, controller.levels.clone(), None);
        *controller.sinks.lock().unwrap() =
            Sinks { output: Some(output_sink), monitor: Some(monitor_sink) };
        (controller, output, monitor)
    }

    #[test]
    fn same_sound_toggles_and_others_overlap() {
        let (controller, mut output, _monitor) = setup();
        controller.perform(Action::Toggle(1));
        controller.perform(Action::Toggle(2));
        output.render(&mut [0.0; 200]);
        assert!(controller.is_playing(1) && controller.is_playing(2));
        controller.perform(Action::Toggle(1));
        assert!(!controller.is_playing(1) && controller.is_playing(2));
        controller.perform(Action::Toggle(1));
        assert!(controller.is_playing(1));
        controller.perform(Action::StopAll);
        assert!(!controller.is_playing(1) && !controller.is_playing(2));
    }

    #[test]
    fn one_press_reaches_and_stops_both_outputs() {
        let (controller, mut output, mut monitor) = setup();
        controller.perform(Action::Toggle(1));
        let mut out = [0.0; 1000];
        for mixer in [&mut output, &mut monitor] {
            mixer.render(&mut out);
            assert!(out[999] > 0.2);
        }
        controller.perform(Action::Toggle(1));
        for mixer in [&mut output, &mut monitor] {
            mixer.render(&mut out);
            assert_eq!(out[999], 0.0);
        }
    }

    #[test]
    fn after_a_sound_ends_the_key_starts_it_again() {
        let (controller, mut output, mut monitor) = setup();
        controller.perform(Action::Toggle(1));
        for _ in 0..3 {
            output.render(&mut [0.0; 2000]);
            monitor.render(&mut [0.0; 2000]);
            controller.sinks.lock().unwrap().collect();
        }
        assert!(!controller.is_playing(1));
        controller.perform(Action::Toggle(1));
        assert!(controller.is_playing(1));
    }

    #[test]
    fn unknown_and_unloaded_sounds_are_ignored() {
        let (controller, ..) = setup();
        controller.set_volume(3, 0.5);
        for id in [3, 99] {
            controller.perform(Action::Toggle(id));
            assert!(!controller.is_playing(id));
        }
    }

    #[test]
    fn hotkeys_run_their_action() {
        let (controller, ..) = setup();
        controller.set_hotkeys(HashMap::from([(10, Action::Toggle(2)), (11, Action::StopAll)]));
        controller.on_hotkey(10);
        assert!(controller.is_playing(2));
        controller.on_hotkey(12);
        assert!(controller.is_playing(2));
        controller.on_hotkey(11);
        assert!(!controller.is_playing(2));
    }
}
