pub mod engine;
pub mod mixer;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

/// Every sound is stored, and every output is mixed, at this rate in stereo.
/// Windows converts to whatever the device itself runs at.
pub const SAMPLE_RATE: u32 = 48_000;

/// An `f32` shared between the interface and the audio threads.
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(value: f32) -> Self {
        Self(AtomicU32::new(value.to_bits()))
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }

    pub fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Relaxed);
    }
}

/// Volumes set by the interface, and meters reported by the audio threads.
pub struct Levels {
    /// Volume of sounds sent to games and Discord.
    pub sounds: AtomicF32,
    /// Volume of sounds in the user's own headphones.
    pub monitor: AtomicF32,
    pub mic: AtomicF32,
    pub mic_muted: AtomicBool,
    /// Peak of the microphone after its volume, 0 to 1.
    pub mic_peak: AtomicF32,
    /// Peak of everything sent to games and Discord, 0 to 1.
    pub output_peak: AtomicF32,
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            sounds: AtomicF32::new(1.0),
            monitor: AtomicF32::new(1.0),
            mic: AtomicF32::new(1.0),
            mic_muted: AtomicBool::new(false),
            mic_peak: AtomicF32::new(0.0),
            output_peak: AtomicF32::new(0.0),
        }
    }
}

impl Levels {
    fn mic_gain(&self) -> f32 {
        if self.mic_muted.load(Relaxed) { 0.0 } else { self.mic.get() }
    }
}
