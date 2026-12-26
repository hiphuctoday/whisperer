//! Reading audio files, on background threads.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};

use anyhow::{Context, Result, anyhow, bail};
use rubato::{Fft, FixedSync, Resampler, audioadapter_buffers::direct::InterleavedSlice};
use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    errors::Error,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

use crate::{
    audio::{SAMPLE_RATE, mixer::Clip},
    config::SoundId,
};

pub const EXTENSIONS: &[&str] = &["mp3", "wav", "ogg", "flac", "m4a", "mp4", "aac"];

/// Sounds are held in memory, at about 11 MB per minute.
const MAX_MINUTES: usize = 20;

pub enum Job {
    /// Decode a sound that is already in the library.
    Load { id: SoundId, path: PathBuf },
    /// Decode a new file and copy it into the folder `into`.
    Import { id: SoundId, source: PathBuf, into: PathBuf },
}

pub enum Outcome {
    Loaded,
    Imported { id: SoundId, name: String, file: String },
    Failed { id: SoundId, name: String, error: String },
}

pub struct Loader {
    jobs: mpsc::Sender<Job>,
}

impl Loader {
    /// `on_clip` runs as soon as a sound can be played, `on_outcome` after it.
    pub fn new(
        on_clip: impl Fn(SoundId, Arc<Clip>) + Send + Clone + 'static,
        on_outcome: impl Fn(Outcome) + Send + Clone + 'static,
    ) -> Self {
        let (jobs, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..3 {
            let (receiver, on_clip, on_outcome) =
                (receiver.clone(), on_clip.clone(), on_outcome.clone());
            thread::spawn(move || {
                loop {
                    let job = receiver.lock().unwrap().recv();
                    let Ok(job) = job else { return };
                    on_outcome(run(job, &on_clip));
                }
            });
        }
        Self { jobs }
    }

    pub fn submit(&self, job: Job) {
        let _ = self.jobs.send(job);
    }
}

fn run(job: Job, on_clip: &impl Fn(SoundId, Arc<Clip>)) -> Outcome {
    let (id, path) = match &job {
        Job::Load { id, path } => (*id, path),
        Job::Import { id, source, .. } => (*id, source),
    };
    let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let result = (|| {
        let clip = decode(path)?;
        let outcome = match &job {
            Job::Load { .. } => Outcome::Loaded,
            Job::Import { source, into, .. } => {
                let extension = source.extension().unwrap_or_default().to_string_lossy();
                let file = format!("{id}.{}", extension.to_lowercase());
                fs::copy(source, into.join(&file)).context("could not copy the file")?;
                Outcome::Imported { id, name: name.clone(), file }
            }
        };
        on_clip(id, Arc::new(clip));
        Ok(outcome)
    })();
    result.unwrap_or_else(|e: anyhow::Error| Outcome::Failed { id, name, error: format!("{e:#}") })
}

/// Decodes a whole file to stereo at [`SAMPLE_RATE`].
pub fn decode(path: &Path) -> Result<Clip> {
    let file = File::open(path).context("could not open the file")?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
        .map_err(|_| anyhow!("this is not a supported audio file"))?;
    let track = format.default_track(TrackType::Audio).context("the file has no audio")?;
    let track_id = track.id;
    let parameters = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .context("the file has no readable audio")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(parameters, &AudioDecoderOptions::default())
        .context("this audio codec is not supported")?;

    let mut stereo: Vec<f32> = Vec::new();
    let mut packet_samples: Vec<f32> = Vec::new();
    let mut rate = 0;
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) | Err(Error::ResetRequired) => break,
            // A cut-off file still plays up to where it ends.
            Err(Error::IoError(_)) if !stereo.is_empty() => break,
            Err(e) => return Err(e).context("the file could not be read"),
        };
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(audio) => audio,
            Err(Error::DecodeError(_) | Error::IoError(_)) => continue, // skip a bad packet
            Err(Error::ResetRequired) => break,
            Err(e) => return Err(e).context("the file could not be decoded"),
        };
        rate = audio.spec().rate();
        let channels = audio.spec().channels().count();
        packet_samples.resize(audio.samples_interleaved(), 0.0);
        audio.copy_to_slice_interleaved(&mut packet_samples);
        for frame in packet_samples.chunks_exact(channels.max(1)) {
            // Mono goes to both sides; surround keeps its front pair.
            stereo.push(frame[0]);
            stereo.push(frame[1.min(frame.len() - 1)]);
        }
        if stereo.len() / 2 > MAX_MINUTES * 60 * rate as usize {
            bail!("the file is longer than {MAX_MINUTES} minutes");
        }
    }
    if stereo.is_empty() || rate == 0 {
        bail!("the file contains no sound");
    }

    if rate != SAMPLE_RATE {
        let frames = stereo.len() / 2;
        let mut resampler =
            Fft::<f32>::new(rate as usize, SAMPLE_RATE as usize, 1024, 2, FixedSync::Both)?;
        let input = InterleavedSlice::new(&stereo, 2, frames)?;
        stereo = resampler.process_all(&input, frames, None)?.take_data();
    }
    let samples = stereo.iter().map(|s| (s * 32767.0).round() as i16).collect();
    Ok(Clip { samples })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_dir;

    fn write_wav(path: &Path, rate: u32, channels: u16, frames: u32) {
        let block = channels * 2;
        let size = frames * block as u32;
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF");
        bytes.extend((36 + size).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * block as u32).to_le_bytes());
        bytes.extend(block.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(size.to_le_bytes());
        for n in 0..frames {
            let t = n as f32 / rate as f32;
            for channel in 0..channels {
                let tone = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                let sample = if channel == 0 { tone } else { 0.0 };
                bytes.extend(((sample * 32767.0) as i16).to_le_bytes());
            }
        }
        fs::write(path, bytes).unwrap();
    }

    fn rms(clip: &Clip, side: usize) -> f32 {
        let sum: f32 =
            clip.samples.iter().skip(side).step_by(2).map(|s| (*s as f32 / 32768.0).powi(2)).sum();
        (sum / (clip.samples.len() / 2) as f32).sqrt()
    }

    #[test]
    fn decodes_and_resamples_to_the_right_length() {
        let dir = temp_dir("decode");
        for (rate, channels) in [(48_000, 2), (44_100, 2), (22_050, 1), (96_000, 1)] {
            let path = dir.join(format!("{rate}.wav"));
            write_wav(&path, rate, channels, rate * 2);
            let clip = decode(&path).unwrap();
            assert!((clip.seconds() - 2.0).abs() < 0.001, "{rate}: {}", clip.seconds());
            // A sine at half volume has an RMS of 0.354.
            assert!((rms(&clip, 0) - 0.354).abs() < 0.01, "{rate}: {}", rms(&clip, 0));
            let right = if channels == 1 { 0.354 } else { 0.0 };
            assert!((rms(&clip, 1) - right).abs() < 0.01);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_files_that_are_not_audio() {
        let dir = temp_dir("not-audio");
        let path = dir.join("fake.mp3");
        fs::write(&path, "this is not music").unwrap();
        assert!(decode(&path).is_err());
        assert!(decode(&dir.join("absent.mp3")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn import_copies_the_file() {
        let dir = temp_dir("import");
        let source = dir.join("My Sound.WAV");
        write_wav(&source, 48_000, 1, 480);
        let into = dir.join("sounds");
        fs::create_dir_all(&into).unwrap();
        let outcome = run(Job::Import { id: 5, source, into: into.clone() }, &|_, _| {});
        let Outcome::Imported { id: 5, name, file } = outcome else { panic!("import failed") };
        assert_eq!((name.as_str(), file.as_str()), ("My Sound", "5.wav"));
        assert!(into.join(file).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
