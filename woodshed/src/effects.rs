//! The basic effects of the mixer. Each works on a whole stereo buffer at
//! once: projects are mixed down offline, not in real time.

use serde::{Deserialize, Serialize};

pub type Frame = [f32; 2];

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug)]
pub enum Effect {
    Gain { db: f32 },
    /// Low shelf at 150 Hz, a peak at `mid_hz`, high shelf at 6 kHz.
    Eq { low_db: f32, mid_db: f32, mid_hz: f32, high_db: f32 },
    /// A high-pass and a low-pass; either is off at the end of its range.
    Filter { highpass_hz: f32, lowpass_hz: f32 },
    Compressor { threshold_db: f32, ratio: f32, attack_ms: f32, release_ms: f32, makeup_db: f32 },
    Delay { time_ms: f32, feedback: f32, mix: f32 },
    Reverb { size: f32, damping: f32, mix: f32 },
}

/// One knob of an effect, for building its controls.
pub struct Param<'a> {
    pub name: &'static str,
    pub value: &'a mut f32,
    pub range: std::ops::RangeInclusive<f32>,
    pub unit: &'static str,
    pub logarithmic: bool,
}

impl Effect {
    /// One of each, with useful starting values.
    pub const KINDS: [Effect; 6] = [
        Effect::Eq { low_db: 0.0, mid_db: 0.0, mid_hz: 1000.0, high_db: 0.0 },
        Effect::Filter { highpass_hz: 80.0, lowpass_hz: 20000.0 },
        Effect::Compressor { threshold_db: -18.0, ratio: 3.0, attack_ms: 10.0, release_ms: 150.0, makeup_db: 0.0 },
        Effect::Delay { time_ms: 350.0, feedback: 0.35, mix: 0.25 },
        Effect::Reverb { size: 0.6, damping: 0.4, mix: 0.25 },
        Effect::Gain { db: 0.0 },
    ];

    pub fn name(&self) -> &'static str {
        match self {
            Effect::Gain { .. } => "Gain",
            Effect::Eq { .. } => "EQ",
            Effect::Filter { .. } => "Filter",
            Effect::Compressor { .. } => "Compressor",
            Effect::Delay { .. } => "Delay",
            Effect::Reverb { .. } => "Reverb",
        }
    }

    /// Whether sound carries on after the input stops.
    pub fn has_tail(&self) -> bool {
        matches!(self, Effect::Delay { .. } | Effect::Reverb { .. })
    }

    pub fn params(&mut self) -> Vec<Param<'_>> {
        let p = |name, value, range, unit, logarithmic| Param { name, value, range, unit, logarithmic };
        match self {
            Effect::Gain { db } => vec![p("gain", db, -24.0..=24.0, " dB", false)],
            Effect::Eq { low_db, mid_db, mid_hz, high_db } => vec![
                p("low", low_db, -15.0..=15.0, " dB", false),
                p("mid", mid_db, -15.0..=15.0, " dB", false),
                p("mid at", mid_hz, 200.0..=5000.0, " Hz", true),
                p("high", high_db, -15.0..=15.0, " dB", false),
            ],
            Effect::Filter { highpass_hz, lowpass_hz } => vec![
                p("high-pass", highpass_hz, 20.0..=2000.0, " Hz", true),
                p("low-pass", lowpass_hz, 200.0..=20000.0, " Hz", true),
            ],
            Effect::Compressor { threshold_db, ratio, attack_ms, release_ms, makeup_db } => vec![
                p("threshold", threshold_db, -50.0..=0.0, " dB", false),
                p("ratio", ratio, 1.0..=20.0, ":1", true),
                p("attack", attack_ms, 0.5..=100.0, " ms", true),
                p("release", release_ms, 20.0..=1000.0, " ms", true),
                p("make-up", makeup_db, 0.0..=24.0, " dB", false),
            ],
            Effect::Delay { time_ms, feedback, mix } => vec![
                p("time", time_ms, 10.0..=1500.0, " ms", true),
                p("feedback", feedback, 0.0..=0.9, "", false),
                p("mix", mix, 0.0..=1.0, "", false),
            ],
            Effect::Reverb { size, damping, mix } => vec![
                p("size", size, 0.0..=1.0, "", false),
                p("damping", damping, 0.0..=1.0, "", false),
                p("mix", mix, 0.0..=1.0, "", false),
            ],
        }
    }

    /// Run a whole buffer through the effect, starting from silence.
    pub fn process(&self, buf: &mut [Frame], sample_rate: u32) {
        Processor::new(self, sample_rate).process(buf);
    }
}

/// An effect at work on a stream: its settings plus whatever it remembers
/// from one block to the next (filter state, echoes, reverb tails).
pub struct Processor {
    effect: Effect,
    sample_rate: f32,
    state: State,
}

