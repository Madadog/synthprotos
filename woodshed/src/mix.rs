//! The mixer. One piece of code, `Live`, turns a project into sound a
//! block at a time: the audio thread runs it to play the project as it
//! is being edited, and the mixdown runs it flat out over the whole
//! project, with the tracks shared out among threads.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::effects::{db_to_gain, Effect, Frame, Processor};
use crate::project::{new_media_path, Audio, Clip, Lane, Output, Pool, Project, Source, Strip};

/// Seconds added after the last clip when something rings on.
const TAIL: f64 = 3.0;
/// The mixdown is never shorter than this, so even an empty project plays.
const MIN_LENGTH: f64 = 1.0;
/// Frames mixed at a time while playing.
pub const BLOCK: usize = 256;
/// Frames mixed at a time for a mixdown.
const CHUNK: usize = 8192;
/// The master channel's id among the levels.
pub const MASTER: u64 = 0;

/// How long the mixdown is, seconds.
pub fn length(project: &Project) -> f64 {
    let rings = project.tracks.iter().map(|t| &t.strip).chain(project.buses.iter().map(|b| &b.strip)).any(Strip::has_tail);
    let tail = if rings || project.master.has_tail() { TAIL } else { 0.0 };
    (project.length() + tail).max(MIN_LENGTH)
}

/// Left and right gains of a fader and balance control.
fn gains(volume_db: f32, pan: f32) -> [f32; 2] {
    let gain = db_to_gain(volume_db);
    [gain * (1.0 - pan.max(0.0)), gain * (1.0 + pan.min(0.0))]
}

/// One effect of a channel. The processor may be missing between being
/// built and taking over from the mixer before it.
struct Fx {
    effect: Effect,
    enabled: bool,
    processor: Option<Processor>,
}

/// What tracks, buses and the master have in common: effects, then a
/// fader that glides to where it is set, and a meter.
struct Channel {
    id: u64,
    effects: Vec<Fx>,
    /// Left and right gain as set, and as reached so far.
    target: [f32; 2],
    gain: [f32; 2],
    peak: f32,
}

impl Channel {
    /// `before` is the same channel in the project the mixer being
    /// replaced was built from: effects it already runs are left to be
    /// taken over, with whatever is ringing in them.
    fn new(id: u64, effects: &[crate::project::Slot], target: [f32; 2], sample_rate: u32, before: Option<&Strip>) -> Channel {
        let effects = effects
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let running = before.and_then(|b| b.effects.get(i)).is_some_and(|b| b.effect.name() == slot.effect.name());
                let processor = (!running).then(|| Processor::new(&slot.effect, sample_rate));
                Fx { effect: slot.effect, enabled: slot.enabled, processor }
            })
            .collect();
        Channel { id, effects, target, gain: target, peak: 0.0 }
    }

    fn adopt(&mut self, old: &mut Channel, sample_rate: u32) {
        self.gain = old.gain;
        for (fx, was) in self.effects.iter_mut().zip(&mut old.effects) {
            if fx.processor.is_none() {
                fx.processor = was.processor.take().filter(|p| p.is_kind(&fx.effect));
            }
        }
        self.complete(sample_rate);
    }

    /// Make sure every effect has a processor, set as it should be.
    fn complete(&mut self, sample_rate: u32) {
        for fx in &mut self.effects {
            fx.processor.get_or_insert_with(|| Processor::new(&fx.effect, sample_rate)).set(&fx.effect);
        }
    }

    fn silent(&self) -> bool {
        self.target == [0.0; 2] && self.gain == [0.0; 2]
    }

    fn run(&mut self, buf: &mut [Frame]) {
        for fx in self.effects.iter_mut().filter(|fx| fx.enabled) {
            if let Some(processor) = &mut fx.processor {
                processor.process(buf);
            }
        }
        if self.gain == self.target {
            let [left, right] = self.gain;
            buf.iter_mut().for_each(|f| *f = [f[0] * left, f[1] * right]);
        } else {
            // Glide to the new setting over the block, so a moved fader does not click.
            let n = buf.len().max(1) as f32;
            let step = [(self.target[0] - self.gain[0]) / n, (self.target[1] - self.gain[1]) / n];
            for (i, f) in buf.iter_mut().enumerate() {
                let k = (i + 1) as f32;
                *f = [f[0] * (self.gain[0] + step[0] * k), f[1] * (self.gain[1] + step[1] * k)];
            }
            self.gain = self.target;
        }
        self.peak = buf.iter().fold(self.peak, |a, f| a.max(f[0].abs()).max(f[1].abs()));
    }
}

