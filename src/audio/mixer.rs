//! Mixing, with no knowledge of audio devices.
//!
//! [`Mixer::render`] runs inside the audio callback, so nothing it calls may
//! lock, allocate, free memory or touch files.

use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed},
    },
};

use rtrb::{Consumer, Producer, RingBuffer};

use super::{AtomicF32, Levels, SAMPLE_RATE};

/// Sounds that can play at once on one output.
const MAX_VOICES: usize = 64;
/// Length of the fade when a sound is stopped early: 5 ms.
const FADE_STEP: f32 = 1.0 / (SAMPLE_RATE as f32 * 0.005);

/// A fully decoded sound: interleaved stereo at [`SAMPLE_RATE`].
pub struct Clip {
    pub samples: Vec<i16>,
}

impl Clip {
    pub fn seconds(&self) -> f32 {
        (self.samples.len() / 2) as f32 / SAMPLE_RATE as f32
    }
}

/// One press of a sound, shared by every output that is playing it.
pub struct Playing {
    clip: Arc<Clip>,
    gain: Arc<AtomicF32>,
    stopped: AtomicBool,
    /// Number of outputs that have not finished with it yet.
    voices: AtomicUsize,
    /// How far the furthest output is, in samples.
    position: AtomicUsize,
}

impl Playing {
    pub fn new(clip: Arc<Clip>, gain: Arc<AtomicF32>) -> Arc<Self> {
        Arc::new(Self {
            clip,
            gain,
            stopped: AtomicBool::new(false),
            voices: AtomicUsize::new(0),
            position: AtomicUsize::new(0),
        })
    }

    pub fn stop(&self) {
        self.stopped.store(true, Relaxed);
    }

    /// False once stopped, finished everywhere, or lost with its device.
    pub fn is_active(&self) -> bool {
        !self.stopped.load(Relaxed) && self.voices.load(Acquire) > 0
    }

    /// From 0 at the start to 1 at the end.
    pub fn progress(&self) -> f32 {
        self.position.load(Relaxed) as f32 / self.clip.samples.len().max(1) as f32
    }
}

/// A sound playing on one particular output.
pub struct Voice {
    playing: Arc<Playing>,
    position: usize,
    fade: f32,
}

impl Voice {
    pub fn new(playing: &Arc<Playing>) -> Self {
        playing.voices.fetch_add(1, AcqRel);
        Self { playing: playing.clone(), position: 0, fade: 1.0 }
    }

    /// Adds this sound to `out`. Returns false when it is over.
    fn mix_into(&mut self, out: &mut [f32]) -> bool {
        let stopping = self.playing.stopped.load(Relaxed);
        let gain = self.playing.gain.get() / 32768.0;
        let rest = &self.playing.clip.samples[self.position..];
        let mut used = 0;
        for (frame, source) in out.as_chunks_mut::<2>().0.iter_mut().zip(rest.as_chunks::<2>().0) {
            if stopping {
                self.fade -= FADE_STEP;
                if self.fade <= 0.0 {
                    return false;
                }
            }
            frame[0] += source[0] as f32 * gain * self.fade;
            frame[1] += source[1] as f32 * gain * self.fade;
            used += 2;
        }
        self.position += used;
        self.playing.position.fetch_max(self.position, Relaxed);
        self.position + 1 < self.playing.clip.samples.len()
    }
}

// Runs for finished voices and for voices lost when a device disappears, so
// `Playing::is_active` can never get stuck on true.
impl Drop for Voice {
    fn drop(&mut self) {
        self.playing.voices.fetch_sub(1, AcqRel);
    }
}

/// The non-realtime end of a [`Mixer`].
pub struct Sink {
    commands: Producer<Voice>,
    finished: Consumer<Voice>,
}

impl Sink {
    pub fn play(&mut self, voice: Voice) {
        self.collect();
        // When full, the voice is dropped here and counts as finished.
        let _ = self.commands.push(voice);
    }

    /// Frees finished voices, which the audio thread must not do itself.
    pub fn collect(&mut self) {
        while self.finished.pop().is_ok() {}
    }
}

/// What a mixer feeds, which decides its volume and its meter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Output,
    Monitor,
}

pub struct Mixer {
    role: Role,
    levels: Arc<Levels>,
    voices: Vec<Voice>,
    commands: Consumer<Voice>,
    finished: Producer<Voice>,
    mic: Option<MicReader>,
    sound_gain: f32,
    mic_gain: f32,
    limiter: Limiter,
}

