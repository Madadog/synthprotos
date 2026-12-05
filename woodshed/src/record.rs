//! Recording from the default input device into memory.

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// A recording in progress. Dropping it stops the input.
pub struct Recorder {
    _stream: cpal::Stream,
    capture: Arc<Mutex<Capture>>,
    pub sample_rate: u32,
}

/// What has come in so far, as interleaved stereo.
#[derive(Default)]
struct Capture {
    samples: Vec<f32>,
    channels: usize,
}

impl Capture {
    /// Take in a block as the device delivers it: mono is put on both
    /// sides, and channels beyond the second are dropped.
    fn push(&mut self, block: impl Iterator<Item = f32>) {
        let channels = self.channels.max(1);
        let mut frame = [0.0f32; 2];
        for (i, sample) in block.enumerate() {
            match i % channels {
                0 => frame = [sample; 2],
                1 => frame[1] = sample,
                _ => {}
            }
            if i % channels == channels - 1 {
                self.samples.extend(frame);
            }
        }
    }
}

impl Recorder {
    pub fn start() -> Result<Recorder, String> {
        let device = cpal::default_host().default_input_device().ok_or("No audio input device found")?;
        let config = device.default_input_config().map_err(|e| format!("Audio input unavailable: {e}"))?;
        let capture = Arc::new(Mutex::new(Capture { samples: Vec::new(), channels: config.channels() as usize }));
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
        Ok(Recorder { _stream: stream, capture, sample_rate: config.sample_rate() })
    }

    /// Seconds recorded so far.
    pub fn seconds(&self) -> f64 {
        self.capture.lock().unwrap().samples.len() as f64 / 2.0 / self.sample_rate as f64
    }

    /// Stop, and hand over what was recorded as interleaved stereo.
    pub fn finish(self) -> Vec<f32> {
        std::mem::take(&mut self.capture.lock().unwrap().samples)
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::SupportedStreamConfig, capture: Arc<Mutex<Capture>>) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    device.build_input_stream(
        config.config(),
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            capture.lock().unwrap().push(data.iter().map(|s| <f32 as cpal::FromSample<T>>::from_sample_(*s)));
        },
        |err| eprintln!("audio input error: {err}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_makes_stereo_of_any_channel_count() {
        let take = |channels: usize, block: &[f32]| {
            let mut capture = Capture { samples: Vec::new(), channels };
            capture.push(block.iter().copied());
            capture.samples
        };
        assert_eq!(take(1, &[0.1, 0.2]), [0.1, 0.1, 0.2, 0.2]);
        assert_eq!(take(2, &[0.1, 0.2, 0.3, 0.4]), [0.1, 0.2, 0.3, 0.4]);
        assert_eq!(take(4, &[0.1, 0.2, 9.0, 9.0, 0.3, 0.4, 9.0, 9.0]), [0.1, 0.2, 0.3, 0.4]);
    }
}
