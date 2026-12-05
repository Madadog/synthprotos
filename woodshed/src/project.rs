//! A multitrack project: tracks of clips, a mixer, and the pool of audio the
//! clips refer to. A project is saved as a small JSON file (`.woodshed`) and
//! opens like any other music file, as its mixdown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::analysis::Peaks;
use crate::effects::{Effect, Frame};
use crate::midi::{self, MidiSong};
use crate::track::{self, Track};

pub const EXTENSION: &str = "woodshed";

pub fn is_project(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Debug)]
pub enum FadeShape {
    /// Constant power, so a crossfade keeps its loudness.
    #[default]
    EqualPower,
    Linear,
}

impl FadeShape {
    /// Gain at `t` (0..=1) of the way through a fade in.
    pub fn gain(self, t: f32) -> f32 {
        match self {
            FadeShape::EqualPower => (t.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2).sin(),
            FadeShape::Linear => t.clamp(0.0, 1.0),
        }
    }
}

/// A stretch of a source file placed on a track. Times are in seconds.
#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Clip {
    pub id: u64,
    pub name: String,
    pub source: PathBuf,
    /// Where on the timeline the clip starts.
    pub start: f64,
    /// Where in the source it starts.
    pub offset: f64,
    pub length: f64,
    pub gain_db: f32,
    pub fade_in: f64,
    pub fade_out: f64,
    pub fade_shape: FadeShape,
}

impl Default for Clip {
    fn default() -> Self {
        Clip {
            id: 0,
            name: String::new(),
            source: PathBuf::new(),
            start: 0.0,
            offset: 0.0,
            length: 0.0,
            gain_db: 0.0,
            fade_in: 0.0,
            fade_out: 0.0,
            fade_shape: FadeShape::default(),
        }
    }
}

impl Clip {
    pub fn end(&self) -> f64 {
        self.start + self.length
    }

    /// Gain from the fades alone, `t` seconds into the clip.
    pub fn fade_gain(&self, t: f64) -> f32 {
        let mut gain = 1.0;
        if t < self.fade_in {
            gain *= self.fade_shape.gain((t / self.fade_in) as f32);
        }
        if t > self.length - self.fade_out {
            gain *= self.fade_shape.gain(((self.length - t) / self.fade_out) as f32);
        }
        gain
    }

    fn clamp_fades(&mut self) {
        self.fade_in = self.fade_in.clamp(0.0, self.length);
        self.fade_out = self.fade_out.clamp(0.0, self.length - self.fade_in);
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug)]
pub struct Slot {
    pub effect: Effect,
    pub enabled: bool,
}

/// What every channel of the mixer has: a fader, a pan and effects.
#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Strip {
    pub name: String,
    pub volume_db: f32,
    /// -1 (left) to 1 (right).
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    pub effects: Vec<Slot>,
}

impl Default for Strip {
    fn default() -> Self {
        Strip { name: String::new(), volume_db: 0.0, pan: 0.0, mute: false, solo: false, effects: Vec::new() }
    }
}

impl Strip {
    fn named(name: String) -> Strip {
        Strip { name, ..Strip::default() }
    }

    pub fn has_tail(&self) -> bool {
        self.effects.iter().any(|s| s.enabled && s.effect.has_tail())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Debug)]
pub enum TrackKind {
    #[default]
    Audio,
    Midi,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Debug)]
pub enum Output {
    #[default]
    Master,
    Bus(u64),
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct Lane {
    pub id: u64,
    pub kind: TrackKind,
    pub strip: Strip,
    pub clips: Vec<Clip>,
    pub output: Output,
    /// The VCA whose fader and mute this track follows.
    pub vca: Option<u64>,
    /// The track rendered with its effects, played instead of working it
    /// out again; while set, the clips and effects cannot be changed.
    pub frozen: Option<PathBuf>,
    /// Recording goes to this track.
    pub armed: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct Bus {
    pub id: u64,
    pub strip: Strip,
}

/// A fader that moves a group of tracks without their sound passing through it.
#[derive(Clone, PartialEq, Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct Vca {
    pub id: u64,
    pub name: String,
    pub volume_db: f32,
    pub mute: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Project {
    pub sample_rate: u32,
    pub tracks: Vec<Lane>,
    pub buses: Vec<Bus>,
    pub vcas: Vec<Vca>,
    pub master: Strip,
    pub next_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Project {
            sample_rate: 48000,
            tracks: Vec::new(),
            buses: Vec::new(),
            vcas: Vec::new(),
            master: Strip::named("Master".into()),
            next_id: 1,
        }
    }
}

/// Something done to a clip's audio for good, written to a new file.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Process {
    Effect(Effect),
    /// Bring the loudest sample to just under full scale.
    Normalize,
    Reverse,
}