enum State {
    Gain(f32),
    /// Filters to run, each with whether it is doing anything.
    Filters(Vec<(Biquad, bool)>),
    Compressor { attack: f32, release: f32, makeup: f32, envelope: f32 },
    Delay { line: Vec<Frame>, at: usize },
    Reverb(Box<[Tank; 2]>),
}

impl Processor {
    pub fn new(effect: &Effect, sample_rate: u32) -> Processor {
        let sr = sample_rate as f32;
        let state = match *effect {
            Effect::Gain { .. } => State::Gain(1.0),
            Effect::Eq { .. } => State::Filters(vec![(Biquad::default(), false); 3]),
            Effect::Filter { .. } => State::Filters(vec![(Biquad::default(), false); 2]),
            Effect::Compressor { .. } => State::Compressor { attack: 0.0, release: 0.0, makeup: 1.0, envelope: 0.0 },
            Effect::Delay { time_ms, .. } => State::Delay { line: vec![[0.0; 2]; delay_frames(time_ms, sr)], at: 0 },
            Effect::Reverb { .. } => State::Reverb(Box::new([Tank::new(sr, 1.0), Tank::new(sr, 1.03)])),
        };
        let mut processor = Processor { effect: *effect, sample_rate: sr, state };
        processor.configure();
        processor
    }

    /// Whether this processor can carry on as `effect` with new settings.
    pub fn is_kind(&self, effect: &Effect) -> bool {
        self.effect.name() == effect.name()
    }

    /// Take new settings, keeping what is ringing. (The effect must be of
    /// the same kind.)
    pub fn set(&mut self, effect: &Effect) {
        if self.effect != *effect {
            self.effect = *effect;
            self.configure();
        }
    }

    fn configure(&mut self) {
        let sr = self.sample_rate;
        match (&mut self.state, self.effect) {
            (State::Gain(gain), Effect::Gain { db }) => *gain = db_to_gain(db),
            (State::Filters(filters), Effect::Eq { low_db, mid_db, mid_hz, high_db }) => {
                filters[0].0.set(Biquad::shelf(150.0, low_db, sr, false));
                filters[1].0.set(Biquad::peak(mid_hz, 0.9, mid_db, sr));
                filters[2].0.set(Biquad::shelf(6000.0, high_db, sr, true));
                for (filter, db) in filters.iter_mut().zip([low_db, mid_db, high_db]) {
                    filter.1 = db != 0.0;
                }
            }
            (State::Filters(filters), Effect::Filter { highpass_hz, lowpass_hz }) => {
                filters[0].0.set(Biquad::highpass(highpass_hz, sr));
                filters[0].1 = highpass_hz > 20.5;
                filters[1].0.set(Biquad::lowpass(lowpass_hz, sr));
                filters[1].1 = lowpass_hz < 19999.0 && lowpass_hz < sr * 0.49;
            }
            (State::Compressor { attack, release, makeup, .. }, Effect::Compressor { attack_ms, release_ms, makeup_db, .. }) => {
                let coefficient = |ms: f32| (-1.0 / (ms.max(0.1) * 0.001 * sr)).exp();
                (*attack, *release, *makeup) = (coefficient(attack_ms), coefficient(release_ms), db_to_gain(makeup_db));
            }
            (State::Delay { line, at }, Effect::Delay { time_ms, .. }) => {
                let frames = delay_frames(time_ms, sr);
                if frames != line.len() {
                    // A new delay time starts with an empty line.
                    *line = vec![[0.0; 2]; frames];
                    *at = 0;
                }
            }
            _ => {}
        }
    }

    pub fn process(&mut self, buf: &mut [Frame]) {
        match (&mut self.state, self.effect) {
            (State::Gain(gain), _) => buf.iter_mut().for_each(|f| *f = [f[0] * *gain, f[1] * *gain]),
            (State::Filters(filters), _) => filters.iter_mut().filter(|f| f.1).for_each(|f| f.0.run(buf)),
            (State::Compressor { attack, release, makeup, envelope }, Effect::Compressor { threshold_db, ratio, .. }) => {
                let slope = 1.0 - 1.0 / ratio.max(1.0);
                for f in buf.iter_mut() {
                    let level = f[0].abs().max(f[1].abs());
                    let c = if level > *envelope { *attack } else { *release };
                    *envelope = level + (*envelope - level) * c;
                    let over = 20.0 * envelope.max(1e-6).log10() - threshold_db;
                    let gain = if over > 0.0 { db_to_gain(-over * slope) * *makeup } else { *makeup };
                    *f = [f[0] * gain, f[1] * gain];
                }
            }
            (State::Delay { line, at }, Effect::Delay { feedback, mix, .. }) => {
                for f in buf.iter_mut() {
                    let slot = &mut line[*at];
                    let echo = *slot;
                    *slot = [f[0] + echo[0] * feedback, f[1] + echo[1] * feedback];
                    *f = [f[0] + echo[0] * mix, f[1] + echo[1] * mix];
                    *at = (*at + 1) % line.len();
                }
            }
            (State::Reverb(tanks), Effect::Reverb { size, damping, mix }) => {
                let feedback = 0.7 + 0.28 * size.clamp(0.0, 1.0);
                let damp = damping.clamp(0.0, 1.0) * 0.6;
                for (ch, tank) in tanks.iter_mut().enumerate() {
                    for f in buf.iter_mut() {
                        f[ch] = f[ch] * (1.0 - mix * 0.5) + tank.next(f[ch], feedback, damp) * mix;
                    }
                }
            }
            _ => {}
        }
    }
}