/// A clip, in frames.
struct Part {
    audio: Arc<Audio>,
    start: i64,
    offset: i64,
    frames: i64,
    gain: f32,
    /// Frames of the clip between the fades, where the gain is steady.
    plain: std::ops::Range<i64>,
    clip: Clip,
}

struct LiveTrack {
    channel: Channel,
    parts: Vec<Part>,
    /// The frames over which the track sounds.
    from: i64,
    until: i64,
    /// 0 for the master, or 1 + the index of a bus.
    out: usize,
    buf: Vec<Frame>,
    /// Whether `buf` holds anything for the block being mixed.
    active: bool,
}

impl LiveTrack {
    fn run(&mut self, pos: i64, n: usize, sr: f64) {
        self.active = pos < self.until && pos + n as i64 > self.from && !self.channel.silent();
        if !self.active {
            return;
        }
        self.buf.clear();
        self.buf.resize(n, [0.0; 2]);
        for part in &self.parts {
            let (a, b) = (pos.max(part.start), (pos + n as i64).min(part.start + part.frames));
            for frame in a..b {
                let i = frame - part.start;
                let g = if part.plain.contains(&i) { part.gain } else { part.gain * part.clip.fade_gain(i as f64 / sr) };
                let s = part.audio.stereo(part.offset + i);
                let out = &mut self.buf[(frame - pos) as usize];
                *out = [out[0] + s[0] * g, out[1] + s[1] * g];
            }
        }
        self.channel.run(&mut self.buf);
    }
}

/// A project ready to be played: every clip's audio to hand, every effect
/// with its state. Mixing a block neither allocates nor waits for anything
/// (but the disk, for streamed clips that are not yet read in).
pub struct Live {
    sample_rate: u32,
    frames: usize,
    tracks: Vec<LiveTrack>,
    buses: Vec<(Channel, Vec<Frame>)>,
    master: Channel,
}

impl Live {
    /// `before` is the project the mixer this one will replace was built
    /// from, if it is to `adopt` that one.
    pub fn build(project: &Project, pool: &Pool, before: Option<&Project>) -> Live {
        let rate = project.sample_rate;
        let sr = rate as f64;
        let any_solo = project.tracks.iter().any(|t| t.strip.solo) || project.buses.iter().any(|b| b.strip.solo);
        let tracks = project
            .tracks
            .iter()
            .map(|lane| {
                let bus = match lane.output {
                    Output::Bus(id) => project.buses.iter().position(|b| b.id == id),
                    Output::Master => None,
                };
                let vca = lane.vca.and_then(|id| project.vcas.iter().find(|v| v.id == id));
                let soloed = lane.strip.solo || bus.is_some_and(|b| project.buses[b].strip.solo);
                let muted = lane.strip.mute || vca.is_some_and(|v| v.mute) || (any_solo && !soloed);
                let target = if muted { [0.0; 2] } else { gains(lane.strip.volume_db + vca.map_or(0.0, |v| v.volume_db), lane.strip.pan) };
                let frozen = lane.frozen.as_deref().and_then(|p| pool.get(p));
                let (parts, effects, tail) = match frozen {
                    // A frozen track is its file, effects and all.
                    Some(source) => {
                        let frames = source.audio.frames() as i64;
                        (vec![Part { audio: source.audio.clone(), start: 0, offset: 0, frames, gain: 1.0, plain: 0..frames, clip: Clip::default() }], &[][..], 0.0)
                    }
                    None => (lane.clips.iter().filter_map(|clip| part(clip, pool, sr)).collect(), &lane.strip.effects[..], if lane.strip.has_tail() { TAIL } else { 0.0 }),
                };
                let from = parts.iter().map(|p| p.start).min().unwrap_or(0);
                let until = parts.iter().map(|p| p.start + p.frames).max().map_or(0, |end| end + (tail * sr) as i64);
                let before = before.and_then(|b| b.track(lane.id)).filter(|b| b.frozen.is_none()).map(|b| &b.strip);
                let channel = Channel::new(lane.id, effects, target, rate, before);
                LiveTrack { channel, parts, from, until, out: bus.map_or(0, |b| b + 1), buf: Vec::with_capacity(BLOCK), active: false }
            })
            .collect();
        let buses = project
            .buses
            .iter()
            .map(|bus| {
                let target = if bus.strip.mute { [0.0; 2] } else { gains(bus.strip.volume_db, bus.strip.pan) };
                let before = before.and_then(|b| b.buses.iter().find(|b| b.id == bus.id)).map(|b| &b.strip);
                (Channel::new(bus.id, &bus.strip.effects, target, rate, before), Vec::with_capacity(BLOCK))
            })
            .collect();
        let target = if project.master.mute { [0.0; 2] } else { gains(project.master.volume_db, project.master.pan) };
        let master = Channel::new(MASTER, &project.master.effects, target, rate, before.map(|b| &b.master));
        Live { sample_rate: rate, frames: (length(project) * sr).round() as usize, tracks, buses, master }
    }