impl Project {
    pub fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }

    pub fn add_track(&mut self, kind: TrackKind) -> u64 {
        let id = self.id();
        let count = self.tracks.iter().filter(|t| t.kind == kind).count() + 1;
        let name = format!("{} {count}", if kind == TrackKind::Midi { "MIDI" } else { "Audio" });
        self.tracks.push(Lane { id, kind, strip: Strip::named(name), ..Lane::default() });
        id
    }

    pub fn add_bus(&mut self) -> u64 {
        let id = self.id();
        self.buses.push(Bus { id, strip: Strip::named(format!("Bus {}", self.buses.len() + 1)) });
        id
    }

    pub fn add_vca(&mut self) -> u64 {
        let id = self.id();
        self.vcas.push(Vca { id, name: format!("VCA {}", self.vcas.len() + 1), ..Vca::default() });
        id
    }

    pub fn remove_bus(&mut self, id: u64) {
        self.buses.retain(|b| b.id != id);
        self.tracks.iter_mut().filter(|t| t.output == Output::Bus(id)).for_each(|t| t.output = Output::Master);
    }

    pub fn remove_vca(&mut self, id: u64) {
        self.vcas.retain(|v| v.id != id);
        self.tracks.iter_mut().filter(|t| t.vca == Some(id)).for_each(|t| t.vca = None);
    }

    pub fn track(&self, id: u64) -> Option<&Lane> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn track_mut(&mut self, id: u64) -> Option<&mut Lane> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }

    /// The track a clip is on, and the clip.
    pub fn clip(&self, id: u64) -> Option<(&Lane, &Clip)> {
        self.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == id).map(|c| (t, c)))
    }

    /// A clip for changing, unless its track is frozen.
    pub fn clip_mut(&mut self, id: u64) -> Option<&mut Clip> {
        self.tracks.iter_mut().filter(|t| t.frozen.is_none()).find_map(|t| t.clips.iter_mut().find(|c| c.id == id))
    }

    /// Seconds to the end of the last clip.
    pub fn length(&self) -> f64 {
        self.tracks.iter().flat_map(|t| &t.clips).map(Clip::end).fold(0.0, f64::max)
    }

    /// Put a new clip of a whole source on a track. Returns its id.
    pub fn add_clip(&mut self, track: u64, source: &Path, start: f64, length: f64) -> Option<u64> {
        let id = self.id();
        let name = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let lane = self.track_mut(track).filter(|t| t.frozen.is_none())?;
        lane.clips.push(Clip { id, name, source: source.to_path_buf(), start: start.max(0.0), length, ..Clip::default() });
        Some(id)
    }

    /// Cut a clip in two at `time`. Returns the id of the second part.
    pub fn split(&mut self, clip: u64, time: f64) -> Option<u64> {
        let id = self.id();
        let lane = self.tracks.iter_mut().filter(|t| t.frozen.is_none()).find(|t| t.clips.iter().any(|c| c.id == clip))?;
        let first = lane.clips.iter_mut().find(|c| c.id == clip)?;
        let at = time - first.start;
        if at <= 0.001 || at >= first.length - 0.001 {
            return None;
        }
        let mut second = first.clone();
        second.id = id;
        second.start = time;
        second.offset += at;
        second.length -= at;
        second.fade_in = 0.0;
        first.length = at;
        first.fade_out = 0.0;
        first.clamp_fades();
        second.clamp_fades();
        lane.clips.push(second);
        Some(id)
    }

    /// Remove everything between two times from a track, leaving a gap.
    pub fn cut_range(&mut self, track: u64, from: f64, to: f64) {
        let ids: Vec<u64> = self.track(track).map(|t| t.clips.iter().map(|c| c.id).collect()).unwrap_or_default();
        for id in ids {
            self.split(id, from);
        }
        let ids: Vec<u64> = self.track(track).map(|t| t.clips.iter().map(|c| c.id).collect()).unwrap_or_default();
        for id in ids {
            self.split(id, to);
        }
        if let Some(lane) = self.track_mut(track).filter(|t| t.frozen.is_none()) {
            lane.clips.retain(|c| !(c.start >= from - 1e-6 && c.end() <= to + 1e-6));
        }
    }

    pub fn remove_clip(&mut self, clip: u64) {
        self.tracks.iter_mut().filter(|t| t.frozen.is_none()).for_each(|t| t.clips.retain(|c| c.id != clip));
    }

    /// A copy of a clip, straight after it.
    pub fn duplicate(&mut self, clip: u64) -> Option<u64> {
        let id = self.id();
        let lane = self.tracks.iter_mut().filter(|t| t.frozen.is_none()).find(|t| t.clips.iter().any(|c| c.id == clip))?;
        let mut copy = lane.clips.iter().find(|c| c.id == clip)?.clone();
        copy.id = id;
        copy.start = copy.end();
        lane.clips.push(copy);
        Some(id)
    }

    /// Move a clip to another track of the same kind.
    pub fn move_to_track(&mut self, clip: u64, track: u64) {
        let Some((from, _)) = self.clip(clip) else { return };
        let (from_id, kind, frozen) = (from.id, from.kind, from.frozen.is_some());
        let fits = self.track(track).is_some_and(|t| t.kind == kind && t.frozen.is_none());
        if from_id == track || frozen || !fits {
            return;
        }
        let lane = self.track_mut(from_id).unwrap();
        let index = lane.clips.iter().position(|c| c.id == clip).unwrap();
        let moved = lane.clips.remove(index);
        self.track_mut(track).unwrap().clips.push(moved);
    }

    /// Fade a clip against the clips it overlaps on its track: each pair
    /// fades over exactly the stretch they share. Returns whether any did.
    pub fn crossfade(&mut self, clip: u64) -> bool {
        let Some(lane) = self.tracks.iter_mut().filter(|t| t.frozen.is_none()).find(|t| t.clips.iter().any(|c| c.id == clip)) else {
            return false;
        };
        let this = lane.clips.iter().find(|c| c.id == clip).unwrap().clone();
        let mut changed = false;
        let (mut fade_in, mut fade_out) = (this.fade_in, this.fade_out);
        for other in lane.clips.iter_mut().filter(|c| c.id != clip) {
            if other.start <= this.start && other.end() > this.start && other.end() < this.end() {
                // The other clip ends inside this one.
                fade_in = other.end() - this.start;
                other.fade_out = fade_in;
                other.clamp_fades();
                changed = true;
            } else if other.start > this.start && other.start < this.end() && other.end() >= this.end() {
                fade_out = this.end() - other.start;
                other.fade_in = fade_out;
                other.clamp_fades();
                changed = true;
            }
        }
        let this = lane.clips.iter_mut().find(|c| c.id == clip).unwrap();
        (this.fade_in, this.fade_out) = (fade_in, fade_out);
        this.clamp_fades();
        changed
    }

    /// Every file the project plays.
    pub fn sources(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> =
            self.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.source.clone()).chain(t.frozen.clone())).collect();
        paths.sort();
        paths.dedup();
        paths
    }

    fn map_paths(&mut self, f: impl Fn(&Path) -> PathBuf) {
        for lane in &mut self.tracks {
            lane.clips.iter_mut().for_each(|c| c.source = f(&c.source));
            lane.frozen = lane.frozen.as_deref().map(&f);
        }
    }

    /// Read a project file. Paths in it are relative to its folder where
    /// the files are in or under that folder.
    pub fn load(path: &Path) -> Result<Project, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("Cannot open project: {e}"))?;
        let mut project: Project = serde_json::from_str(&text).map_err(|e| format!("Not a readable project: {e}"))?;
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        project.map_paths(|p| if p.is_absolute() { p.to_path_buf() } else { dir.join(p) });
        project.sample_rate = project.sample_rate.clamp(8000, 192000);
        Ok(project)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut stored = self.clone();
        stored.map_paths(|p| p.strip_prefix(&dir).map(Path::to_path_buf).unwrap_or_else(|_| p.to_path_buf()));
        let text = serde_json::to_string_pretty(&stored).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("Cannot save project: {e}"))
    }
}