impl Mixer {
    pub fn new(role: Role, levels: Arc<Levels>, mic: Option<MicReader>) -> (Self, Sink) {
        let (commands_tx, commands) = RingBuffer::new(MAX_VOICES);
        let (finished, finished_rx) = RingBuffer::new(MAX_VOICES);
        let mixer = Self {
            role,
            levels,
            voices: Vec::with_capacity(MAX_VOICES),
            commands,
            finished,
            mic,
            sound_gain: 0.0,
            mic_gain: 0.0,
            limiter: Limiter { gain: 1.0 },
        };
        (mixer, Sink { commands: commands_tx, finished: finished_rx })
    }

    /// Fills `out` with interleaved stereo.
    pub fn render(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        while self.voices.len() < MAX_VOICES {
            let Ok(voice) = self.commands.pop() else { break };
            self.voices.push(voice);
        }

        let mut i = 0;
        while i < self.voices.len() {
            // A finished voice stays put if there is no room to hand it back;
            // mixing it again is harmless and it gets another chance next time.
            if self.voices[i].mix_into(out) || self.finished.is_full() {
                i += 1;
            } else {
                let _ = self.finished.push(self.voices.swap_remove(i));
            }
        }

        let target = match self.role {
            Role::Output => self.levels.sounds.get(),
            Role::Monitor => self.levels.monitor.get(),
        };
        // Volume changes glide over one block, so sliders don't crackle.
        let frames = (out.len() / 2).max(1) as f32;
        let step = (target - self.sound_gain) / frames;
        for frame in out.as_chunks_mut::<2>().0 {
            self.sound_gain += step;
            frame[0] *= self.sound_gain;
            frame[1] *= self.sound_gain;
        }
        self.sound_gain = target;

        if let Some(mic) = &mut self.mic {
            let target = self.levels.mic_gain();
            let step = (target - self.mic_gain) / frames;
            let mut peak = 0.0f32;
            mic.begin_block(out.len() / 2);
            for frame in out.as_chunks_mut::<2>().0 {
                self.mic_gain += step;
                let sample = mic.next_sample() * self.mic_gain;
                peak = peak.max(sample.abs());
                frame[0] += sample;
                frame[1] += sample;
            }
            self.mic_gain = target;
            self.levels.mic_peak.set(peak);
        }

        let peak = self.limiter.process(out);
        if self.role == Role::Output {
            self.levels.output_peak.set(peak);
        }
    }
}

/// Turns the volume down for an instant instead of letting loud mixes clip.
struct Limiter {
    gain: f32,
}

impl Limiter {
    const CEILING: f32 = 0.95;
    /// Recovers with a time constant of 100 ms.
    const RELEASE: f32 = 1.0 / (SAMPLE_RATE as f32 * 0.1);

    /// Returns the peak of the limited signal.
    fn process(&mut self, out: &mut [f32]) -> f32 {
        let mut highest = 0.0f32;
        for frame in out.as_chunks_mut::<2>().0 {
            let peak = frame[0].abs().max(frame[1].abs());
            self.gain += (1.0 - self.gain) * Self::RELEASE;
            if peak * self.gain > Self::CEILING {
                self.gain = Self::CEILING / peak;
            }
            frame[0] *= self.gain;
            frame[1] *= self.gain;
            highest = highest.max(peak * self.gain);
        }
        highest
    }
}

/// Reads the microphone at the pace of the output device.
///
/// The two devices run on separate clocks, so a plain queue would slowly fill
/// up or run dry. This one reads very slightly faster or slower to keep the
/// amount of waiting audio steady, which also covers differing sample rates.
pub struct MicReader {
    samples: Consumer<f32>,
    /// Input samples per output sample when both clocks are perfect.
    nominal_step: f64,
    step: f64,
    /// Position between `history[1]` and `history[2]`.
    phase: f64,
    history: [f32; 4],
    /// How many waiting samples to aim for.
    target: f64,
    average: f64,
    filling: bool,
}

impl MicReader {
    const TARGET_SECONDS: f64 = 0.030;
    /// The most the pitch may shift, far below what anyone can hear.
    const MAX_CORRECTION: f64 = 0.005;