    /// Take over from the mixer that was playing: its effects carry on
    /// with what is ringing in them, and the faders glide from where they
    /// were.
    pub fn adopt(&mut self, old: &mut Live) {
        let rate = self.sample_rate;
        for track in &mut self.tracks {
            match old.tracks.iter_mut().find(|t| t.channel.id == track.channel.id) {
                Some(was) => track.channel.adopt(&mut was.channel, rate),
                None => track.channel.complete(rate),
            }
        }
        for (bus, _) in &mut self.buses {
            match old.buses.iter_mut().find(|b| b.0.id == bus.id) {
                Some(was) => bus.adopt(&mut was.0, rate),
                None => bus.complete(rate),
            }
        }
        self.master.adopt(&mut old.master, rate);
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The length of the project, with any tail.
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Mix the frames from `pos` on into `out`. With more than one thread
    /// the tracks are shared out among them (for mixdowns: while playing,
    /// blocks are too small for that to pay).
    pub fn process(&mut self, pos: i64, out: &mut [Frame], threads: usize) {
        let n = out.len();
        let sr = self.sample_rate as f64;
        if threads > 1 && self.tracks.len() > 1 {
            let share = self.tracks.len().div_ceil(threads);
            std::thread::scope(|scope| {
                for tracks in self.tracks.chunks_mut(share) {
                    scope.spawn(move || tracks.iter_mut().for_each(|t| t.run(pos, n, sr)));
                }
            });
        } else {
            self.tracks.iter_mut().for_each(|t| t.run(pos, n, sr));
        }
        out.fill([0.0; 2]);
        for (_, buf) in &mut self.buses {
            buf.clear();
            buf.resize(n, [0.0; 2]);
        }
        for track in self.tracks.iter().filter(|t| t.active) {
            let target = if track.out == 0 { &mut *out } else { &mut self.buses[track.out - 1].1[..] };
            for (o, s) in target.iter_mut().zip(&track.buf) {
                *o = [o[0] + s[0], o[1] + s[1]];
            }
        }
        for (bus, buf) in &mut self.buses {
            bus.run(buf);
            for (o, s) in out.iter_mut().zip(buf.iter()) {
                *o = [o[0] + s[0], o[1] + s[1]];
            }
        }
        self.master.run(out);
    }

    /// The loudest sample of each channel (after its fader) since this was
    /// last asked, by track or bus id, with the master as `MASTER`.
    pub fn levels(&mut self, into: &mut Vec<(u64, f32)>) {
        into.clear();
        let channels = self.tracks.iter_mut().map(|t| &mut t.channel).chain(self.buses.iter_mut().map(|b| &mut b.0)).chain([&mut self.master]);
        into.extend(channels.map(|c| (c.id, std::mem::take(&mut c.peak))));
    }
}

fn part(clip: &Clip, pool: &Pool, sr: f64) -> Option<Part> {
    let source = pool.get(&clip.source)?;
    let frames = (clip.length * sr).round() as i64;
    let plain = (clip.fade_in * sr) as i64 + 1..frames - (clip.fade_out * sr) as i64 - 1;
    Some(Part {
        audio: source.audio.clone(),
        start: (clip.start * sr).round() as i64,
        offset: (clip.offset * sr).round() as i64,
        frames,
        gain: db_to_gain(clip.gain_db),
        plain,
        clip: clip.clone(),
    })
}

/// Mix the whole project to interleaved stereo.
pub fn render(project: &Project, pool: &Pool) -> Vec<f32> {
    render_with(project, pool, crate::project::threads())
}

pub fn render_with(project: &Project, pool: &Pool, threads: usize) -> Vec<f32> {
    let mut live = Live::build(project, pool, None);
    let mut out = Vec::with_capacity(live.frames() * 2);
    let mut buf = vec![[0.0f32; 2]; CHUNK];
    for pos in (0..live.frames()).step_by(CHUNK) {
        let n = CHUNK.min(live.frames() - pos);
        live.process(pos as i64, &mut buf[..n], threads);
        out.extend(buf[..n].iter().flatten());
    }
    out
}

/// Freeze a track: the returned job (for any thread) renders its clips
/// and effects to a file, which `Lane::frozen` then has played instead of
/// working them out.
pub fn freeze(project: &Project, pool: &Pool, path: &Path, track: u64) -> Result<impl FnOnce() -> Result<(PathBuf, Source), String> + Send + 'static, String> {
    let lane = project.track(track).ok_or("No such track")?;
    // The track by itself, before its fader.
    let strip = Strip { effects: lane.strip.effects.clone(), ..Strip::default() };
    let alone = Lane { strip, clips: lane.clips.clone(), id: lane.id, kind: lane.kind, ..Lane::default() };
    let alone = Project { sample_rate: project.sample_rate, tracks: vec![alone], ..Project::default() };
    let file = new_media_path(path, "frozen")?;
    let pool = pool.clone();
    Ok(move || {
        let source = pool.loader().store(&file, render(&alone, &pool))?;
        Ok((file, source))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::Effect;
    use crate::project::{Slot, TrackKind};

    /// A project with a constant 0.5 "file" of two seconds on one track from 1 s.
    fn setup() -> (Project, Pool, u64, u64) {
        let mut project = Project::default();
        let mut pool = Pool::new(48000);
        pool.insert(Path::new("/dc.wav"), 48000, &vec![0.5; 2 * 96000], None);
        let track = project.add_track(TrackKind::Audio);
        let clip = project.add_clip(track, Path::new("/dc.wav"), 1.0, 2.0).unwrap();
        (project, pool, track, clip)
    }

    fn at(mix: &[f32], secs: f64) -> [f32; 2] {
        let i = (secs * 48000.0) as usize * 2;
        [mix[i], mix[i + 1]]
    }

    #[test]
    fn clips_fades_faders_and_routing() {
        let (mut project, pool, track, clip) = setup();
        let mix = render(&project, &pool);
        assert_eq!(mix.len(), 3 * 96000);
        assert_eq!((at(&mix, 0.5), at(&mix, 1.5)), ([0.0; 2], [0.5; 2]));
        // The meters: nothing before the clip, its level once in it.
        let mut live = Live::build(&project, &pool, None);
        let (mut block, mut levels) = (vec![[0.0; 2]; BLOCK], Vec::new());
        live.process(24000, &mut block, 1);
        live.levels(&mut levels);
        assert_eq!(levels, vec![(track, 0.0), (MASTER, 0.0)]);
        live.process(96000, &mut block, 1);
        live.levels(&mut levels);
        assert_eq!(levels, vec![(track, 0.5), (MASTER, 0.5)]);

        // Clip gain, a linear fade in, the fader, pan, and a VCA on top.
        {
            let c = project.clip_mut(clip).unwrap();
            (c.gain_db, c.fade_in, c.fade_shape) = (-6.0206, 1.0, crate::project::FadeShape::Linear);
        }
        let vca = project.add_vca();
        project.vcas[0].volume_db = -6.0206;
        let lane = project.track_mut(track).unwrap();
        (lane.strip.volume_db, lane.strip.pan, lane.vca) = (6.0206, 1.0, Some(vca));
        let mix = render(&project, &pool);
        let [l, r] = at(&mix, 1.5);
        assert!(l == 0.0 && (r - 0.125).abs() < 1e-4, "{l} {r}");
        assert!((at(&mix, 2.5)[1] - 0.25).abs() < 1e-4);
        project.vcas[0].mute = true;
        assert_eq!(at(&render(&project, &pool), 2.5), [0.0; 2]);
        project.vcas[0].mute = false;

        // Through a bus with its own fader; a second, soloed track silences the first.
        let bus = project.add_bus();
        project.buses[0].strip.volume_db = -6.0206;
        project.track_mut(track).unwrap().output = Output::Bus(bus);
        assert!((at(&render(&project, &pool), 2.5)[1] - 0.125).abs() < 1e-4);
        let other = project.add_track(TrackKind::Audio);
        project.add_clip(other, Path::new("/dc.wav"), 0.0, 1.0).unwrap();
        project.track_mut(other).unwrap().strip.solo = true;
        let mix = render(&project, &pool);
        assert_eq!((at(&mix, 0.5), at(&mix, 2.5)), ([0.5; 2], [0.0; 2]));
    }

    #[test]
    fn effects_tails_and_freezing() {
        let (mut project, mut pool, track, clip) = setup();
        let effect = Effect::Delay { time_ms: 500.0, feedback: 0.0, mix: 1.0 };
        project.track_mut(track).unwrap().strip.effects.push(Slot { effect, enabled: true });
        let mix = render(&project, &pool);
        // The echo doubles the level, and rings on past the clip's end.
        assert_eq!(mix.len(), 6 * 96000);
        assert_eq!((at(&mix, 1.2), at(&mix, 2.0), at(&mix, 3.2), at(&mix, 3.7)), ([0.5; 2], [1.0; 2], [0.5; 2], [0.0; 2]));

        // Frozen, the track sounds the same whatever is done to its clips.
        let dir = std::env::temp_dir().join(format!("woodshed-mix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, source) = freeze(&project, &pool, &dir.join("p.woodshed"), track).unwrap()().unwrap();
        pool.put(&file, source);
        project.track_mut(track).unwrap().frozen = Some(file);
        assert!(project.clip_mut(clip).is_none());
        project.tracks[0].clips[0].gain_db = -40.0;
        let frozen = render(&project, &pool);
        assert_eq!((at(&frozen, 2.0), at(&frozen, 3.2)), ([1.0; 2], [0.5; 2]));
        project.tracks[0].frozen = None;
        assert!(at(&render(&project, &pool), 2.0)[0] < 0.02);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn playing_in_blocks_is_the_mixdown_and_changes_take_over_smoothly() {
        let (mut project, pool, track, _) = setup();
        let bus = project.add_bus();
        project.buses[0].strip.effects.push(Slot { effect: Effect::KINDS[5], enabled: true });
        let delay = Effect::Delay { time_ms: 500.0, feedback: 0.0, mix: 1.0 };
        project.track_mut(track).unwrap().strip.effects.push(Slot { effect: delay, enabled: true });
        let other = project.add_track(TrackKind::Audio);
        project.add_clip(other, Path::new("/dc.wav"), 0.5, 1.0).unwrap();
        project.track_mut(other).unwrap().output = Output::Bus(bus);

        // Small blocks on one thread, and big ones on several, give the same sound.
        let mixdown = render_with(&project, &pool, 3);
        let mut live = Live::build(&project, &pool, None);
        assert_eq!(live.frames() * 2, mixdown.len());
        let mut played = Vec::new();
        let mut block = vec![[0.0; 2]; BLOCK];
        for pos in (0..live.frames()).step_by(BLOCK) {
            let n = BLOCK.min(live.frames() - pos);
            live.process(pos as i64, &mut block[..n], 1);
            played.extend(block[..n].iter().flatten().copied());
        }
        let worst = played.iter().zip(&mixdown).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-6, "{worst}");

        // Pulling a fader down mid-play: the new mixer carries on with the
        // echo that was in the delay, and glides to the new level.
        let before = project.clone();
        project.track_mut(other).unwrap().strip.mute = true;
        let mut live = Live::build(&project, &pool, None);
        let mut block = vec![[0.0; 2]; 48000];
        live.process(96000, &mut block, 1); // 2 s to 3 s: the clip, and its echo from 1.5 s on
        project.track_mut(track).unwrap().strip.volume_db = -6.0206;
        let mut next = Live::build(&project, &pool, Some(&before));
        next.adopt(&mut live);
        let mut block = vec![[0.0; 2]; BLOCK];
        next.process(144000, &mut block, 1); // past the clip's end: only the echo is left
        assert!(block[0][0] > 0.49 && block[0][0] < 0.5, "{}", block[0][0]);
        assert!((block[BLOCK - 1][0] - 0.25).abs() < 1e-4);
        // Without taking over, the echo would have been lost.
        let mut fresh = Live::build(&project, &pool, None);
        fresh.process(144000, &mut block, 1);
        assert_eq!(block[0], [0.0; 2]);
    }
}