/// The folder beside a project file for audio made in it: recordings,
/// processed clips and frozen tracks.
pub fn media_dir(project: &Path) -> PathBuf {
    project.with_extension("media")
}

/// A path in the project's media folder that is not taken yet.
pub fn new_media_path(project: &Path, prefix: &str) -> Result<PathBuf, String> {
    let dir = media_dir(project);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    Ok((1..).map(|n| dir.join(format!("{prefix}-{n}.wav"))).find(|p| !p.exists()).unwrap())
}

/// Write interleaved stereo as a 32-bit float WAV file.
pub fn write_wav(path: &Path, sample_rate: u32, samples: &[f32]) -> Result<(), String> {
    let data = samples.len() as u32 * 4;
    let mut bytes = Vec::with_capacity(samples.len() * 4 + 58);
    bytes.extend(b"RIFF");
    bytes.extend((50 + data).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(18u32.to_le_bytes());
    bytes.extend(3u16.to_le_bytes()); // IEEE float
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(sample_rate.to_le_bytes());
    bytes.extend((sample_rate * 8).to_le_bytes());
    bytes.extend(8u16.to_le_bytes());
    bytes.extend(32u16.to_le_bytes());
    bytes.extend(0u16.to_le_bytes());
    bytes.extend(b"fact");
    bytes.extend(4u32.to_le_bytes());
    bytes.extend((samples.len() as u32 / 2).to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data.to_le_bytes());
    samples.iter().for_each(|s| bytes.extend(s.to_le_bytes()));
    std::fs::write(path, bytes).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

/// Interleaved stereo at another sample rate (Catmull-Rom interpolation).
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return samples.to_vec();
    }
    let frames = samples.len() / 2;
    let at = |i: i64, ch: usize| samples[(i.clamp(0, frames as i64 - 1) as usize) * 2 + ch];
    let out_frames = if frames == 0 { 0 } else { (frames as f64 * to as f64 / from as f64).round() as usize };
    let mut out = Vec::with_capacity(out_frames * 2);
    for n in 0..out_frames {
        let x = n as f64 * from as f64 / to as f64;
        let (i, t) = (x.floor() as i64, x.fract() as f32);
        for ch in 0..2 {
            let [y0, y1, y2, y3] = [at(i - 1, ch), at(i, ch), at(i + 1, ch), at(i + 2, ch)];
            let c1 = 0.5 * (y2 - y0);
            let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
            let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
            out.push(((c3 * t + c2) * t + c1) * t + y1);
        }
    }
    out
}