    /// Returns the queue for the capture callback to fill with mono samples.
    pub fn new(input_rate: u32) -> (Producer<f32>, Self) {
        let (producer, samples) = RingBuffer::new(input_rate as usize / 2);
        let nominal_step = input_rate as f64 / SAMPLE_RATE as f64;
        let target = input_rate as f64 * Self::TARGET_SECONDS;
        let reader = Self {
            samples,
            nominal_step,
            step: nominal_step,
            phase: 0.0,
            history: [0.0; 4],
            target,
            average: target,
            filling: true,
        };
        (producer, reader)
    }

    /// Adjusts the reading speed. Call once before each block of `frames`.
    fn begin_block(&mut self, frames: usize) {
        let waiting = self.samples.slots() as f64;
        if self.filling {
            if waiting < self.target {
                return;
            }
            self.filling = false;
            self.average = self.target;
        }
        // Far behind, for example after the PC slept: jump instead of crawl.
        if waiting > self.target * 5.0 {
            let excess = (waiting - self.target) as usize;
            if let Ok(chunk) = self.samples.read_chunk(excess) {
                chunk.commit_all();
            }
            self.average = self.target;
        } else {
            let weight = (frames as f64 / (SAMPLE_RATE as f64 * 0.5)).min(1.0);
            self.average += (waiting - self.average) * weight;
        }
        let error = (self.average - self.target) / self.target;
        let correction = (error * 0.01).clamp(-Self::MAX_CORRECTION, Self::MAX_CORRECTION);
        self.step = self.nominal_step * (1.0 + correction);
    }

