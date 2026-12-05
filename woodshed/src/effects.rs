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

    pub fn process(&self, buf: &mut [Frame], sample_rate: u32) {
        let sr = sample_rate as f32;
        match *self {
            Effect::Gain { db } => {
                let gain = db_to_gain(db);
                buf.iter_mut().for_each(|f| *f = [f[0] * gain, f[1] * gain]);
            }
            Effect::Eq { low_db, mid_db, mid_hz, high_db } => {
                for (biquad, db) in [
                    (Biquad::low_shelf(150.0, low_db, sr), low_db),
                    (Biquad::peak(mid_hz, 0.9, mid_db, sr), mid_db),
                    (Biquad::high_shelf(6000.0, high_db, sr), high_db),
                ] {
                    if db != 0.0 {
                        biquad.run(buf);
                    }
                }
            }
            Effect::Filter { highpass_hz, lowpass_hz } => {
                if highpass_hz > 20.5 {
                    Biquad::highpass(highpass_hz, sr).run(buf);
                }
                if lowpass_hz < 19999.0 && lowpass_hz < sr * 0.49 {
                    Biquad::lowpass(lowpass_hz, sr).run(buf);
                }
            }
            Effect::Compressor { threshold_db, ratio, attack_ms, release_ms, makeup_db } => {
                let coefficient = |ms: f32| (-1.0 / (ms.max(0.1) * 0.001 * sr)).exp();
                let (attack, release) = (coefficient(attack_ms), coefficient(release_ms));
                let makeup = db_to_gain(makeup_db);
                let mut envelope = 0.0f32;
                for f in buf.iter_mut() {
                    let level = f[0].abs().max(f[1].abs());
                    let c = if level > envelope { attack } else { release };
                    envelope = level + (envelope - level) * c;
                    let over = 20.0 * envelope.max(1e-6).log10() - threshold_db;
                    let gain = if over > 0.0 { db_to_gain(-over * (1.0 - 1.0 / ratio.max(1.0))) } else { 1.0 };
                    *f = [f[0] * gain * makeup, f[1] * gain * makeup];
                }
            }
            Effect::Delay { time_ms, feedback, mix } => {
                let n = ((time_ms * 0.001 * sr) as usize).max(1);
                let mut line = vec![[0.0f32; 2]; n];
                for (i, f) in buf.iter_mut().enumerate() {
                    let slot = &mut line[i % n];
                    let echo = *slot;
                    *slot = [f[0] + echo[0] * feedback, f[1] + echo[1] * feedback];
                    *f = [f[0] + echo[0] * mix, f[1] + echo[1] * mix];
                }
            }
            Effect::Reverb { size, damping, mix } => reverb(buf, sr, size, damping, mix),
        }
    }
}

/// A second-order filter (the "Audio EQ Cookbook" forms).
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 3]) -> Biquad {
        Biquad { b: b.map(|x| x / a[0]), a: [a[1] / a[0], a[2] / a[0]] }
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

    fn low_shelf(hz: f32, db: f32, sr: f32) -> Biquad {
        Self::shelf(hz, db, sr, false)
    }

    fn high_shelf(hz: f32, db: f32, sr: f32) -> Biquad {
        Self::shelf(hz, db, sr, true)
    }

    fn run(&self, buf: &mut [Frame]) {
        // Transposed direct form II, one state pair per channel.
        let mut z = [[0.0f32; 2]; 2];
        for f in buf.iter_mut() {
            for (x, z) in f.iter_mut().zip(&mut z) {
                let y = self.b[0] * *x + z[0];
                z[0] = self.b[1] * *x - self.a[0] * y + z[1];
                z[1] = self.b[2] * *x - self.a[1] * y;
                *x = y;
            }
        }
    }
}

/// A small Schroeder reverb: four damped comb filters into two all-passes,
/// with slightly different lengths left and right.
fn reverb(buf: &mut [Frame], sr: f32, size: f32, damping: f32, mix: f32) {
    const COMBS: [f32; 4] = [0.0297, 0.0371, 0.0411, 0.0437];
    const ALLPASSES: [f32; 2] = [0.005, 0.0017];
    let feedback = 0.7 + 0.28 * size.clamp(0.0, 1.0);
    let damp = damping.clamp(0.0, 1.0) * 0.6;
    for ch in 0..2 {
        let spread = 1.0 + 0.03 * ch as f32;
        let mut combs: Vec<(Vec<f32>, f32)> =
            COMBS.iter().map(|s| (vec![0.0; ((s * spread * sr) as usize).max(1)], 0.0)).collect();
        let mut allpasses: Vec<Vec<f32>> = ALLPASSES.iter().map(|s| vec![0.0; ((s * spread * sr) as usize).max(1)]).collect();
        for (i, f) in buf.iter_mut().enumerate() {
            let x = f[ch];
            let mut wet = 0.0;
            for (line, low) in &mut combs {
                let n = line.len();
                let out = line[i % n];
                *low = out + (*low - out) * damp;
                line[i % n] = x + *low * feedback;
                wet += out;
            }
            wet *= 0.25;
            for line in &mut allpasses {
                let n = line.len();
                let delayed = line[i % n];
                line[i % n] = wet + delayed * 0.5;
                wet = delayed - wet * 0.5;
            }
            f[ch] = x * (1.0 - mix * 0.5) + wet * mix;
        }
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