/// One file in the pool, at the project's sample rate.
#[derive(Clone)]
pub struct Source {
    pub audio: Arc<Track>,
    pub peaks: Arc<Peaks>,
    /// The notes, if the file is MIDI.
    pub notes: Option<Arc<MidiSong>>,
}

/// The decoded audio of every file a project uses.
#[derive(Default, Clone)]
pub struct Pool {
    pub sample_rate: u32,
    sources: HashMap<PathBuf, Source>,
    /// Files that could not be read, and why.
    pub missing: Vec<(PathBuf, String)>,
}

impl Pool {
    pub fn new(sample_rate: u32) -> Pool {
        Pool { sample_rate, ..Pool::default() }
    }

    pub fn get(&self, path: &Path) -> Option<&Source> {
        self.sources.get(path)
    }

    /// Put audio (interleaved stereo at `sample_rate`) in the pool under a path.
    pub fn insert(&mut self, path: &Path, sample_rate: u32, samples: &[f32], notes: Option<MidiSong>) -> &Source {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let samples = resample(samples, sample_rate, self.sample_rate);
        let audio = Track { path: path.to_path_buf(), name, sample_rate: self.sample_rate, samples };
        let source = Source { peaks: Arc::new(Peaks::build(&audio)), audio: Arc::new(audio), notes: notes.map(Arc::new) };
        self.sources.insert(path.to_path_buf(), source);
        &self.sources[path]
    }