fn delay_frames(time_ms: f32, sr: f32) -> usize {
    ((time_ms * 0.001 * sr) as usize).max(1)
}

/// A second-order filter (the "Audio EQ Cookbook" forms) and its state.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    /// Transposed direct form II state, per channel.
    z: [[f32; 2]; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 3]) -> Biquad {
        Biquad { b: b.map(|x| x / a[0]), a: [a[1] / a[0], a[2] / a[0]], z: [[0.0; 2]; 2] }
    }

    /// Take another filter's coefficients, keeping this one's state.
    fn set(&mut self, other: Biquad) {
        (self.b, self.a) = (other.b, other.a);
    }

    fn angle(hz: f32, sr: f32) -> (f32, f32) {
        let w = std::f32::consts::TAU * (hz / sr).min(0.49);
        (w.cos(), w.sin())
    }

    fn lowpass(hz: f32, sr: f32) -> Biquad {
        let (cos, sin) = Self::angle(hz, sr);
        let alpha = sin / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        Biquad::new([(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    fn highpass(hz: f32, sr: f32) -> Biquad {
        let (cos, sin) = Self::angle(hz, sr);
        let alpha = sin / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        Biquad::new([(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    fn peak(hz: f32, q: f32, db: f32, sr: f32) -> Biquad {
        let (cos, sin) = Self::angle(hz, sr);
        let (a, alpha) = (10f32.powf(db / 40.0), sin / (2.0 * q));
        Biquad::new([1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a], [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a])
    }

    fn shelf(hz: f32, db: f32, sr: f32, high: bool) -> Biquad {
        let (cos, sin) = Self::angle(hz, sr);
        let a = 10f32.powf(db / 40.0);
        let beta = 2.0 * a.sqrt() * sin / 2.0 * std::f32::consts::SQRT_2;
        // The high shelf is the low shelf with the sign of the cosine terms flipped.
        let s = if high { -1.0 } else { 1.0 };
        let b = [
            a * ((a + 1.0) - s * (a - 1.0) * cos + beta),
            s * 2.0 * a * ((a - 1.0) - s * (a + 1.0) * cos),
            a * ((a + 1.0) - s * (a - 1.0) * cos - beta),
        ];
        let a = [(a + 1.0) + s * (a - 1.0) * cos + beta, s * -2.0 * ((a - 1.0) + s * (a + 1.0) * cos), (a + 1.0) + s * (a - 1.0) * cos - beta];
        Biquad::new(b, a)
    }

    fn run(&mut self, buf: &mut [Frame]) {
        for f in buf.iter_mut() {
            for (x, z) in f.iter_mut().zip(&mut self.z) {
                let y = self.b[0] * *x + z[0];
                z[0] = self.b[1] * *x - self.a[0] * y + z[1];
                z[1] = self.b[2] * *x - self.a[1] * y;
                *x = y;
            }
        }
    }
}

/// One channel of a small Schroeder reverb: four damped comb filters into
/// two all-passes. `spread` lengthens the lines a little, to differ
/// between left and right.
struct Tank {
    /// Each comb: its line, where it is in it, and its damping filter's state.
    combs: [(Vec<f32>, usize, f32); 4],
    allpasses: [(Vec<f32>, usize); 2],
}

impl Tank {
    fn new(sr: f32, spread: f32) -> Tank {
        let line = |seconds: f32| vec![0.0; ((seconds * spread * sr) as usize).max(1)];
        Tank {
            combs: [0.0297, 0.0371, 0.0411, 0.0437].map(|s| (line(s), 0, 0.0)),
            allpasses: [0.005, 0.0017].map(|s| (line(s), 0)),
        }
    }

    fn next(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let mut wet = 0.0;
        for (line, at, low) in &mut self.combs {
            let out = line[*at];
            *low = out + (*low - out) * damp;
            line[*at] = x + *low * feedback;
            *at = (*at + 1) % line.len();
            wet += out;
        }
        wet *= 0.25;
        for (line, at) in &mut self.allpasses {
            let delayed = line[*at];
            line[*at] = wet + delayed * 0.5;
            *at = (*at + 1) % line.len();
            wet = delayed - wet * 0.5;
        }
        wet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, amp: f32, n: usize) -> Vec<Frame> {
        (0..n).map(|i| [(std::f32::consts::TAU * hz * i as f32 / 48000.0).sin() * amp; 2]).collect()
    }

    fn peak(buf: &[Frame]) -> f32 {
        buf.iter().map(|f| f[0].abs()).fold(0.0, f32::max)
    }

    #[test]
    fn filters_and_eq_shape_the_spectrum() {
        let level = |effect: Effect, hz: f32| {
            let mut buf = sine(hz, 0.5, 48000);
            effect.process(&mut buf, 48000);
            20.0 * (peak(&buf[24000..]) / 0.5).log10()
        };
        let filter = Effect::Filter { highpass_hz: 1000.0, lowpass_hz: 20000.0 };
        assert!(level(filter, 100.0) < -30.0 && level(filter, 5000.0).abs() < 0.5);
        let filter = Effect::Filter { highpass_hz: 20.0, lowpass_hz: 500.0 };
        assert!(level(filter, 5000.0) < -30.0 && level(filter, 50.0).abs() < 0.5);
        let eq = Effect::Eq { low_db: 6.0, mid_db: -9.0, mid_hz: 1000.0, high_db: 3.0 };
        assert!((level(eq, 30.0) - 6.0).abs() < 1.0, "low {}", level(eq, 30.0));
        assert!((level(eq, 1000.0) + 9.0).abs() < 1.0, "mid {}", level(eq, 1000.0));
        assert!((level(eq, 16000.0) - 3.0).abs() < 1.0, "high {}", level(eq, 16000.0));
        assert!((level(Effect::Gain { db: -6.0 }, 440.0) + 6.0).abs() < 0.1);
    }

    #[test]
    fn processing_in_blocks_matches_one_pass_and_settings_change_live() {
        for effect in Effect::KINDS {
            let mut whole = sine(300.0, 0.8, 20000);
            effect.process(&mut whole, 48000);
            let mut blocks = sine(300.0, 0.8, 20000);
            let mut processor = Processor::new(&effect, 48000);
            blocks.chunks_mut(257).for_each(|block| processor.process(block));
            assert_eq!(whole, blocks, "{}", effect.name());
        }
        // Turning a gain down mid-stream takes effect without a restart.
        let mut processor = Processor::new(&Effect::Gain { db: 0.0 }, 48000);
        let mut buf = [[1.0; 2]; 4];
        processor.process(&mut buf[..2]);
        assert!(processor.is_kind(&Effect::Gain { db: -6.0 }) && !processor.is_kind(&Effect::KINDS[0]));
        processor.set(&Effect::Gain { db: -20.0 });
        processor.process(&mut buf[2..]);
        assert!(buf[1][0] == 1.0 && (buf[3][0] - 0.1).abs() < 1e-6);
    }

    #[test]
    fn compressor_delay_and_reverb() {
        // 12 dB over the threshold at 4:1 comes out 3 dB over.
        let mut buf = sine(440.0, 1.0, 48000);
        Effect::Compressor { threshold_db: -12.0, ratio: 4.0, attack_ms: 1.0, release_ms: 100.0, makeup_db: 0.0 }.process(&mut buf, 48000);
        let db = 20.0 * peak(&buf[24000..]).log10();
        assert!((db + 9.0).abs() < 1.0, "compressed to {db}");
        // A click comes back after the delay time, quieter each time.
        let mut buf = vec![[0.0; 2]; 48000];
        buf[0] = [1.0; 2];
        Effect::Delay { time_ms: 100.0, feedback: 0.5, mix: 0.5 }.process(&mut buf, 48000);
        assert_eq!((buf[0][0], buf[4800][0], buf[9600][0]), (1.0, 0.5, 0.25));
        assert_eq!(buf[4000][0], 0.0);
        // A reverb rings on after a click, and dies away.
        let mut buf = vec![[0.0; 2]; 96000];
        buf[0] = [1.0; 2];
        Effect::Reverb { size: 0.5, damping: 0.5, mix: 0.5 }.process(&mut buf, 48000);
        let (early, late) = (peak(&buf[4800..24000]), peak(&buf[80000..]));
        assert!(early > 0.01 && late < early * 0.2, "early {early} late {late}");
    }
}
