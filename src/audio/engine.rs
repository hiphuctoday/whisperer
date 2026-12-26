//! Opens the chosen audio devices and keeps them open.
//!
//! Everything here runs on one thread of its own, because talking to Windows
//! about audio devices can take long enough to make the window stutter.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use cpal::{
    BufferSize, Device, ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::Producer;

use super::{
    SAMPLE_RATE,
    mixer::{MicReader, Mixer, Role},
};
use crate::{config::Selection, controller::Controller};

const TICK: Duration = Duration::from_millis(250);
/// How often to look for devices that were plugged in or removed.
const RESCAN: Duration = Duration::from_secs(3);
const OPEN_TIMEOUT: Option<Duration> = Some(Duration::from_secs(5));

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Slot {
    #[default]
    Off,
    /// Working, on the device with this name.
    Open(String),
    Problem(String),
}

/// What the window shows about devices.
#[derive(Clone, Default)]
pub struct Status {
    pub scanned: bool,
    pub outputs: Vec<DeviceInfo>,
    pub inputs: Vec<DeviceInfo>,
    pub output: Slot,
    pub mic: Slot,
    pub monitor: Slot,
}

#[derive(Clone, Default, PartialEq)]
pub struct Choices {
    pub output: Selection,
    pub mic: Selection,
    pub monitor: Selection,
}

pub fn is_cable_input(name: &str) -> bool {
    name.to_lowercase().contains("cable input")
}

/// Any way into the cable. It has two, "CABLE Input" and "CABLE In 16ch", and
/// whatever plays on either of them reaches friends.
pub fn leads_to_cable(name: &str) -> bool {
    is_cable_input(name) || name.to_lowercase().contains("cable in 16ch")
}

/// The far end of the cable. Using it as the microphone would loop forever.
pub fn is_cable_output(name: &str) -> bool {
    name.to_lowercase().contains("cable output")
}

pub struct Engine {
    choices: mpsc::Sender<Choices>,
    status: Arc<Mutex<Status>>,
}

impl Engine {
    pub fn start(controller: Arc<Controller>, choices: Choices) -> Self {
        let (sender, receiver) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let worker = Worker {
            controller,
            status: status.clone(),
            choices,
            output: None,
            mic: None,
            monitor: None,
        };
        thread::spawn(move || worker.run(receiver));
        Self { choices: sender, status }
    }

