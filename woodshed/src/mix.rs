//! Mixing a project down to one stereo track. Each track's clips and
//! effects are rendered once and kept until they change, so moving a fader
//! only costs the final sum.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::effects::{db_to_gain, Frame};
use crate::project::{new_media_path, write_wav, Lane, Output, Pool, Project, Strip};

/// Seconds added after the last clip when something rings on.
const TAIL: f64 = 3.0;
/// The mixdown is never shorter than this, so even an empty project plays.
const MIN_LENGTH: f64 = 1.0;

/// A track's sound before its fader, from frame `start` of the project.
#[derive(Clone)]
struct Rendered {
    key: String,
    start: usize,
    audio: Arc<Vec<Frame>>,
}

#[derive(Default, Clone)]
pub struct Cache {
    tracks: HashMap<u64, Rendered>,
}

impl Cache {
    /// The loudest sample of a track around a time, before its fader.
    pub fn level(&self, track: u64, time: f64, sample_rate: u32) -> f32 {
        let Some(rendered) = self.tracks.get(&track) else { return 0.0 };
        let centre = (time * sample_rate as f64) as i64 - rendered.start as i64;
        let window = sample_rate as i64 / 40;
        let range = (centre - window).clamp(0, rendered.audio.len() as i64) as usize..(centre + window).clamp(0, rendered.audio.len() as i64) as usize;
        rendered.audio[range].iter().flatten().fold(0.0, |a, s| a.max(s.abs()))
    }
}

/// How long the mixdown is, seconds.
pub fn length(project: &Project) -> f64 {
    let rings = project.tracks.iter().map(|t| &t.strip).chain(project.buses.iter().map(|b| &b.strip)).any(Strip::has_tail);
    let tail = if rings || project.master.has_tail() { TAIL } else { 0.0 };
    (project.length() + tail).max(MIN_LENGTH)
}

/// A track's clips, faded and summed, through its effects: (first frame, audio).
pub fn render_track(lane: &Lane, pool: &Pool, sample_rate: u32) -> (usize, Vec<Frame>) {
    let sr = sample_rate as f64;
    if let Some(frozen) = lane.frozen.as_deref().and_then(|p| pool.get(p)) {
        return (0, frozen.audio.samples.chunks_exact(2).map(|f| [f[0], f[1]]).collect());
    }
    let first = lane.clips.iter().map(|c| c.start).fold(f64::MAX, f64::min);
    let last = lane.clips.iter().map(|c| c.end()).fold(0.0, f64::max);
    if lane.clips.is_empty() || last <= first {
        return (0, Vec::new());
    }
    let start = (first * sr).round() as usize;
    let tail = if lane.strip.has_tail() { TAIL } else { 0.0 };
    let mut buf = vec![[0.0f32; 2]; ((last + tail) * sr).round() as usize - start];
    for clip in &lane.clips {
        let Some(source) = pool.get(&clip.source) else { continue };
        let gain = db_to_gain(clip.gain_db);
        let at = (clip.start * sr).round() as usize - start;
        let offset = (clip.offset * sr).round() as i64;
        let frames = ((clip.length * sr).round() as usize).min(buf.len() - at);
        let plain = (clip.fade_in * sr) as usize..frames.saturating_sub((clip.fade_out * sr) as usize + 1);
        for (i, out) in buf[at..at + frames].iter_mut().enumerate() {
            let g = if plain.contains(&i) { gain } else { gain * clip.fade_gain(i as f64 / sr) };
            let s = source.audio.stereo(offset + i as i64);
            *out = [out[0] + s[0] * g, out[1] + s[1] * g];
        }
    }
    for slot in lane.strip.effects.iter().filter(|s| s.enabled) {
        slot.effect.process(&mut buf, sample_rate);
    }
    (start, buf)
}

/// Left and right gains of a fader and balance control.
fn gains(volume_db: f32, pan: f32) -> [f32; 2] {
    let gain = db_to_gain(volume_db);
    [gain * (1.0 - pan.max(0.0)), gain * (1.0 + pan.min(0.0))]
}

/// Mix the whole project to interleaved stereo.
pub fn render(project: &Project, pool: &Pool, cache: &mut Cache) -> Vec<f32> {
    let sr = project.sample_rate;
    let frames = (length(project) * sr as f64).round() as usize;
    // Bring the cache of each track up to date.
    cache.tracks.retain(|id, _| project.track(*id).is_some());
    for lane in &project.tracks {
        let frozen_there = lane.frozen.as_deref().is_some_and(|p| pool.get(p).is_some());
        let key = serde_json::to_string(&(&lane.clips, &lane.strip.effects, &lane.frozen, frozen_there)).unwrap_or_default();
        if cache.tracks.get(&lane.id).is_none_or(|r| r.key != key) {
            let (start, audio) = render_track(lane, pool, sr);
            cache.tracks.insert(lane.id, Rendered { key, start, audio: Arc::new(audio) });
        }
    }

    let any_solo = project.tracks.iter().any(|t| t.strip.solo) || project.buses.iter().any(|b| b.strip.solo);
    let mut master = vec![[0.0f32; 2]; frames];
    let mut buses: HashMap<u64, Vec<Frame>> = project.buses.iter().map(|b| (b.id, vec![[0.0f32; 2]; frames])).collect();
    for lane in &project.tracks {
        let bus = match lane.output {
            Output::Bus(id) => project.buses.iter().find(|b| b.id == id),
            Output::Master => None,
        };
        let vca = lane.vca.and_then(|id| project.vcas.iter().find(|v| v.id == id));
        let soloed = lane.strip.solo || bus.is_some_and(|b| b.strip.solo);
        if lane.strip.mute || vca.is_some_and(|v| v.mute) || (any_solo && !soloed) {
            continue;
        }
        let [left, right] = gains(lane.strip.volume_db + vca.map_or(0.0, |v| v.volume_db), lane.strip.pan);
        let rendered = &cache.tracks[&lane.id];
        let target = match bus {
            Some(bus) => buses.get_mut(&bus.id).unwrap(),
            None => &mut master,
        };
        for (out, s) in target.iter_mut().skip(rendered.start).zip(rendered.audio.iter()) {
            *out = [out[0] + s[0] * left, out[1] + s[1] * right];
        }
    }
    for bus in &project.buses {
        let mut buf = buses.remove(&bus.id).unwrap();
        if bus.strip.mute {
            continue;
        }
        bus.strip.effects.iter().filter(|s| s.enabled).for_each(|s| s.effect.process(&mut buf, sr));
        let [left, right] = gains(bus.strip.volume_db, bus.strip.pan);
        for (out, s) in master.iter_mut().zip(&buf) {
            *out = [out[0] + s[0] * left, out[1] + s[1] * right];
        }
    }
    project.master.effects.iter().filter(|s| s.enabled).for_each(|s| s.effect.process(&mut master, sr));
    let [left, right] = if project.master.mute { [0.0; 2] } else { gains(project.master.volume_db, project.master.pan) };
    master.into_iter().flat_map(|f| [f[0] * left, f[1] * right]).collect()
}