    /// Decode a file into the pool, unless it is there already. MIDI files
    /// are rendered through `font`.
    pub fn load(&mut self, path: &Path, font: Option<&Arc<rustysynth::SoundFont>>) -> Result<&Source, String> {
        if !self.sources.contains_key(path) {
            let progress = AtomicU32::new(0);
            if is_project(path) {
                return Err("A project cannot be a clip in a project".into());
            } else if midi::is_midi(path) {
                let (audio, song) = midi::load(path, font, &progress)?;
                self.insert(path, audio.sample_rate, &audio.samples, Some(song));
            } else {
                let audio = track::decode(path, &progress)?;
                self.insert(path, audio.sample_rate, &audio.samples, None);
            }
        }
        Ok(&self.sources[path])
    }

    /// Load everything a project uses, noting what cannot be read.
    pub fn load_all(&mut self, project: &Project, font: Option<&Arc<rustysynth::SoundFont>>, progress: &AtomicU32) {
        let sources = project.sources();
        for (i, path) in sources.iter().enumerate() {
            if let Err(e) = self.load(path, font) {
                self.missing.push((path.clone(), e));
            }
            progress.store(((i + 1) * 900 / sources.len()) as u32, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Apply a process to the part of its source a clip plays, and point the
/// clip at the result, saved as a new file beside the project.
pub fn process_clip(project: &mut Project, pool: &mut Pool, path: &Path, clip: u64, process: Process) -> Result<(), String> {
    let sr = project.sample_rate;
    let target = project.clip_mut(clip).ok_or("That clip cannot be changed (is its track frozen?)")?;
    let source = pool.get(&target.source).ok_or("The clip's audio is missing")?;
    let first = (target.offset * sr as f64).round() as i64;
    let frames = (target.length * sr as f64).round() as i64;
    let mut buf: Vec<Frame> = (first..first + frames).map(|i| source.audio.stereo(i)).collect();
    match process {
        Process::Effect(effect) => effect.process(&mut buf, sr),
        Process::Reverse => buf.reverse(),
        Process::Normalize => {
            let peak = buf.iter().flatten().fold(0.0f32, |a, s| a.max(s.abs()));
            if peak > 1e-6 {
                let gain = 0.98 / peak;
                buf.iter_mut().for_each(|f| *f = [f[0] * gain, f[1] * gain]);
            }
        }
    }
    let samples: Vec<f32> = buf.into_iter().flatten().collect();
    let file = new_media_path(path, "processed")?;
    write_wav(&file, sr, &samples)?;
    pool.insert(&file, sr, &samples, None);
    target.source = file;
    target.offset = 0.0;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_with_clip(length: f64) -> (Project, u64, u64) {
        let mut project = Project::default();
        let track = project.add_track(TrackKind::Audio);
        let clip = project.add_clip(track, Path::new("/audio/a.wav"), 1.0, length).unwrap();
        (project, track, clip)
    }

    #[test]
    fn split_cut_duplicate_and_move() {
        let (mut project, track, clip) = project_with_clip(4.0);
        project.clip_mut(clip).unwrap().fade_out = 0.5;
        let second = project.split(clip, 2.0).unwrap();
        let (a, b) = (project.clip(clip).unwrap().1.clone(), project.clip(second).unwrap().1.clone());
        assert_eq!((a.start, a.length, a.offset, a.fade_out), (1.0, 1.0, 0.0, 0.0));
        assert_eq!((b.start, b.length, b.offset, b.fade_out), (2.0, 3.0, 1.0, 0.5));
        assert!(project.split(clip, 0.5).is_none() && project.split(clip, 2.0).is_none());

        // Cutting 2.5..3.5 leaves 2..2.5 and 3.5..5 of the second part.
        project.cut_range(track, 2.5, 3.5);
        let mut spans: Vec<(f64, f64)> = project.tracks[0].clips.iter().map(|c| (c.start, c.end())).collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(spans, vec![(1.0, 2.0), (2.0, 2.5), (3.5, 5.0)]);
        assert_eq!(project.length(), 5.0);

        let copy = project.duplicate(clip).unwrap();
        assert_eq!(project.clip(copy).unwrap().1.start, 2.0);
        let other = project.add_track(TrackKind::Audio);
        let midi = project.add_track(TrackKind::Midi);
        project.move_to_track(copy, midi);
        assert_eq!(project.clip(copy).unwrap().0.id, track);
        project.move_to_track(copy, other);
        assert_eq!(project.clip(copy).unwrap().0.id, other);
        // A frozen track's clips stay as they are.
        project.track_mut(other).unwrap().frozen = Some("/f.wav".into());
        project.remove_clip(copy);
        assert!(project.clip(copy).is_some() && project.clip_mut(copy).is_none());
    }

    #[test]
    fn crossfade_fits_the_overlap() {
        let (mut project, track, first) = project_with_clip(4.0);
        let second = project.add_clip(track, Path::new("/audio/b.wav"), 4.0, 3.0).unwrap();
        assert!(project.crossfade(second));
        assert_eq!(project.clip(first).unwrap().1.fade_out, 1.0);
        assert_eq!(project.clip(second).unwrap().1.fade_in, 1.0);
        // Equal power: the two gains' squares sum to one all the way through.
        let (a, b) = (project.clip(first).unwrap().1, project.clip(second).unwrap().1);
        for t in [4.0, 4.25, 4.5, 4.9] {
            let (ga, gb) = (a.fade_gain(t - a.start), b.fade_gain(t - b.start));
            assert!((ga * ga + gb * gb - 1.0).abs() < 1e-5, "at {t}: {ga} {gb}");
        }
        assert!(!project.crossfade(999));
    }

    #[test]
    fn saves_relative_paths_and_loads_them_back() {
        let dir = std::env::temp_dir().join(format!("woodshed-project-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("song.woodshed");
        let (mut project, track, _) = project_with_clip(2.0);
        let inside = new_media_path(&path, "rec").unwrap();
        assert_eq!(inside, dir.join("song.media/rec-1.wav"));
        let samples: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();
        write_wav(&inside, 48000, &samples).unwrap();
        project.add_clip(track, &inside, 0.0, 0.1).unwrap();
        project.add_bus();
        project.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"song.media/rec-1.wav\"") && text.contains("\"/audio/a.wav\""));
        assert_eq!(Project::load(&path).unwrap(), project);

        // The WAV reads back, resampled to the pool's rate; the other file is reported missing.
        let mut pool = Pool::new(24000);
        pool.load_all(&project, None, &AtomicU32::new(0));
        let source = pool.get(&inside).unwrap();
        assert_eq!(source.audio.frames(), 2400);
        assert!((source.audio.samples[200] - samples[400]).abs() < 1e-3);
        assert_eq!(pool.missing.len(), 1);

        // Reversing a clip in place writes a new file and re-points the clip.
        let mut pool = Pool::new(48000);
        pool.load_all(&project, None, &AtomicU32::new(0));
        let clip = project.tracks[0].clips[1].id;
        project.clip_mut(clip).unwrap().offset = 0.05;
        project.clip_mut(clip).unwrap().length = 0.05;
        process_clip(&mut project, &mut pool, &path, clip, Process::Reverse).unwrap();
        let changed = project.clip(clip).unwrap().1.clone();
        assert_eq!((changed.source.clone(), changed.offset), (dir.join("song.media/processed-1.wav"), 0.0));
        let audio = &pool.get(&changed.source).unwrap().audio;
        assert_eq!(audio.frames(), 2400);
        assert_eq!(audio.samples[0], samples[9598]);
        process_clip(&mut project, &mut pool, &path, clip, Process::Normalize).unwrap();
        let audio = &pool.get(&project.clip(clip).unwrap().1.source).unwrap().audio;
        let peak = audio.samples.iter().fold(0.0f32, |a, s| a.max(s.abs()));
        assert!((peak - 0.98).abs() < 1e-4);
        std::fs::remove_dir_all(&dir).ok();
    }
}
