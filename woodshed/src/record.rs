//! Recording from audio inputs into memory. Every channel of a device is
//! kept, so each track can take the channels it is set to.

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde::{Deserialize, Serialize};

/// Which channels of its input device a track records.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Channels {
    /// A pair, starting at this channel (counted from 0).
    Stereo(u16),
    /// One channel, put on both sides.
    Mono(u16),
}

impl Default for Channels {
    fn default() -> Self {
        Channels::Stereo(0)
    }
}

impl Channels {
    pub fn label(self) -> String {
        match self {
            Channels::Stereo(first) => format!("{} + {} (stereo)", first + 1, first + 2),
            Channels::Mono(channel) => format!("{} (mono)", channel + 1),
        }
    }

    /// The choices a device with this many channels gives.
    pub fn choices(channels: u16) -> Vec<Channels> {
        (0..channels / 2).map(|pair| Channels::Stereo(pair * 2)).chain((0..channels).map(Channels::Mono)).collect()
    }

    /// Whether a device with this many channels has these.
    pub fn fits(self, channels: u16) -> bool {
        match self {
            Channels::Stereo(first) => first + 1 < channels,
            Channels::Mono(channel) => channel < channels,
        }
    }
}

/// An input device as offered in the list.
#[derive(Clone, PartialEq, Debug)]
pub struct Input {
    pub name: String,
    pub channels: u16,
    pub default: bool,
}

/// The input devices there are. (Asking can take a moment.)
pub fn inputs() -> Vec<Input> {
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|d| name(&d));
    let Ok(devices) = host.input_devices() else { return Vec::new() };
    devices
        .filter_map(|device| {
            let name = name(&device)?;
            let channels = device.default_input_config().ok()?.channels();
            Some(Input { default: Some(&name) == default.as_ref(), name, channels })
        })
        .collect()
}

fn name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_owned())
}

/// What a device recorded: every channel, interleaved.
pub struct Take {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl Take {
    /// The chosen channels as interleaved stereo. Channels the device
    /// turned out not to have fall back to its first ones.
    pub fn stereo(&self, channels: Channels) -> Vec<f32> {
        let n = self.channels.max(1) as usize;
        let (left, right) = match channels {
            Channels::Stereo(first) if (first as usize + 1) < n => (first as usize, first as usize + 1),
            Channels::Mono(channel) if (channel as usize) < n => (channel as usize, channel as usize),
            Channels::Stereo(_) => (0, 1 % n),
            Channels::Mono(_) => (0, 0),
        };
        self.samples.chunks_exact(n).flat_map(|frame| [frame[left], frame[right]]).collect()
    }
}

/// A recording in progress. Dropping it stops the input.
pub struct Recorder {
    _stream: cpal::Stream,
    capture: Arc<Mutex<Vec<f32>>>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl Recorder {
    /// Start recording from the named device, or the default one.
    pub fn start(device: Option<&str>) -> Result<Recorder, String> {
        #[cfg(target_os = "android")]
        if !crate::android::microphone_allowed() {
            return Err("Woodshed needs permission to use the microphone. Allow it, then record again".into());
        }
        let host = cpal::default_host();
        let device = match device {
            None => host.default_input_device().ok_or("No audio input device found")?,
            Some(wanted) => host
                .input_devices()
                .map_err(|e| format!("Cannot list audio inputs: {e}"))?
                .find(|d| name(d).as_deref() == Some(wanted))
                .ok_or_else(|| format!("The audio input \"{wanted}\" is not connected"))?,
        };
        let config = device.default_input_config().map_err(|e| format!("Audio input unavailable: {e}"))?;
        let capture = Arc::new(Mutex::new(Vec::new()));
        use cpal::SampleFormat as F;
        let stream = match config.sample_format() {
            F::F32 => build::<f32>(&device, &config, capture.clone()),
            F::I16 => build::<i16>(&device, &config, capture.clone()),
            F::U16 => build::<u16>(&device, &config, capture.clone()),
            F::I32 => build::<i32>(&device, &config, capture.clone()),
            F::U8 => build::<u8>(&device, &config, capture.clone()),
            other => return Err(format!("Unsupported audio input format {other}")),
        }
        .map_err(|e| format!("Cannot open audio input: {e}"))?;
        stream.play().map_err(|e| format!("Cannot start audio input: {e}"))?;
        Ok(Recorder { _stream: stream, capture, sample_rate: config.sample_rate(), channels: config.channels() })
    }

    /// Seconds recorded so far.
    pub fn seconds(&self) -> f64 {
        self.capture.lock().unwrap().len() as f64 / self.channels.max(1) as f64 / self.sample_rate as f64
    }

    /// Stop, and hand over what was recorded.
    pub fn finish(self) -> Take {
        let samples = std::mem::take(&mut *self.capture.lock().unwrap());
        Take { sample_rate: self.sample_rate, channels: self.channels, samples }
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::SupportedStreamConfig, capture: Arc<Mutex<Vec<f32>>>) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    device.build_input_stream(
        config.config(),
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            capture.lock().unwrap().extend(data.iter().map(|s| <f32 as cpal::FromSample<T>>::from_sample_(*s)));
        },
        |err| eprintln!("audio input error: {err}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_track_takes_its_own_channels() {
        // Two frames of a four-channel device.
        let take = Take { sample_rate: 48000, channels: 4, samples: vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8] };
        assert_eq!(take.stereo(Channels::Stereo(0)), [0.1, 0.2, 0.5, 0.6]);
        assert_eq!(take.stereo(Channels::Stereo(2)), [0.3, 0.4, 0.7, 0.8]);
        assert_eq!(take.stereo(Channels::Mono(3)), [0.4, 0.4, 0.8, 0.8]);
        // Channels the device does not have: its first ones instead.
        assert_eq!(take.stereo(Channels::Stereo(4)), [0.1, 0.2, 0.5, 0.6]);
        let mono = Take { sample_rate: 48000, channels: 1, samples: vec![0.1, 0.2] };
        assert_eq!(mono.stereo(Channels::Stereo(0)), [0.1, 0.1, 0.2, 0.2]);
        assert_eq!(mono.stereo(Channels::Mono(5)), [0.1, 0.1, 0.2, 0.2]);

        let labels: Vec<String> = Channels::choices(4).into_iter().map(Channels::label).collect();
        assert_eq!(labels, ["1 + 2 (stereo)", "3 + 4 (stereo)", "1 (mono)", "2 (mono)", "3 (mono)", "4 (mono)"]);
        assert_eq!(Channels::choices(1), [Channels::Mono(0)]);
        assert!(Channels::Stereo(2).fits(4) && !Channels::Stereo(2).fits(3) && Channels::Mono(2).fits(3));
    }
}