/// Freeze a track: write its clips and effects to a file that is played
/// from then on instead of working them out.
pub fn freeze(project: &mut Project, pool: &mut Pool, path: &Path, track: u64) -> Result<(), String> {
    let sr = project.sample_rate;
    let lane = project.track(track).ok_or("No such track")?;
    let (start, audio) = render_track(lane, pool, sr);
    let samples: Vec<f32> = std::iter::repeat_n(0.0, start * 2).chain(audio.into_iter().flatten()).collect();
    let file = new_media_path(path, "frozen")?;
    write_wav(&file, sr, &samples)?;
    pool.insert(&file, sr, &samples, None);
    project.track_mut(track).unwrap().frozen = Some(file);
    Ok(())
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
        let mut cache = Cache::default();
        let mix = render(&project, &pool, &mut cache);
        assert_eq!(mix.len(), 3 * 96000);
        assert_eq!((at(&mix, 0.5), at(&mix, 1.5)), ([0.0; 2], [0.5; 2]));
        assert!((cache.level(track, 2.0, 48000) - 0.5).abs() < 1e-6 && cache.level(track, 0.5, 48000) == 0.0);

        // Clip gain, a linear fade in, the fader, pan, and a VCA on top.
        {
            let c = project.clip_mut(clip).unwrap();
            (c.gain_db, c.fade_in, c.fade_shape) = (-6.0206, 1.0, crate::project::FadeShape::Linear);
        }
        let vca = project.add_vca();
        project.vcas[0].volume_db = -6.0206;
        let lane = project.track_mut(track).unwrap();
        (lane.strip.volume_db, lane.strip.pan, lane.vca) = (6.0206, 1.0, Some(vca));
        let mix = render(&project, &pool, &mut cache);
        let [l, r] = at(&mix, 1.5);
        assert!(l == 0.0 && (r - 0.125).abs() < 1e-4, "{l} {r}");
        assert!((at(&mix, 2.5)[1] - 0.25).abs() < 1e-4);
        project.vcas[0].mute = true;
        assert_eq!(at(&render(&project, &pool, &mut cache), 2.5), [0.0; 2]);
        project.vcas[0].mute = false;

        // Through a bus with its own fader; a second, soloed track silences the first.
        let bus = project.add_bus();
        project.buses[0].strip.volume_db = -6.0206;
        project.track_mut(track).unwrap().output = Output::Bus(bus);
        assert!((at(&render(&project, &pool, &mut cache), 2.5)[1] - 0.125).abs() < 1e-4);
        let other = project.add_track(TrackKind::Audio);
        project.add_clip(other, Path::new("/dc.wav"), 0.0, 1.0).unwrap();
        project.track_mut(other).unwrap().strip.solo = true;
        let mix = render(&project, &pool, &mut cache);
        assert_eq!((at(&mix, 0.5), at(&mix, 2.5)), ([0.5; 2], [0.0; 2]));
    }

    #[test]
    fn effects_tails_and_freezing() {
        let (mut project, mut pool, track, clip) = setup();
        let mut cache = Cache::default();
        let effect = Effect::Delay { time_ms: 500.0, feedback: 0.0, mix: 1.0 };
        project.track_mut(track).unwrap().strip.effects.push(Slot { effect, enabled: true });
        let mix = render(&project, &pool, &mut cache);
        // The echo doubles the level, and rings on past the clip's end.
        assert_eq!(mix.len(), 6 * 96000);
        assert_eq!((at(&mix, 1.2), at(&mix, 2.0), at(&mix, 3.2), at(&mix, 3.7)), ([0.5; 2], [1.0; 2], [0.5; 2], [0.0; 2]));

        // Frozen, the track sounds the same whatever is done to its clips.
        let dir = std::env::temp_dir().join(format!("woodshed-mix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        freeze(&mut project, &mut pool, &dir.join("p.woodshed"), track).unwrap();
        assert!(project.clip_mut(clip).is_none());
        project.tracks[0].clips[0].gain_db = -40.0;
        let frozen = render(&project, &pool, &mut cache);
        assert_eq!((at(&frozen, 2.0), at(&frozen, 3.2)), ([1.0; 2], [0.5; 2]));
        project.tracks[0].frozen = None;
        assert!(at(&render(&project, &pool, &mut cache), 2.0)[0] < 0.02);
        std::fs::remove_dir_all(&dir).ok();
    }
}