    pub fn choose(&self, choices: Choices) {
        let _ = self.choices.send(choices);
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
}

struct Open {
    device_id: String,
    failed: Arc<AtomicBool>,
    _stream: Stream,
}

impl Open {
    fn works_on(open: &Option<Self>, id: &str) -> bool {
        open.as_ref().is_some_and(|o| o.device_id == id && !o.failed.load(Relaxed))
    }
}

struct Found {
    info: DeviceInfo,
    device: Device,
}

struct Worker {
    controller: Arc<Controller>,
    status: Arc<Mutex<Status>>,
    choices: Choices,
    output: Option<Open>,
    mic: Option<Open>,
    monitor: Option<Open>,
}

impl Worker {
    fn run(mut self, choices: mpsc::Receiver<Choices>) {
        let mut scanned: Option<Instant> = None;
        loop {
            let failed = [&self.output, &self.mic, &self.monitor]
                .into_iter()
                .flatten()
                .any(|open| open.failed.load(Relaxed));
            if failed || scanned.is_none_or(|at| at.elapsed() > RESCAN) {
                self.update();
                scanned = Some(Instant::now());
            }
            self.controller.sinks.lock().unwrap().collect();
            match choices.recv_timeout(TICK) {
                Ok(new) => {
                    self.choices = choices.try_iter().last().unwrap_or(new);
                    scanned = None;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Compares what should be open with what is, and fixes the difference.
    fn update(&mut self) {
        let host = cpal::default_host();
        let outputs = list(host.output_devices());
        let inputs: Vec<Found> = list(host.input_devices())
            .into_iter()
            .filter(|d| !is_cable_output(&d.info.name))
            .collect();
        let default_id = |device: Option<Device>| Some(device?.id().ok()?.to_string());

        let output = match &self.choices.output {
            Selection::Auto => match outputs.iter().find(|d| is_cable_input(&d.info.name)) {
                Some(found) => Ok(Some(found)),
                None => Err("VB-CABLE is not installed".to_owned()),
            },
            choice => pick(choice, &outputs, None),
        };
        let mic = pick(&self.choices.mic, &inputs, default_id(host.default_input_device()));
        let monitor =
            pick(&self.choices.monitor, &outputs, default_id(host.default_output_device()));
        let monitor = match (&output, monitor) {
            (Ok(Some(output)), Ok(Some(monitor))) if output.info.id == monitor.info.id => {
                Err("This is already the output to games. Pick your headphones here".to_owned())
            }
            (Ok(Some(output)), Ok(Some(monitor)))
                if leads_to_cable(&output.info.name) && leads_to_cable(&monitor.info.name) =>
            {
                Err("This leads to your friends too. Pick your headphones here".to_owned())
            }
            (_, monitor) => monitor,
        };

        let (output, mic) = self.open_output_and_mic(output, mic);
        let monitor = self.open_monitor(monitor);
        *self.status.lock().unwrap() = Status {
            scanned: true,
            outputs: outputs.into_iter().map(|d| d.info).collect(),
            inputs: inputs.into_iter().map(|d| d.info).collect(),
            output,
            mic,
            monitor,
        };
    }

    /// These two open together, since the output's mixer owns the mic queue.
    fn open_output_and_mic(
        &mut self,
        output: Result<Option<&Found>, String>,
        mic: Result<Option<&Found>, String>,
    ) -> (Slot, Slot) {
        let output = match output {
            Ok(Some(found)) => found,
            other => {
                self.close_output();
                let slot = other.map_or_else(Slot::Problem, |_| Slot::Off);
                let mic = match mic {
                    Err(e) => Slot::Problem(e),
                    Ok(Some(_)) if slot != Slot::Off => {
                        Slot::Problem("Waiting for the output to games".into())
                    }
                    Ok(_) => Slot::Off,
                };
                return (slot, mic);
            }
        };
        let output_works = Open::works_on(&self.output, &output.info.id);
        if !output_works {
            self.close_output();
        }
        let mut reader = None;
        let mic_slot = match mic {
            Ok(Some(found)) if Open::works_on(&self.mic, &found.info.id) => {
                Slot::Open(found.info.name.clone())
            }
            wanted => {
                self.mic = None;
                match wanted {
                    Ok(Some(found)) => match open_mic(found) {
                        Ok((open, mic_reader)) => {
                            self.mic = Some(open);
                            reader = Some(mic_reader);
                            Slot::Open(found.info.name.clone())
                        }
                        Err(e) => Slot::Problem(explain(&e)),
                    },
                    Ok(None) => Slot::Off,
                    Err(e) => Slot::Problem(e),
                }
            }
        };
        // Without a new microphone to attach, a working output is left alone,
        // so that a broken microphone never interrupts sounds.
        if output_works && reader.is_none() {
            return (Slot::Open(output.info.name.clone()), mic_slot);
        }
        self.controller.sinks.lock().unwrap().output = None;
        self.output = None;

        let (mixer, sink) = Mixer::new(Role::Output, self.controller.levels.clone(), reader);
        match open_output(output, mixer) {
            Ok(open) => {
                self.output = Some(open);
                self.controller.sinks.lock().unwrap().output = Some(sink);
                (Slot::Open(output.info.name.clone()), mic_slot)
            }
            Err(e) => {
                self.mic = None;
                (Slot::Problem(explain(&e)), mic_slot)
            }
        }
    }

    fn close_output(&mut self) {
        self.controller.sinks.lock().unwrap().output = None;
        self.output = None;
        self.mic = None;
        self.controller.levels.mic_peak.set(0.0);
        self.controller.levels.output_peak.set(0.0);
    }

    fn open_monitor(&mut self, monitor: Result<Option<&Found>, String>) -> Slot {
        if let Ok(Some(found)) = &monitor
            && Open::works_on(&self.monitor, &found.info.id)
        {
            return Slot::Open(found.info.name.clone());
        }
        self.controller.sinks.lock().unwrap().monitor = None;
        self.monitor = None;
        let found = match monitor {
            Ok(Some(found)) => found,
            Ok(None) => return Slot::Off,
            Err(e) => return Slot::Problem(e),
        };
        let (mixer, sink) = Mixer::new(Role::Monitor, self.controller.levels.clone(), None);
        match open_output(found, mixer) {
            Ok(open) => {
                self.monitor = Some(open);
                self.controller.sinks.lock().unwrap().monitor = Some(sink);
                Slot::Open(found.info.name.clone())
            }
            Err(e) => Slot::Problem(explain(&e)),
        }
    }
}

fn list(devices: Result<impl Iterator<Item = Device>, cpal::Error>) -> Vec<Found> {
    let mut found: Vec<Found> = devices
        .into_iter()
        .flatten()
        .filter_map(|device| {
            let info = DeviceInfo {
                id: device.id().ok()?.to_string(),
                name: device.description().ok()?.name().to_owned(),
            };
            Some(Found { info, device })
        })
        .collect();
    found.sort_by(|a, b| a.info.name.cmp(&b.info.name));
    found
}

fn pick<'a>(
    choice: &Selection,
    devices: &'a [Found],
    default_id: Option<String>,
) -> Result<Option<&'a Found>, String> {
    match choice {
        Selection::Off => Ok(None),
        Selection::Auto => devices
            .iter()
            .find(|d| Some(&d.info.id) == default_id.as_ref())
            .map(Some)
            .ok_or_else(|| "No suitable Windows default device. Pick one here".to_owned()),
        Selection::Device { id, name } => devices
            .iter()
            .find(|d| d.info.id == *id)
            .map(Some)
            .ok_or_else(|| format!("{name} is not connected")),
    }
}

fn explain(error: &cpal::Error) -> String {
    match error.kind() {
        ErrorKind::PermissionDenied => {
            "Windows blocked access. Check Settings > Privacy & security > Microphone".into()
        }
        ErrorKind::DeviceBusy => "Another app has exclusive use of this device".into(),
        _ => format!("Could not open the device: {error}"),
    }
}

/// Marks the stream as failed, unless the error is one it recovers from.
fn on_error(failed: &Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    let failed = failed.clone();
    move |error| {
        if !matches!(
            error.kind(),
            ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
        ) {
            failed.store(true, Relaxed);
        }
    }
}

fn open_output(found: &Found, mut mixer: Mixer) -> Result<Open, cpal::Error> {
    let failed = Arc::new(AtomicBool::new(false));
    let config =
        StreamConfig { channels: 2, sample_rate: SAMPLE_RATE, buffer_size: BufferSize::Default };
    let stream = found.device.build_output_stream(
        config,
        move |out: &mut [f32], _: &_| mixer.render(out),
        on_error(&failed),
        OPEN_TIMEOUT,
    )?;
    stream.play()?;
    Ok(Open { device_id: found.info.id.clone(), failed, _stream: stream })
}

fn open_mic(found: &Found) -> Result<(Open, MicReader), cpal::Error> {
    let supported = found.device.default_input_config()?;
    let (producer, reader) = MicReader::new(supported.sample_rate());
    let failed = Arc::new(AtomicBool::new(false));
    let config = supported.config();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => capture::<f32>(&found.device, config, producer, &failed),
        SampleFormat::I16 => capture::<i16>(&found.device, config, producer, &failed),
        SampleFormat::I24 => capture::<cpal::I24>(&found.device, config, producer, &failed),
        SampleFormat::I32 => capture::<i32>(&found.device, config, producer, &failed),
        SampleFormat::U8 => capture::<u8>(&found.device, config, producer, &failed),
        other => Err(cpal::Error::with_message(
            ErrorKind::UnsupportedConfig,
            format!("unsupported sample format {other}"),
        )),
    }?;
    stream.play()?;
    Ok((Open { device_id: found.info.id.clone(), failed, _stream: stream }, reader))
}

fn capture<T>(
    device: &Device,
    config: StreamConfig,
    mut producer: Producer<f32>,
    failed: &Arc<AtomicBool>,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    device.build_input_stream(
        config,
        move |data: &[T], _: &_| {
            for frame in data.chunks_exact(channels) {
                let sum: f32 = frame.iter().map(|s| f32::from_sample_(*s)).sum();
                // When full the output has stalled, and will skip ahead later.
                let _ = producer.push(sum / channels as f32);
            }
        },
        on_error(failed),
        OPEN_TIMEOUT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_the_ends_of_the_cable() {
        let input = "CABLE Input (VB-Audio Virtual Cable)";
        let wide_input = "CABLE In 16ch (VB-Audio Virtual Cable)";
        let output = "CABLE Output (VB-Audio Virtual Cable)";
        assert!(is_cable_input(input) && !is_cable_input(wide_input) && !is_cable_input(output));
        assert!(leads_to_cable(input) && leads_to_cable(wide_input) && !leads_to_cable(output));
        assert!(is_cable_output(output) && !is_cable_output(input));
        assert!(!leads_to_cable("Speakers (USB Headset)"));
    }

    /// Needs real hardware: `cargo test -- --ignored --nocapture devices`
    #[test]
    #[ignore = "uses the audio devices of this computer"]
    fn devices_open_and_run() {
        let controller = Arc::new(Controller::default());
        // Silent, so it can run without disturbing anyone.
        controller.levels.sounds.set(0.0);
        controller.levels.monitor.set(0.0);
        controller.levels.mic.set(0.0);
        let host = cpal::default_host();
        let default = host.default_output_device().expect("no output device");
        // Standing in for the cable: the default output, with the monitor off.
        let output = Selection::Device {
            id: default.id().unwrap().to_string(),
            name: default.description().unwrap().name().to_owned(),
        };
        let engine = Engine::start(
            controller.clone(),
            Choices { output: output.clone(), mic: Selection::Auto, monitor: Selection::Off },
        );
        thread::sleep(Duration::from_secs(2));
        let status = engine.status();
        println!("outputs: {:#?}\ninputs: {:#?}", status.outputs, status.inputs);
        println!("output: {:?}\nmic: {:?}", status.output, status.mic);
        assert!(matches!(status.output, Slot::Open(_)));

        // A one second sound must finish in about a second of real time.
        let samples = vec![1000; SAMPLE_RATE as usize * 2];
        controller.set_clip(1, Arc::new(crate::audio::mixer::Clip { samples }));
        controller.perform(crate::controller::Action::Toggle(1));
        let started = Instant::now();
        while controller.is_playing(1) {
            assert!(started.elapsed() < Duration::from_secs(3), "the sound never finished");
            thread::sleep(Duration::from_millis(10));
        }
        println!("one second of sound took {:?}", started.elapsed());
        assert!(started.elapsed() > Duration::from_millis(800));

        engine.choose(Choices { output: output.clone(), mic: Selection::Off, monitor: output });
        thread::sleep(Duration::from_secs(1));
        let status = engine.status();
        assert_eq!(status.mic, Slot::Off);
        assert!(matches!(status.monitor, Slot::Problem(_)), "same device used twice");
    }
}