    fn next_sample(&mut self) -> f32 {
        if self.filling {
            // Ease the last value down to silence rather than cutting it off.
            for sample in &mut self.history {
                *sample *= 0.98;
            }
            return self.history[1];
        }
        self.phase += self.step;
        while self.phase >= 1.0 {
            self.phase -= 1.0;
            self.history.rotate_left(1);
            match self.samples.pop() {
                Ok(sample) => self.history[3] = sample,
                Err(_) => {
                    self.history = [self.history[1]; 4];
                    self.phase = 0.0;
                    self.filling = true;
                    break;
                }
            }
        }
        // Catmull-Rom interpolation.
        let [a, b, c, d] = self.history;
        let t = self.phase as f32;
        b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 480;

    fn clip(value: i16, frames: usize) -> Arc<Clip> {
        Arc::new(Clip { samples: vec![value; frames * 2] })
    }

    fn start(sink: &mut Sink, clip: Arc<Clip>) -> Arc<Playing> {
        let playing = Playing::new(clip, Arc::new(AtomicF32::new(1.0)));
        sink.play(Voice::new(&playing));
        playing
    }

    fn mixer(mic: Option<MicReader>) -> (Mixer, Sink) {
        let (mut mixer, sink) = Mixer::new(Role::Output, Arc::default(), mic);
        mixer.render(&mut [0.0; 2 * BLOCK]); // let the volume glide up from zero
        (mixer, sink)
    }

    #[test]
    fn different_sounds_overlap() {
        let (mut mixer, mut sink) = mixer(None);
        start(&mut sink, clip(8192, 1000));
        start(&mut sink, clip(4096, 1000));
        let mut out = [0.0; 2 * BLOCK];
        mixer.render(&mut out);
        assert!(out.iter().all(|s| (s - 0.375).abs() < 1e-4));
    }

    #[test]
    fn finished_sound_becomes_inactive_and_is_freed() {
        let (mut mixer, mut sink) = mixer(None);
        let clip = clip(8192, BLOCK + 10);
        let playing = start(&mut sink, clip.clone());
        let mut out = [0.0; 2 * BLOCK];
        mixer.render(&mut out);
        sink.collect();
        assert!(playing.is_active());
        assert!((playing.progress() - 480.0 / 490.0).abs() < 1e-3);
        mixer.render(&mut out);
        assert_ne!(out[2 * 9], 0.0);
        assert_eq!(out[2 * 10], 0.0);
        sink.collect();
        assert!(!playing.is_active());
        drop(playing);
        assert_eq!(Arc::strong_count(&clip), 1);
    }

    #[test]
    fn stopping_fades_without_a_click() {
        let (mut mixer, mut sink) = mixer(None);
        let playing = start(&mut sink, clip(16384, 10_000));
        let mut out = [0.0; 2 * BLOCK];
        mixer.render(&mut out);
        playing.stop();
        assert!(!playing.is_active());
        mixer.render(&mut out);
        let mut previous = 0.5;
        for frame in out.chunks(2) {
            assert!((previous - frame[0]).abs() < 0.005);
            previous = frame[0];
        }
        assert_eq!(previous, 0.0);
    }

    #[test]
    fn sound_on_a_lost_device_becomes_inactive() {
        let (mixer, mut sink) = mixer(None);
        let playing = start(&mut sink, clip(1, 1000));
        assert!(playing.is_active());
        drop((mixer, sink));
        assert!(!playing.is_active());
    }

    #[test]
    fn loud_mix_never_clips() {
        let (mut mixer, mut sink) = mixer(None);
        for _ in 0..20 {
            start(&mut sink, clip(i16::MIN, 5000));
        }
        let mut out = [0.0; 2 * BLOCK];
        for _ in 0..12 {
            mixer.render(&mut out);
            assert!(out.iter().all(|s| s.abs() <= 1.0));
        }
    }

    #[test]
    fn more_sounds_than_fit_are_not_leaked() {
        let (mut mixer, mut sink) = mixer(None);
        let all: Vec<_> = (0..200).map(|_| start(&mut sink, clip(1, 100))).collect();
        let mut out = [0.0; 2 * BLOCK];
        for _ in 0..10 {
            mixer.render(&mut out);
            sink.collect();
        }
        assert!(all.iter().all(|p| !p.is_active()));
    }

    /// Runs mic and output on clocks that disagree by `ppm` for ten minutes.
    fn drift(rate: u32, ppm: f64) {
        let (mut producer, reader) = MicReader::new(rate);
        let (mut mixer, _sink) = mixer(Some(reader));
        let per_block = rate as f64 * (1.0 + ppm / 1e6) * BLOCK as f64 / SAMPLE_RATE as f64;
        let (mut due, mut n) = (0.0, 0u64);
        let mut out = [0.0; 2 * BLOCK];
        for block in 0..60_000 {
            due += per_block;
            while due >= 1.0 {
                due -= 1.0;
                let t = n as f64 / rate as f64;
                let sample = (t * 200.0 * std::f64::consts::TAU).sin() * 0.5;
                producer.push(sample as f32).expect("mic queue overflowed");
                n += 1;
            }
            mixer.render(&mut out);
            if block > 100 {
                assert!(!mixer.mic.as_ref().unwrap().filling, "ran dry at block {block}");
                // A 200 Hz tone cannot jump; a dropped sample run would.
                assert!(
                    out.chunks(2).zip(out[2..].chunks(2)).all(|(a, b)| (a[0] - b[0]).abs() < 0.02)
                );
            }
        }
    }

    #[test]
    fn mic_survives_clock_drift() {
        std::thread::scope(|s| {
            for (rate, ppm) in
                [(48_000, 300.0), (48_000, -300.0), (44_100, 200.0), (16_000, -200.0)]
            {
                s.spawn(move || drift(rate, ppm));
            }
        });
    }

    #[test]
    fn mic_gap_is_silent_then_recovers() {
        let (mut producer, reader) = MicReader::new(SAMPLE_RATE);
        let (mut mixer, _sink) = mixer(Some(reader));
        let mut out = [0.0; 2 * BLOCK];
        let mut feed = |blocks: usize| {
            for _ in 0..blocks * BLOCK {
                producer.push(0.5).unwrap();
            }
        };
        feed(4);
        mixer.render(&mut out);
        mixer.render(&mut out);
        assert!((out[900] - 0.5).abs() < 1e-3);
        for _ in 0..10 {
            mixer.render(&mut out);
        }
        assert!(out.iter().all(|s| s.abs() < 1e-3));
        feed(4);
        mixer.render(&mut out);
        assert!((out[900] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn muted_mic_is_silent() {
        let (mut producer, reader) = MicReader::new(SAMPLE_RATE);
        let (mut mixer, _sink) = mixer(Some(reader));
        for _ in 0..BLOCK * 6 {
            producer.push(0.5).unwrap();
        }
        mixer.levels.mic_muted.store(true, Relaxed);
        let mut out = [0.0; 2 * BLOCK];
        mixer.render(&mut out);
        mixer.render(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
    }
}
