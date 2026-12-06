//! Application state, hotkeys, and the chrome around the zoomable display:
//! top bar, bookmark sidebar and the transport bar with the full-song seek bar.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Modifiers, Rect, RichText, Sense,
    Shape, Stroke, Ui,
};

use crate::analysis::{Job, Peaks, Spectrogram, PITCH_MAX, PITCH_MIN};
use crate::display::{Drag, Tiles};
use crate::edit::Editing;
use crate::filedialog::FileDialog;
use crate::engine::{Engine, Output, MAX_SPEED, MIN_SPEED};
use crate::mix;
use crate::project::{self, Pool, Project};
use crate::session::Blend;
use crate::metadata::{self, Meta, MetaCache, SortColumn};
use crate::midi::{self, MidiSong};
use crate::playlist_io;
use crate::session::{Listen, SpectrogramSource, Stereo, WaveChannels};
use crate::session::{Analysis, FreqScale, LevelScale, Resolution, TimeStep, WindowShape};
use crate::session::{Follow, KeySound, Library, LoopMode, Session, Settings, SidebarTab, Theme, ViewMode};
use crate::track::{self, Track};

pub const ACCENT: Color32 = Color32::from_rgb(255, 184, 76);
pub const BOOKMARK: Color32 = Color32::from_rgb(110, 220, 170);
pub const LOOP: Color32 = Color32::from_rgb(96, 160, 255);
/// Shortest stretch of time the display can be zoomed in to, seconds.
const MIN_SPAN: f64 = 0.004;

/// "m:ss.cc" (or "m:ss" with `decimals` = 0).
pub fn format_time(secs: f64, decimals: usize) -> String {
    let scale = 10f64.powi(decimals as i32);
    let t = (secs.max(0.0) * scale).floor() / scale;
    let minutes = (t / 60.0).floor();
    let width = if decimals == 0 { 2 } else { decimals + 3 };
    format!("{}:{:0width$.decimals$}", minutes as u64, t - minutes * 60.0)
}

enum PlaylistAction {
    Open(PathBuf),
    Remove(usize),
    Move(usize, usize),
    Sort(SortColumn),
}

/// Play mode treats whatever is open as a piece of music to listen to;
/// edit mode shows a project's tracks, clips and mixer.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Play,
    Edit,
}

pub struct Loaded {
    pub track: Arc<Track>,
    pub peaks: Arc<Peaks>,
    /// One spectrogram, or two for left and right.
    pub spectrograms: Vec<Arc<Spectrogram>>,
    /// What each spectrogram was computed from, and how.
    jobs: Vec<Job>,
    /// The analysis being replaced, shown until the new one has caught up.
    pub previous: Vec<Arc<Spectrogram>>,
    /// The notes, if this is a MIDI file.
    pub midi: Option<Arc<MidiSong>>,
    /// A MIDI file rendered with the built-in tone, for want of a SoundFont.
    basic_synth: bool,
}

/// What the loading thread hands back: audio, waveform peaks, and for a
/// MIDI file its notes and whether the built-in tone had to be used.
type Decoded = (Track, Peaks, Option<(MidiSong, bool)>, Option<Editing>);

struct Loading {
    name: String,
    progress: Arc<AtomicU32>,
    rx: Receiver<Result<Decoded, String>>,
}

/// The visible part of the timeline and pitch axis.
pub struct View {
    pub start: f64,
    pub span: f64,
    pub pitch_lo: f64,
    pub pitch_hi: f64,
}

pub struct App {
    pub(crate) engine: Arc<Mutex<Engine>>,
    output: Output,
    pub settings: Settings,
    pub session: Session,
    session_dirty: bool,
    /// The settings as last written to disk.
    saved_settings: String,
    pub loaded: Option<Loaded>,
    loading: Option<Loading>,
    pub(crate) error: Option<String>,
    pub mode: Mode,
    /// The project behind the open file, if it is one.
    pub edit: Option<Editing>,
    /// Go to edit mode once the file being loaded is open.
    pub(crate) enter_edit: bool,
    clip_dialog: Option<Receiver<Option<Vec<PathBuf>>>>,
    project_dialog: Option<Receiver<Option<PathBuf>>>,
    dialog: Option<Receiver<Option<PathBuf>>>,
    /// Pending "add files to the playlist" dialog.
    add_dialog: Option<Receiver<Option<Vec<PathBuf>>>>,

    library: Library,
    library_dirty: bool,
    /// The file that is loaded, or being loaded.
    current_path: Option<PathBuf>,
    /// Start playing as soon as the file being loaded is ready.
    autoplay: bool,
    confirm_delete: bool,
    meta: MetaCache,
    /// The column the playlist was last sorted by, and whether ascending.
    playlist_sort: Option<(SortColumn, bool)>,
    export_dialog: Option<Receiver<Option<PathBuf>>>,
    show_preferences: bool,

    /// Heard playback position this frame, seconds.
    pub pos: f64,
    pub playing: bool,
    /// Where playback last started, for "return on pause".
    cue: f64,

    pub view: View,
    /// Spectrogram textures, per lane of the display.
    pub tiles: [Tiles; 2],
    /// Textures of the analysis being replaced.
    pub old_tiles: [Tiles; 2],
    pub drag: Drag,
    /// When the user last panned the display by hand.
    pub last_pan: f64,
    fullscreen: bool,
    show_help: bool,
    /// Bookmark whose label should grab keyboard focus.
    pub focus_label: Option<u64>,
    /// A loop start placed with Ctrl+click, waiting for its end.
    pub loop_anchor: Option<f64>,
    /// The piano key being played with the mouse.
    pub sounding: Option<i32>,
    /// Height of the sidebar's display settings on the last frame.
    settings_height: f32,

    /// The SoundFont for MIDI files and (optionally) the piano.
    pub(crate) soundfont: Option<Arc<rustysynth::SoundFont>>,
    soundfont_loading: Option<Receiver<Result<Arc<rustysynth::SoundFont>, String>>>,
    soundfont_error: Option<String>,
    soundfont_dialog: Option<Receiver<Option<PathBuf>>>,
    /// Bit per MIDI channel hidden in the MIDI view.
    pub midi_hidden: u16,
    /// Track marks from CUE sheets, to become bookmarks when their file loads.
    cue_marks: std::collections::HashMap<PathBuf, Vec<(f64, String)>>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>) -> App {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let settings = Settings::load();
        let saved_settings = serde_json::to_string(&settings).unwrap_or_default();
        let engine = Arc::new(Mutex::new(Engine::new()));
        engine.lock().unwrap().set_volume(settings.volume);
        engine.lock().unwrap().set_keep_pitch(settings.keep_pitch);
        let output = Output::open(&engine, None);
        let mut app = App {
            engine,
            output,
            settings,
            session: Session::default(),
            session_dirty: false,
            saved_settings,
            loaded: None,
            loading: None,
            error: None,
            mode: Mode::Play,
            edit: None,
            enter_edit: false,
            clip_dialog: None,
            project_dialog: None,
            dialog: None,
            add_dialog: None,
            library: Library::load(),
            library_dirty: false,
            current_path: None,
            autoplay: false,
            confirm_delete: false,
            meta: {
                let ctx = cc.egui_ctx.clone();
                MetaCache::new(move || ctx.request_repaint())
            },
            playlist_sort: None,
            export_dialog: None,
            show_preferences: false,
            pos: 0.0,
            playing: false,
            cue: 0.0,
            view: View { start: 0.0, span: 30.0, pitch_lo: 33.0, pitch_hi: 96.0 },
            tiles: Default::default(),
            old_tiles: Default::default(),
            drag: Drag::None,
            last_pan: f64::NEG_INFINITY,
            fullscreen: false,
            show_help: false,
            focus_label: None,
            loop_anchor: None,
            sounding: None,
            settings_height: 60.0,
            soundfont: None,
            soundfont_loading: None,
            soundfont_error: None,
            soundfont_dialog: None,
            midi_hidden: 0,
            cue_marks: Default::default(),
        };
        app.load_soundfont(&cc.egui_ctx);
        app.open_files(files, &cc.egui_ctx);
        app
    }

    /// The length of what is open; of a project being edited, as it is
    /// now rather than as last mixed down.
    pub fn duration(&self) -> f64 {
        match (&self.edit, self.mode) {
            (Some(edit), Mode::Edit) if self.loaded.is_some() => mix::length(&edit.project),
            _ => self.loaded.as_ref().map_or(0.0, |l| l.track.duration()),
        }
    }

    // ------------------------------------------------------------ loading

    /// One file is simply opened; several are added to the playlist (and
    /// the first opened if nothing is loaded yet).
    fn open_files(&mut self, files: Vec<PathBuf>, ctx: &egui::Context) {
        // A CUE sheet stands for the audio it names; its tracks become bookmarks.
        let mut expanded = Vec::new();
        for file in files.iter().map(|p| absolute(p)) {
            if !playlist_io::is_cue(&file) {
                expanded.push(file);
                continue;
            }
            match playlist_io::read_cue(&file) {
                Err(e) => self.error = Some(e),
                Ok(cue) => {
                    for audio in cue {
                        expanded.push(audio.path.clone());
                        self.cue_marks.insert(audio.path, audio.marks);
                    }
                }
            }
        }
        let (lists, files): (Vec<PathBuf>, Vec<PathBuf>) = expanded.into_iter().partition(|p| playlist_io::is_playlist(p));
        // A playlist file becomes a playlist of its own, named after the file.
        for list in lists {
            match playlist_io::read(&list) {
                Err(e) => self.error = Some(e),
                Ok(tracks) => {
                    if files.is_empty() && self.current_path.is_none() {
                        self.open(&tracks[0], ctx);
                    }
                    let name = list.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.library.import(&name, tracks);
                    self.library_dirty = true;
                    self.settings.sidebar = SidebarTab::Playlist;
                    self.settings.last_dir = list.parent().map(Path::to_path_buf);
                }
            }
        }
        match files.as_slice() {
            [] => {}
            [one] => self.open(one, ctx),
            [first, ..] => {
                if self.current_path.is_none() {
                    self.open(first, ctx);
                }
                self.add_to_playlist(files);
            }
        }
    }

    /// Add files to the showing playlist; playlist files add what they list.
    fn add_to_playlist(&mut self, files: Vec<PathBuf>) {
        let mut tracks = Vec::new();
        for file in files {
            if !playlist_io::is_playlist(&file) {
                tracks.push(file);
                continue;
            }
            match playlist_io::read(&file) {
                Ok(listed) => tracks.extend(listed),
                Err(e) => self.error = Some(e),
            }
        }
        self.library.playlist_mut().add(tracks);
        self.playlist_sort = None;
        self.library_dirty = true;
        self.settings.sidebar = SidebarTab::Playlist;
    }

    /// Open the playlist track `step` places from the current one.
    fn playlist_step(&mut self, step: isize, ctx: &egui::Context) -> bool {
        let Some(path) = self.library.playlist().neighbour(self.current_path.as_deref(), step).cloned() else {
            return false;
        };
        self.autoplay = self.playing;
        self.open(&path, ctx);
        true
    }

    pub(crate) fn open(&mut self, path: &Path, ctx: &egui::Context) {
        self.stop_recording();
        let path = &absolute(path);
        self.current_path = Some(path.clone());
        let progress = Arc::new(AtomicU32::new(0));
        let (tx, rx) = channel();
        let (path_buf, thread_progress, ctx) = (path.to_path_buf(), progress.clone(), ctx.clone());
        let (font, stream) = (self.soundfont.clone(), self.settings.stream_clips);
        std::thread::spawn(move || {
            let result = if project::is_project(&path_buf) {
                load_project(&path_buf, font.as_ref(), stream, &thread_progress).map(|(track, edit)| (track, None, Some(edit)))
            } else if midi::is_midi(&path_buf) {
                midi::load(&path_buf, font.as_ref(), &thread_progress).map(|(track, song)| (track, Some((song, font.is_none())), None))
            } else {
                track::decode(&path_buf, &thread_progress).map(|track| (track, None, None))
            };
            let result = result.map(|(track, song, edit)| (Peaks::build(&track), track, song, edit)).map(|(p, t, s, e)| (t, p, s, e));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.loading = Some(Loading { name, progress, rx });
        self.error = None;
        self.settings.last_dir = path.parent().map(Path::to_path_buf);
    }

    /// Choose files to put on the timeline as clips.
    pub(crate) fn clip_dialog(&mut self, ctx: &egui::Context) {
        if self.clip_dialog.is_some() {
            return;
        }
        let dialog = FileDialog::new("Add clips")
            .add_filter("Audio and MIDI", track::AUDIO_EXTENSIONS)
            .set_directory(self.settings.last_dir.clone());
        self.clip_dialog = Some(dialog.pick_files(ctx));
    }

    /// Choose where a new, empty project is to be kept.
    fn new_project_dialog(&mut self, ctx: &egui::Context) {
        if self.project_dialog.is_some() {
            return;
        }
        let dialog = FileDialog::new("New project")
            .add_filter("Woodshed project", &[project::EXTENSION])
            .set_file_name("Untitled.woodshed")
            .set_directory(self.settings.last_dir.clone());
        self.project_dialog = Some(dialog.save_file(ctx));
    }

    fn open_dialog(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() {
            return;
        }
        self.dialog = Some(Self::open_filters(FileDialog::new("Open"), self.settings.last_dir.clone()).pick_file(ctx));
    }

    fn add_dialog(&mut self, ctx: &egui::Context) {
        if self.add_dialog.is_some() {
            return;
        }
        self.add_dialog = Some(Self::open_filters(FileDialog::new("Add to playlist"), self.settings.last_dir.clone()).pick_files(ctx));
    }

    /// The filters of the dialogs that open things.
    fn open_filters(dialog: FileDialog, dir: Option<PathBuf>) -> FileDialog {
        dialog
            .add_filter(
                "Audio, projects and playlists",
                &[track::AUDIO_EXTENSIONS, &[project::EXTENSION], playlist_io::EXTENSIONS, &[playlist_io::CUE_EXTENSION]].concat(),
            )
            .add_filter("Projects", &[project::EXTENSION])
            .add_filter("Audio", track::AUDIO_EXTENSIONS)
            .add_filter("Playlists and CUE sheets", &[playlist_io::EXTENSIONS, &[playlist_io::CUE_EXTENSION]].concat())
            .set_directory(dir)
    }

    fn export_dialog(&mut self, ctx: &egui::Context) {
        if self.export_dialog.is_some() {
            return;
        }
        let dialog = FileDialog::new("Export playlist")
            .add_filter("M3U playlist", &["m3u8", "m3u"])
            .add_filter("PLS playlist", &["pls"])
            .add_filter("XSPF playlist", &["xspf"])
            .set_file_name(format!("{}.m3u8", self.library.playlist().name))
            .set_directory(self.settings.last_dir.clone());
        self.export_dialog = Some(dialog.save_file(ctx));
    }

    /// What the spectrograms should be computed from: the analysis settings,
    /// a linear grid for the linear axis, and the channels being examined.
    fn jobs(&self) -> Vec<Job> {
        let linear = self.settings.freq_scale == FreqScale::Linear;
        let channels = self.settings.stereo.spectrogram_channels();
        channels.into_iter().map(|channel| Job { analysis: self.settings.analysis, linear, channel }).collect()
    }

    fn start_analysis(track: &Arc<Track>, job: Job, ctx: &egui::Context) -> Arc<Spectrogram> {
        let wake = ctx.clone();
        Spectrogram::start(track.clone(), job, move || wake.request_repaint_after(std::time::Duration::from_millis(100)))
    }

    /// Analyse the open track again after a change to the analysis settings.
    /// What was there stays on show until the new analysis has replaced it.
    fn reanalyse(&mut self, ctx: &egui::Context) {
        // While a project is being edited the spectrogram is left alone;
        // back in play mode it is brought up to date with the new mixdown.
        if self.mode == Mode::Edit {
            return;
        }
        let jobs = self.jobs();
        let Some(loaded) = self.loaded.as_mut() else { return };
        if self.edit.as_mut().is_some_and(|e| std::mem::take(&mut e.stale)) {
            loaded.jobs.clear();
        }
        let complete = loaded.spectrograms.iter().all(|s| s.is_complete());
        if loaded.jobs == jobs {
            if complete && !loaded.previous.is_empty() {
                loaded.previous.clear();
                self.old_tiles = Default::default();
            }
            return;
        }
        // Keep whatever is already being computed the right way.
        let existing = |job: &Job| loaded.jobs.iter().position(|j| j == job).map(|i| loaded.spectrograms[i].clone());
        let fresh: Vec<_> =
            jobs.iter().map(|job| existing(job).unwrap_or_else(|| Self::start_analysis(&loaded.track, *job, ctx))).collect();
        let old = std::mem::replace(&mut loaded.spectrograms, fresh);
        for spectrogram in old.iter().filter(|o| !loaded.spectrograms.iter().any(|s| s.id == o.id)) {
            spectrogram.cancel();
        }
        loaded.jobs = jobs;
        // An unfinished analysis does not displace a finished one underneath.
        if complete || loaded.previous.is_empty() {
            loaded.previous = old;
            self.old_tiles = std::mem::take(&mut self.tiles);
        } else {
            self.tiles = Default::default();
        }
    }

    /// The highest pitch the display can show.
    fn top_pitch(&self) -> f64 {
        self.loaded.as_ref().and_then(|l| l.spectrograms.first()).map_or(PITCH_MAX, |s| s.top_pitch())
    }

    fn has_midi(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.midi.is_some())
    }

    /// (Re)load the SoundFont named in the settings, or the system's.
    fn load_soundfont(&mut self, ctx: &egui::Context) {
        self.soundfont = None;
        self.soundfont_error = None;
        self.soundfont_loading = None;
        self.apply_key_sound();
        let Some(path) = self.settings.soundfont.clone().or_else(midi::system_soundfont) else {
            self.soundfont_changed(ctx);
            return;
        };
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(midi::load_soundfont(&path));
            ctx.request_repaint();
        });
        self.soundfont_loading = Some(rx);
    }

    /// Re-render the open MIDI file with the new SoundFont.
    fn soundfont_changed(&mut self, ctx: &egui::Context) {
        self.apply_key_sound();
        if let Some(path) = self.current_path.clone().filter(|p| midi::is_midi(p)) {
            self.autoplay = false;
            self.open(&path, ctx);
        }
    }

    fn apply_key_sound(&mut self) {
        let font = self.soundfont.clone().filter(|_| self.settings.key_sound == KeySound::SoundFont);
        self.engine.lock().unwrap().set_key_sound(font, self.settings.key_program);
    }

    fn soundfont_dialog(&mut self, ctx: &egui::Context) {
        if self.soundfont_dialog.is_some() {
            return;
        }
        self.soundfont_dialog = Some(FileDialog::new("Choose a SoundFont").add_filter("SoundFont", &["sf2"]).pick_file(ctx));
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(choice) = self.soundfont_dialog.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.soundfont_dialog = None;
            if let Some(path) = choice {
                self.settings.soundfont = Some(path);
                self.load_soundfont(ctx);
            }
        }
        if let Some(result) = self.soundfont_loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.soundfont_loading = None;
            match result {
                Ok(font) => self.soundfont = Some(font),
                Err(e) => self.soundfont_error = Some(e),
            }
            self.soundfont_changed(ctx);
        }
        if let Some(choice) = self.export_dialog.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.export_dialog = None;
            if let Some(mut path) = choice {
                if !playlist_io::is_playlist(&path) {
                    path.as_mut_os_string().push(".m3u8");
                }
                self.error = playlist_io::write(&path, &self.library.playlist().tracks).err();
            }
        }
        if let Some(choice) = self.add_dialog.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.add_dialog = None;
            if let Some(files) = choice {
                self.settings.last_dir = files.first().and_then(|f| f.parent()).map(Path::to_path_buf);
                self.add_to_playlist(files);
            }
        }
        if let Some(rx) = &self.dialog {
            if let Ok(choice) = rx.try_recv() {
                self.dialog = None;
                self.open_files(choice.into_iter().collect(), ctx);
            }
        }
        if let Some(choice) = self.clip_dialog.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.clip_dialog = None;
            if let Some(files) = choice {
                self.settings.last_dir = files.first().and_then(|f| f.parent()).map(Path::to_path_buf);
                self.add_clips(files, ctx);
            }
        }
        if let Some(choice) = self.project_dialog.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.project_dialog = None;
            if let Some(path) = choice {
                self.enter_edit = true;
                self.open(&path.with_extension(project::EXTENSION), ctx);
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        // In edit mode, dropped audio lands on the timeline as clips.
        let as_clips = self.mode == Mode::Edit && self.edit.is_some() && self.loading.is_none();
        let (clips, dropped): (Vec<PathBuf>, Vec<PathBuf>) =
            dropped.into_iter().partition(|p| as_clips && !project::is_project(p) && !playlist_io::is_playlist(p) && !playlist_io::is_cue(p));
        if !clips.is_empty() {
            self.add_clips(clips.iter().map(|p| absolute(p)).collect(), ctx);
        }
        self.open_files(dropped, ctx);
        let Some(result) = self.loading.as_ref().and_then(|l| l.rx.try_recv().ok()) else { return };
        self.loading = None;
        match result {
            Err(e) => {
                self.error = Some(e);
                self.autoplay = false;
            }
            Ok((track, peaks, song, edit)) => {
                // The project being left finishes what it was doing first.
                if let Some(Err(e)) = std::mem::replace(&mut self.edit, edit).map(|mut old| old.close()) {
                    self.error = Some(e);
                }
                // An empty project is there to be filled in.
                let empty = self.edit.as_ref().is_some_and(|e| e.project.tracks.is_empty());
                self.mode = if self.edit.is_some() && (std::mem::take(&mut self.enter_edit) || empty) { Mode::Edit } else { Mode::Play };
                self.enter_edit = false;
                self.save_session();
                let had_midi = self.has_midi();
                if let Some(old) = self.loaded.take() {
                    old.spectrograms.iter().for_each(|s| s.cancel());
                }
                let track = Arc::new(track);
                self.session = Session::load(&track.path);
                if let Some(marks) = self.cue_marks.remove(&track.path) {
                    self.session_dirty |= self.session.import_bookmarks(&marks);
                }
                {
                    let mut engine = self.engine.lock().unwrap();
                    engine.set_track(Some(track.clone()));
                    self.session.speed = self.settings.clamp_speed(self.session.speed);
                    engine.set_speed(self.session.speed);
                    if std::mem::take(&mut self.autoplay) {
                        engine.play();
                    }
                }
                // Reopen the device at the track's rate where possible.
                self.output = Output::open(&self.engine, Some(track.sample_rate));
                let jobs = self.jobs();
                let spectrograms = jobs.iter().map(|job| Self::start_analysis(&track, *job, ctx)).collect();
                self.view.start = 0.0;
                // An empty project opens on a minute of blank timeline.
                self.view.span = if self.mode == Mode::Edit { track.duration().clamp(60.0, 300.0) } else { track.duration().min(30.0) };
                self.tiles = Default::default();
                self.old_tiles = Default::default();
                self.pos = 0.0;
                self.cue = 0.0;
                self.drag = Drag::None;
                self.loop_anchor = None;
                // A MIDI file brings its own view with it.
                self.midi_hidden = 0;
                let basic_synth = song.as_ref().is_some_and(|s| s.1);
                let midi = song.map(|s| Arc::new(s.0));
                if midi.is_some() && !had_midi && self.settings.view != ViewMode::Playlist {
                    self.settings.view = ViewMode::Midi;
                }
                let previous = Vec::new();
                self.loaded = Some(Loaded { track, peaks: Arc::new(peaks), spectrograms, jobs, previous, midi, basic_synth });
            }
        }
    }

    fn save_session(&mut self) {
        if let Some(loaded) = &self.loaded {
            if std::mem::take(&mut self.session_dirty) {
                self.session.save(&loaded.track.path);
            }
        }
    }

    fn save_settings(&mut self) {
        let current = serde_json::to_string(&self.settings).unwrap_or_default();
        if current != self.saved_settings {
            self.settings.save();
            self.saved_settings = current;
        }
    }

    pub fn touch_session(&mut self) {
        self.session_dirty = true;
    }

    // ---------------------------------------------------------- transport

    /// Seek, and make this the point "return on pause" comes back to.
    pub fn seek(&mut self, secs: f64) {
        let secs = secs.clamp(0.0, self.duration());
        self.engine.lock().unwrap().seek(secs);
        self.pos = secs;
        self.cue = secs;
    }

    /// Seek from outside the zoomed display, scrolling it to show the playhead.
    fn seek_and_show(&mut self, secs: f64) {
        self.seek(secs);
        if self.vertical() && self.settings.follow != Follow::Off {
            self.align_to_piano();
        } else if self.pos < self.view.start || self.pos > self.view.start + self.view.span {
            self.view.start = self.pos - self.view.span * 0.2;
            self.clamp_view();
        }
    }

    fn toggle_play(&mut self) {
        if self.loaded.is_none() {
            return;
        }
        if self.edit.as_ref().is_some_and(|e| e.is_recording()) {
            return self.stop_recording();
        }
        let mut engine = self.engine.lock().unwrap();
        if engine.is_playing() {
            engine.pause();
            if self.settings.return_on_pause {
                engine.seek(self.cue);
                self.pos = self.cue;
            }
        } else {
            engine.play();
            self.cue = engine.position();
        }
        self.playing = engine.is_playing();
    }

    fn add_bookmark(&mut self, edit_label: bool) {
        if self.loaded.is_none() {
            return;
        }
        let id = self.session.add_bookmark(self.pos);
        if edit_label {
            self.focus_label = Some(id);
        }
        self.touch_session();
    }

    fn previous_bookmark(&mut self) {
        // While playing, the bookmark just passed keeps slipping behind the
        // playhead, so allow a second to press again and skip further back.
        let grace = if self.playing { 1.0 } else { 0.01 };
        let target = self.session.previous(self.pos, grace).map_or(0.0, |b| b.time);
        self.seek_and_show(target);
    }

    fn next_bookmark(&mut self) {
        if let Some(target) = self.session.next(self.pos).map(|b| b.time) {
            self.seek_and_show(target);
        }
    }

    fn set_speed(&mut self, speed: f64) {
        self.session.speed = self.settings.clamp_speed(speed);
        self.engine.lock().unwrap().set_speed(self.session.speed);
        self.touch_session();
    }

    /// Change speed by `step`: faster or slower in the direction of play, or
    /// through zero when the speed control runs that way.
    fn nudge_speed(&mut self, step: f64) {
        let speed = self.session.speed;
        let nudged = if self.settings.speed_signed { speed + step } else { (speed.abs() + step).copysign(speed) };
        self.set_speed((nudged * 20.0).round() / 20.0);
    }

    /// Normal speed, in the direction of play (forwards, when the speed
    /// control itself sets the direction).
    fn normal_speed(&self) -> f64 {
        if self.settings.speed_signed { 1.0 } else { 1f64.copysign(self.session.speed) }
    }

    /// Turn playback round.
    fn toggle_reverse(&mut self) {
        self.set_speed(-self.session.speed);
    }

    fn set_keep_pitch(&mut self, keep_pitch: bool) {
        self.settings.keep_pitch = keep_pitch;
        self.engine.lock().unwrap().set_keep_pitch(keep_pitch);
    }

    /// The region the engine should loop, given the loop mode.
    fn loop_region(&self) -> Option<(f64, f64)> {
        match self.settings.loop_mode {
            LoopMode::Off => None,
            LoopMode::Selection => self.session.selection,
            LoopMode::Section => Some(self.session.section(self.pos, self.duration())),
            LoopMode::Track => Some((0.0, self.duration())),
        }
    }

    // --------------------------------------------------------------- view

    /// In piano mode: put the playhead on the edge of the piano, so what is
    /// coming falls onto the keys (or, reversed, what was played rises from them).
    fn align_to_piano(&mut self) {
        self.view.start = if self.settings.reverse { self.pos - self.view.span } else { self.pos };
        self.clamp_view();
    }

    /// Hold a piano key down (or release it, with `None`).
    pub fn set_key(&mut self, key: Option<i32>) {
        self.engine.lock().unwrap().set_key(key, self.settings.tone_volume * self.settings.volume);
    }

    /// How far the display can be scrolled and zoomed out: the length of
    /// the track, or in edit mode some way past the project's last clip.
    fn view_limit(&self) -> f64 {
        match (&self.edit, self.mode) {
            (Some(edit), Mode::Edit) => edit.view_limit(),
            _ => self.duration(),
        }
    }

    pub fn clamp_view(&mut self) {
        let duration = self.view_limit().max(MIN_SPAN);
        self.view.span = self.view.span.clamp(MIN_SPAN, duration);
        if self.vertical() {
            // The playhead can sit on the piano edge at either end of the track.
            self.view.start = self.view.start.clamp(-self.view.span, duration);
        } else {
            self.view.start = self.view.start.clamp(0.0, duration - self.view.span);
        }
        let top = self.top_pitch();
        let range = (self.view.pitch_hi - self.view.pitch_lo).clamp(6.0, top - PITCH_MIN);
        self.view.pitch_lo = self.view.pitch_lo.clamp(PITCH_MIN, top - range);
        self.view.pitch_hi = self.view.pitch_lo + range;
    }

    /// Zoom the timeline by `factor` (> 1 zooms out) keeping `anchor` in place.
    pub fn zoom_time(&mut self, factor: f64, anchor: f64) {
        let rel = (anchor - self.view.start) / self.view.span;
        self.view.span = (self.view.span * factor).clamp(MIN_SPAN, self.view_limit().max(MIN_SPAN));
        self.view.start = anchor - rel * self.view.span;
        self.clamp_view();
    }

    fn follow_playhead(&mut self, now: f64) {
        if !self.playing || !matches!(self.drag, Drag::None) || now - self.last_pan < 2.0 {
            return;
        }
        if self.vertical() {
            if self.settings.follow != Follow::Off {
                self.align_to_piano();
            }
            return;
        }
        match self.settings.follow {
            Follow::Off => {}
            Follow::Page if self.session.speed < 0.0 => {
                // Backwards, pages turn the other way.
                if self.pos < self.view.start + self.view.span * 0.03 || self.pos > self.view.start + self.view.span {
                    self.view.start = self.pos - self.view.span * 0.97;
                }
            }
            Follow::Page => {
                if self.pos < self.view.start || self.pos > self.view.start + self.view.span * 0.97 {
                    self.view.start = self.pos - self.view.span * 0.03;
                }
            }
            Follow::Centred => self.view.start = self.pos - self.view.span * 0.5,
        }
        self.clamp_view();
    }

    fn set_fullscreen(&mut self, on: bool, ctx: &egui::Context) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    // ------------------------------------------------------------ hotkeys

    fn hotkeys(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
            self.open_dialog(ctx);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Comma)) {
            self.show_preferences = !self.show_preferences;
        }
        if ctx.text_edit_focused() {
            return;
        }
        if self.mode == Mode::Edit {
            self.edit_hotkeys(ctx);
        }
        let key = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let shift = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, k));

        if key(Key::E) {
            self.set_mode(if self.mode == Mode::Edit { Mode::Play } else { Mode::Edit });
        }
        if key(Key::Space) {
            self.toggle_play();
        }
        if key(Key::F) || key(Key::F11) {
            self.set_fullscreen(!self.fullscreen, ctx);
        }
        if key(Key::Escape) {
            if self.fullscreen {
                self.set_fullscreen(false, ctx);
            } else if self.loop_anchor.take().is_none() && self.session.selection.take().is_some() {
                self.touch_session();
            }
        }
        if key(Key::V) {
            let views = ViewMode::choices(self.settings.playlist_view, self.has_midi());
            let i = views.iter().position(|&m| m == self.settings.view).unwrap_or(0);
            self.settings.view = views[(i + 1) % views.len()];
        }
        if shift(Key::B) {
            self.add_bookmark(true);
        }
        if key(Key::B) {
            self.add_bookmark(false);
        }
        if key(Key::OpenBracket) || key(Key::PageUp) {
            self.previous_bookmark();
        }
        if key(Key::CloseBracket) || key(Key::PageDown) {
            self.next_bookmark();
        }
        const DIGITS: [Key; 9] =
            [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        for (n, k) in DIGITS.into_iter().enumerate() {
            if key(k) {
                if let Some(time) = self.session.bookmarks.get(n).map(|b| b.time) {
                    self.seek_and_show(time);
                }
            }
        }
        if key(Key::N) {
            self.playlist_step(1, ctx);
        }
        if key(Key::P) {
            self.playlist_step(-1, ctx);
        }
        if key(Key::T) {
            self.set_keep_pitch(!self.settings.keep_pitch);
        }
        if key(Key::L) {
            self.settings.loop_mode = match self.settings.loop_mode {
                LoopMode::Off if self.session.selection.is_some() => LoopMode::Selection,
                LoopMode::Off => LoopMode::Section,
                _ => LoopMode::Off,
            };
        }
        // Loop in / out points at the playhead.
        if key(Key::I) && self.loaded.is_some() {
            self.loop_in();
        }
        if key(Key::O) && self.loaded.is_some() {
            self.loop_out();
        }
        for (k, step) in [(Key::ArrowLeft, -1.0), (Key::ArrowRight, 1.0)] {
            if key(k) {
                self.seek_and_show(self.pos + self.settings.seek_step * step);
            }
            if shift(k) {
                self.seek_and_show(self.pos + self.settings.seek_step_large * step);
            }
        }
        if key(Key::Home) {
            self.seek_and_show(0.0);
        }
        if key(Key::ArrowUp) {
            self.nudge_speed(0.05);
        }
        if key(Key::ArrowDown) {
            self.nudge_speed(-0.05);
        }
        if key(Key::R) {
            self.toggle_reverse();
        }
        if key(Key::Equals) || key(Key::Plus) || shift(Key::Plus) || shift(Key::Equals) {
            self.zoom_time(0.5, self.pos.clamp(self.view.start, self.view.start + self.view.span));
        }
        if key(Key::Minus) {
            self.zoom_time(2.0, self.pos.clamp(self.view.start, self.view.start + self.view.span));
        }
        if key(Key::Z) {
            self.view.start = 0.0;
            self.view.span = self.view_limit();
            self.clamp_view();
        }
        if key(Key::F1) || shift(Key::Questionmark) || key(Key::Questionmark) || shift(Key::Slash) {
            self.show_help = !self.show_help;
        }
    }

    // ----------------------------------------------------------------- UI

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("Open…").on_hover_text("Open an audio file, a project or a playlist (Ctrl+O)").clicked() {
                self.open_dialog(ui.ctx());
            }
            let mut mode = self.mode;
            ui.selectable_value(&mut mode, Mode::Play, "Play").on_hover_text("Listen, loop and transcribe (E)");
            ui.selectable_value(&mut mode, Mode::Edit, "Edit").on_hover_text("Tracks, clips, recording and the mixer (E)");
            if mode != self.mode {
                self.set_mode(mode);
            }
            if self.mode == Mode::Edit && ui.button("New project…").on_hover_text("Start an empty project in a file of your choosing").clicked() {
                self.new_project_dialog(ui.ctx());
            }
            match (&self.loading, &self.loaded) {
                (Some(loading), _) => {
                    ui.label(format!("Loading {}…", loading.name));
                }
                (None, Some(loaded)) => {
                    ui.label(RichText::new(&loaded.track.name).strong());
                    ui.weak(format!("{} Hz", loaded.track.sample_rate));
                    if loaded.basic_synth {
                        ui.colored_label(ui.visuals().warn_fg_color, "basic tones").on_hover_text(
                            "No SoundFont was found, so this MIDI file is played with a plain built-in tone.\n\
                             Choose a SoundFont (.sf2) in Preferences for real instrument sounds.",
                        );
                    }
                    let specs = &loaded.spectrograms;
                    let progress = specs.iter().map(|s| s.progress()).sum::<f32>() / specs.len().max(1) as f32;
                    if progress < 1.0 {
                        ui.weak(format!("· analysing {:.0}%", progress * 100.0));
                    }
                }
                _ => {}
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("?").on_hover_text("Keyboard shortcuts (F1)").clicked() {
                    self.show_help = !self.show_help;
                }
                if ui.button("Preferences").on_hover_text("Preferences (Ctrl+,)").clicked() {
                    self.show_preferences = !self.show_preferences;
                }
                if self.mode == Mode::Play {
                    for &mode in ViewMode::choices(self.settings.playlist_view, self.has_midi()).iter().rev() {
                        ui.selectable_value(&mut self.settings.view, mode, mode.label());
                    }
                    ui.weak("View (V)");
                }
                if let Some(error) = &self.output.error {
                    ui.colored_label(ui.visuals().warn_fg_color, "No sound").on_hover_text(error);
                }
            });
        });
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        if self.mode == Mode::Edit && self.edit.is_some() {
            return self.inspector(ui);
        }
        ui.add_space(4.0);
        // With the playlist as a view of its own, the sidebar is all bookmarks.
        let tab = if self.settings.playlist_view { SidebarTab::Bookmarks } else { self.settings.sidebar };
        ui.horizontal(|ui| {
            if self.settings.playlist_view {
                ui.label(RichText::new("Bookmarks").size(15.0).strong());
                return;
            }
            ui.selectable_value(&mut self.settings.sidebar, SidebarTab::Bookmarks, RichText::new("Bookmarks").size(15.0));
            ui.selectable_value(&mut self.settings.sidebar, SidebarTab::Playlist, RichText::new("Playlist").size(15.0));
        });
        ui.separator();
        // Display settings live at the bottom, folded away until wanted. The
        // list above gets whatever height they left free on the last frame.
        let total = ui.available_height();
        let list_height = (total - self.settings_height - 14.0).max(80.0);
        match tab {
            SidebarTab::Bookmarks => self.bookmark_list(ui, list_height),
            SidebarTab::Playlist => self.playlist(ui, list_height),
        }
        ui.separator();
        let settings = egui::ScrollArea::vertical()
            .id_salt("display-settings")
            .max_height(ui.available_height())
            .show(ui, |ui| self.display_settings(ui));
        let height = settings.content_size.y.min(total - 94.0);
        if height != self.settings_height {
            self.settings_height = height;
            ui.ctx().request_repaint();
        }
    }

    fn playlist_controls(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if self.confirm_delete { "Really delete?" } else { "Delete" };
                let delete = ui.button(label).on_hover_text("Delete this playlist (the audio files are untouched)");
                if delete.clicked() {
                    if self.confirm_delete || self.library.playlist().tracks.is_empty() {
                        self.library.remove_playlist();
                        self.playlist_sort = None;
                        self.library_dirty = true;
                        self.confirm_delete = false;
                    } else {
                        self.confirm_delete = true;
                    }
                } else if !delete.hovered() {
                    self.confirm_delete = false;
                }
                if ui.button("New").on_hover_text("Start a new, empty playlist").clicked() {
                    self.library.add_playlist();
                    self.playlist_sort = None;
                    self.library_dirty = true;
                }
                let mut chosen = self.library.current;
                egui::ComboBox::from_id_salt("playlists")
                    .width(ui.available_width())
                    .selected_text(self.library.playlist().name.clone())
                    .show_ui(ui, |ui| {
                        for (i, playlist) in self.library.playlists.iter().enumerate() {
                            ui.selectable_value(&mut chosen, i, format!("{} ({})", playlist.name, playlist.tracks.len()));
                        }
                    });
                if chosen != self.library.current {
                    self.library.current = chosen;
                    self.playlist_sort = None;
                    self.library_dirty = true;
                }
            });
        });
        ui.horizontal(|ui| {
            ui.weak("Name");
            let name = &mut self.library.playlist_mut().name;
            if ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY)).changed() {
                self.library_dirty = true;
            }
        });
        ui.horizontal(|ui| {
            if ui.button("+ Files…").on_hover_text("Add audio files or playlists (or drop several on the window)").clicked() {
                self.add_dialog(ui.ctx());
            }
            let current = self.current_path.clone().filter(|p| self.library.playlist().position(Some(p)).is_none());
            if ui
                .add_enabled(current.is_some(), egui::Button::new("+ Current track"))
                .on_hover_text("Add the track that is open now")
                .clicked()
            {
                self.add_to_playlist(current.into_iter().collect());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let enabled = !self.library.playlist().tracks.is_empty();
                if ui
                    .add_enabled(enabled, egui::Button::new("Export…"))
                    .on_hover_text("Save this playlist as M3U, PLS or XSPF")
                    .clicked()
                {
                    self.export_dialog(ui.ctx());
                }
            });
        });
    }

    /// The playlist as a compact list, for the sidebar.
    fn playlist(&mut self, ui: &mut Ui, height: f32) {
        self.playlist_controls(ui);
        ui.add_space(2.0);
        let mut action = None;
        let tracks = &self.library.playlist().tracks;
        let current = self.library.playlist().position(self.current_path.as_deref());
        let list_height = (height - 82.0).max(60.0);
        egui::ScrollArea::vertical().max_height(list_height).auto_shrink([false, false]).show(ui, |ui| {
            if tracks.is_empty() {
                ui.weak("This playlist is empty.\nAdd files, or drop several on the window.");
            }
            for (i, path) in tracks.iter().enumerate() {
                ui.horizontal(|ui| {
                    let playing = current == Some(i);
                    let colour = if playing { ACCENT } else { ui.visuals().weak_text_color() };
                    let number = RichText::new(format!("{}", i + 1)).color(colour).monospace();
                    ui.add_sized([18.0, 18.0], egui::Label::new(number));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Remove from the playlist").clicked() {
                            action = Some(PlaylistAction::Remove(i));
                        }
                        if ui.add_enabled(i + 1 < tracks.len(), egui::Button::new(RichText::new("↓").monospace()).small()).clicked() {
                            action = Some(PlaylistAction::Move(i, i + 1));
                        }
                        if ui.add_enabled(i > 0, egui::Button::new(RichText::new("↑").monospace()).small()).clicked() {
                            action = Some(PlaylistAction::Move(i, i - 1));
                        }
                        let name = path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy();
                        let mut text = RichText::new(name);
                        if playing {
                            text = text.color(ACCENT);
                        }
                        let row = egui::Button::new(text).frame(false).truncate();
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            if ui.add(row).on_hover_text(path.to_string_lossy()).clicked() {
                                action = Some(PlaylistAction::Open(path.clone()));
                            }
                        });
                    });
                });
            }
        });
        self.apply_playlist_action(action, ui.ctx());
    }

    fn apply_playlist_action(&mut self, action: Option<PlaylistAction>, ctx: &egui::Context) {
        let Some(action) = action else { return };
        let was_sorted = self.playlist_sort.take();
        match action {
            PlaylistAction::Open(path) => {
                self.playlist_sort = was_sorted;
                self.autoplay = self.playing;
                self.open(&path, ctx);
                return;
            }
            PlaylistAction::Remove(i) => drop(self.library.playlist_mut().tracks.remove(i)),
            PlaylistAction::Move(from, to) => self.library.playlist_mut().tracks.swap(from, to),
            PlaylistAction::Sort(column) => {
                // A second click on the same column reverses it.
                let ascending = was_sorted != Some((column, true));
                let tracks = std::mem::take(&mut self.library.playlist_mut().tracks);
                let mut entries: Vec<_> = tracks.into_iter().map(|p| (self.meta.get(&p).cloned(), p)).map(|(m, p)| (p, m)).collect();
                metadata::sort(&mut entries, column, ascending);
                self.library.playlist_mut().tracks = entries.into_iter().map(|e| e.0).collect();
                self.playlist_sort = Some((column, ascending));
            }
        }
        self.library_dirty = true;
    }

    /// The playlist as a full view: a table with sortable metadata columns.
    fn playlist_table(&mut self, ui: &mut Ui) {
        use egui_extras::{Column, TableBuilder};
        self.meta.poll();
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.scope(|ui| {
                ui.set_max_width(460.0);
                self.playlist_controls(ui);
            });
            ui.separator();

            let tracks = self.library.playlist().tracks.clone();
            let metas: Vec<Option<Meta>> = tracks.iter().map(|p| self.meta.get(p).cloned()).collect();
            let current = self.library.playlist().position(self.current_path.as_deref());
            let sorted = self.playlist_sort;
            let mut action = None;
            if tracks.is_empty() {
                ui.weak("This playlist is empty. Add files, or drop several on the window.");
                return;
            }
            let text_column = |width: f32| Column::initial(width).at_least(60.0).clip(true);
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(Sense::click())
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::exact(34.0))
                .column(Column::remainder().at_least(120.0).clip(true))
                .column(text_column(170.0))
                .column(text_column(170.0))
                .column(Column::exact(58.0))
                .column(Column::exact(64.0))
                .column(Column::exact(58.0))
                .column(Column::exact(88.0))
                .header(24.0, |mut header| {
                    header.col(|ui| drop(ui.strong("#")));
                    for (label, column) in [
                        ("Title", SortColumn::Title),
                        ("Artist", SortColumn::Artist),
                        ("Album", SortColumn::Album),
                        ("Track", SortColumn::TrackNumber),
                        ("Length", SortColumn::Length),
                        ("Type", SortColumn::Kind),
                    ] {
                        let mut clicked = false;
                        let (_, cell) = header.col(|ui| {
                            let button = egui::Button::new(RichText::new(label).strong()).frame(false);
                            let response = ui.add(button).on_hover_text("Sort the playlist by this column");
                            clicked = response.clicked();
                            if let Some((_, ascending)) = sorted.filter(|s| s.0 == column) {
                                // A small arrow: up for ascending.
                                let c = response.rect.right_center() + vec2(9.0, 0.0);
                                let d = if ascending { -3.5 } else { 3.5 };
                                ui.painter().add(Shape::convex_polygon(
                                    vec![c + vec2(-4.0, -d), c + vec2(4.0, -d), c + vec2(0.0, d)],
                                    ACCENT,
                                    Stroke::NONE,
                                ));
                            }
                        });
                        // The whole header cell is the target, not just its text.
                        if clicked || cell.clicked() {
                            action = Some(PlaylistAction::Sort(column));
                        }
                    }
                    header.col(|_| {});
                })
                .body(|body| {
                    body.rows(24.0, tracks.len(), |mut row| {
                        let i = row.index();
                        let (path, meta) = (&tracks[i], metas[i].as_ref());
                        let playing = current == Some(i);
                        row.set_selected(playing);
                        let unreadable = meta.is_some_and(|m| m.unreadable);
                        let cell = |ui: &mut Ui, text: String| {
                            let mut text = RichText::new(text);
                            if unreadable {
                                text = text.weak();
                            }
                            ui.add(egui::Label::new(text).truncate().selectable(false));
                        };
                        let optional = |value: Option<&String>| value.cloned().unwrap_or_default();
                        row.col(|ui| {
                            let colour = if playing { ACCENT } else { ui.visuals().weak_text_color() };
                            ui.label(RichText::new(format!("{}", i + 1)).color(colour).monospace());
                        });
                        row.col(|ui| cell(ui, metadata::display_title(path, meta)));
                        row.col(|ui| cell(ui, optional(meta.and_then(|m| m.artist.as_ref()))));
                        row.col(|ui| cell(ui, optional(meta.and_then(|m| m.album.as_ref()))));
                        row.col(|ui| cell(ui, meta.and_then(|m| m.track_number).map(|n| n.to_string()).unwrap_or_default()));
                        row.col(|ui| {
                            let length = match meta {
                                None => "…".to_owned(),
                                Some(m) if m.unreadable => "missing".to_owned(),
                                Some(m) => m.duration.map(|d| format_time(d, 0)).unwrap_or_default(),
                            };
                            cell(ui, length);
                        });
                        row.col(|ui| cell(ui, metadata::kind(path)));
                        row.col(|ui| {
                            let arrow = |glyph: &str| egui::Button::new(RichText::new(glyph).monospace()).small();
                            if ui.add_enabled(i > 0, arrow("↑")).on_hover_text("Move up").clicked() {
                                action = Some(PlaylistAction::Move(i, i - 1));
                            }
                            if ui.add_enabled(i + 1 < tracks.len(), arrow("↓")).on_hover_text("Move down").clicked() {
                                action = Some(PlaylistAction::Move(i, i + 1));
                            }
                            if ui.small_button("×").on_hover_text("Remove from the playlist").clicked() {
                                action = Some(PlaylistAction::Remove(i));
                            }
                        });
                        if row.response().on_hover_text(path.to_string_lossy()).clicked() && action.is_none() {
                            action = Some(PlaylistAction::Open(path.clone()));
                        }
                    });
                });
            self.apply_playlist_action(action, ui.ctx());
        });
    }

    fn bookmark_list(&mut self, ui: &mut Ui, height: f32) {
        ui.horizontal(|ui| {
            ui.weak("B drops one at the playhead");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(self.loaded.is_some(), egui::Button::new("+ Add"))
                    .on_hover_text("Drop a bookmark at the playhead (B; Shift+B to name it)")
                    .clicked()
                {
                    self.add_bookmark(true);
                }
            });
        });
        ui.add_space(2.0);
        let list_height = (height - 26.0).max(60.0);
        let mut seek = None;
        let mut delete = None;
        let mut edited = false;
        let current = self.session.bookmarks.iter().rposition(|b| b.time <= self.pos + 1e-6);
        egui::ScrollArea::vertical().max_height(list_height).auto_shrink([false, false]).show(ui, |ui| {
            if self.session.bookmarks.is_empty() {
                ui.weak("No bookmarks yet.");
            }
            for (i, bookmark) in self.session.bookmarks.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    let number = if i < 9 { format!("{}", i + 1) } else { "·".to_owned() };
                    let colour = if current == Some(i) { BOOKMARK } else { ui.visuals().weak_text_color() };
                    ui.add_sized([14.0, 18.0], egui::Label::new(RichText::new(number).color(colour).monospace()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Delete bookmark").clicked() {
                            delete = Some(bookmark.id);
                        }
                        let time = RichText::new(format_time(bookmark.time, 1)).monospace();
                        if ui.add(egui::Button::new(time).frame(false)).on_hover_text("Jump here").clicked() {
                            seek = Some(bookmark.time);
                        }
                        let mut edit =
                            egui::TextEdit::singleline(&mut bookmark.label).desired_width(f32::INFINITY).show(ui);
                        if self.focus_label == Some(bookmark.id) {
                            // Focus with the label selected, so typing replaces it.
                            self.focus_label = None;
                            edit.response.request_focus();
                            let all = egui::text::CCursorRange::select_all(&edit.galley);
                            edit.state.cursor.set_char_range(Some(all));
                            edit.state.store(ui.ctx(), edit.response.id);
                        }
                        edited |= edit.response.changed();
                    });
                });
            }
        });
        if let Some(time) = seek {
            self.seek_and_show(time);
        }
        if let Some(id) = delete {
            self.session.bookmarks.retain(|b| b.id != id);
            edited = true;
        }
        if edited {
            self.touch_session();
        }
    }

    fn preferences_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_preferences;
        egui::Window::new("Preferences").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            let section = |ui: &mut Ui, title: &str| {
                ui.add_space(6.0);
                ui.label(RichText::new(title).strong());
            };
            let grid = |ui: &mut Ui, id: &str, contents: &mut dyn FnMut(&mut Ui)| {
                egui::Grid::new(id).num_columns(2).spacing([16.0, 6.0]).min_col_width(150.0).show(ui, |ui| contents(ui));
            };
            let settings = &mut self.settings;
            let defaults = Settings::default();

            ui.label(RichText::new("Playback").strong());
            let mut keep_pitch = settings.keep_pitch;
            grid(ui, "playback", &mut |ui| {
                ui.label("Speed changes");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut keep_pitch, "Keep pitch (time-stretch)")
                        .on_hover_text("Off: plain resampling like a tape machine, so pitch follows speed");
                    reset_button(ui, &mut keep_pitch, defaults.keep_pitch);
                });
                ui.end_row();
                ui.label("Fastest speed");
                ui.horizontal(|ui| {
                    let mut percent = settings.speed_limit * 100.0;
                    slider(ui, &mut percent, defaults.speed_limit * 100.0, |v| {
                        egui::Slider::new(v, 100.0..=MAX_SPEED * 100.0).step_by(10.0).suffix("%")
                    })
                    .on_hover_text("How far the speed control goes");
                    settings.speed_limit = percent / 100.0;
                    reset_button(ui, &mut settings.speed_limit, defaults.speed_limit);
                });
                ui.end_row();
                ui.label("Speed control");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut settings.speed_signed, "Runs through zero into reverse").on_hover_text(
                        "On: the speed control goes from minus the fastest speed to plus it, so dragging it below \
                         zero plays backwards.\nOff: it starts at 25%, and only the Reverse checkbox turns playback round",
                    );
                    reset_button(ui, &mut settings.speed_signed, defaults.speed_signed);
                });
                ui.end_row();
                ui.label("Recording latency");
                ui.horizontal(|ui| {
                    slider(ui, &mut settings.record_latency_ms, defaults.record_latency_ms, |v| egui::Slider::new(v, 0.0..=500.0).step_by(1.0).suffix(" ms"))
                        .on_hover_text("New recordings are placed this much earlier, to make up for the delay\nbetween hearing the playback and the recording arriving");
                    reset_button(ui, &mut settings.record_latency_ms, defaults.record_latency_ms);
                });
                ui.end_row();
                ui.label("Track height");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut settings.independent_track_heights, "Each track its own height").on_hover_text(
                        "Off: the tracks in edit mode are all one height, and zooming or dragging an edge resizes them together.\n\
                         On: Ctrl+wheel over a track's name, Alt+wheel over it, or dragging its lower edge resizes just that track\n\
                         (remembered per project). The − / + buttons still resize every track",
                    );
                    reset_button(ui, &mut settings.independent_track_heights, defaults.independent_track_heights);
                });
                ui.end_row();
                ui.label("Project audio");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut settings.stream_clips, "Stream clips from disk").on_hover_text(
                        "On: clips are played straight from their files, so a project takes little memory however long it is.                          Files that are not already float WAVs at the project's sample rate are converted once, into the                          cache folder inside the project's media folder.
Off: every file is decoded into memory.
                         Takes effect when a project is next opened",
                    );
                    reset_button(ui, &mut settings.stream_clips, defaults.stream_clips);
                });
                ui.end_row();
                ui.label("");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut settings.clean_media, "Automatically clean up unused audio files (data can be lost)").on_hover_text(
                        "Deletes audio files in a project's media folder (recordings, processed and frozen audio, converted                          copies) once nothing uses them: neither the project nor anything undo or redo can still bring back.
                         Undo history lasts until the project is closed, so what was undone or deleted before then is gone for good",
                    );
                    reset_button(ui, &mut settings.clean_media, defaults.clean_media);
                });
                ui.end_row();
                ui.label("When a track ends");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut settings.auto_advance, "Play the next one in the playlist")
                        .on_hover_text("Unless a loop is on");
                    reset_button(ui, &mut settings.auto_advance, defaults.auto_advance);
                });
                ui.end_row();
                ui.label("Gap between loop repeats");
                ui.horizontal(|ui| {
                    slider(ui, &mut settings.loop_gap, Settings::default().loop_gap, |v| egui::Slider::new(v, 0.0..=4.0).step_by(0.25).suffix(" s"));
                    reset_button(ui, &mut settings.loop_gap, defaults.loop_gap);
                });
                ui.end_row();
                ui.label("Arrow keys seek");
                ui.horizontal(|ui| {
                    slider(ui, &mut settings.seek_step, Settings::default().seek_step, |v| egui::Slider::new(v, 0.5..=10.0).step_by(0.5).suffix(" s"));
                    reset_button(ui, &mut settings.seek_step, defaults.seek_step);
                });
                ui.end_row();
                ui.label("Shift + arrow keys seek");
                ui.horizontal(|ui| {
                    slider(ui, &mut settings.seek_step_large, Settings::default().seek_step_large, |v| egui::Slider::new(v, 5.0..=60.0).step_by(5.0).suffix(" s"));
                    reset_button(ui, &mut settings.seek_step_large, defaults.seek_step_large);
                });
                ui.end_row();
            });

            section(ui, "Display");
            grid(ui, "display", &mut |ui| {
                ui.label("Follow the playhead");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("follow").width(190.0).selected_text(settings.follow.label()).show_ui(
                        ui,
                        |ui| {
                            for follow in Follow::ALL {
                                ui.selectable_value(&mut settings.follow, follow, follow.label());
                            }
                        },
                    );
                    reset_button(ui, &mut settings.follow, defaults.follow);
                });
                ui.end_row();
                ui.label("Playlist");
                let hint = "On: the playlist is a view like the waveform and spectrogram (V cycles to it, F makes \
                            it full screen), shown as a table with title, artist, album and length columns that \
                            sort the playlist when clicked.\nOff: a compact list in the sidebar";
                ui.horizontal(|ui| {
                    let toggled =
                        ui.checkbox(&mut settings.playlist_view, "Show as a full view with metadata columns").on_hover_text(hint).changed();
                    if toggled | reset_button(ui, &mut settings.playlist_view, defaults.playlist_view) {
                        // Show the result of the change straight away.
                        if settings.playlist_view {
                            settings.view = ViewMode::Playlist;
                        } else {
                            settings.sidebar = SidebarTab::Playlist;
                        }
                    }
                });
                ui.end_row();
                if crate::wayland_session_with_x11() {
                    ui.label("Dropping files");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut settings.x11_on_wayland, "Run through X11 (takes effect on restart)").on_hover_text(
                            "Files cannot be dropped onto a native Wayland window, so by default the player\n\
                             runs through X11 on Wayland desktops. Turn this off to run natively: text may be\n\
                             sharper with fractional display scaling, but dropping files will not work",
                        );
                        reset_button(ui, &mut settings.x11_on_wayland, defaults.x11_on_wayland);
                    });
                    ui.end_row();
                }
                ui.label("Interface size");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("scale")
                        .width(190.0)
                        .selected_text(format!("{:.0}%", settings.ui_scale * 100.0))
                        .show_ui(ui, |ui| {
                            for scale in [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 2.0] {
                                ui.selectable_value(&mut settings.ui_scale, scale, format!("{:.0}%", scale * 100.0));
                            }
                        });
                    reset_button(ui, &mut settings.ui_scale, defaults.ui_scale);
                });
                ui.end_row();
            });

            section(ui, "Sound");
            let font_label = match (&settings.soundfont, midi::system_soundfont()) {
                _ if self.soundfont_loading.is_some() => "Loading…".to_owned(),
                (Some(path), _) => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                (None, Some(path)) => format!("{} (system)", path.file_name().unwrap_or_default().to_string_lossy()),
                (None, None) => "None found".to_owned(),
            };
            let has_font = self.soundfont.is_some();
            let (mut choose_font, mut clear_font) = (false, false);
            let key_before = (settings.key_sound, settings.key_program);
            grid(ui, "sound", &mut |ui| {
                ui.label("SoundFont").on_hover_text("The instrument sounds used to play MIDI files, and optionally the piano");
                ui.horizontal(|ui| {
                    ui.label(&font_label);
                    choose_font |= ui.button("Choose…").on_hover_text("Pick a SoundFont (.sf2) file").clicked();
                    if settings.soundfont.is_some() {
                        clear_font |= ui.button("Use default").on_hover_text("Go back to the system's SoundFont, if any").clicked();
                    }
                });
                ui.end_row();
                ui.label("Piano keys play");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut settings.key_sound, KeySound::Sine, "Sine wave");
                    ui.add_enabled_ui(has_font, |ui| {
                        ui.selectable_value(&mut settings.key_sound, KeySound::SoundFont, "SoundFont instrument")
                            .on_disabled_hover_text("Needs a SoundFont");
                    });
                    reset_button(ui, &mut settings.key_sound, defaults.key_sound);
                });
                ui.end_row();
                ui.label("Piano instrument");
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(has_font && settings.key_sound == KeySound::SoundFont, |ui| {
                        egui::ComboBox::from_id_salt("key-program")
                            .width(190.0)
                            .selected_text(midi::GM_NAMES[settings.key_program as usize & 127])
                            .show_ui(ui, |ui| {
                                for (program, name) in midi::GM_NAMES.iter().enumerate() {
                                    ui.selectable_value(&mut settings.key_program, program as u8, *name);
                                }
                            });
                    });
                    reset_button(ui, &mut settings.key_program, defaults.key_program);
                });
                ui.end_row();
            });
            if let Some(error) = &self.soundfont_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            let key_changed = key_before != (settings.key_sound, settings.key_program);

            ui.add_space(8.0);
            ui.weak("Spectrogram and waveform settings are at the bottom of the sidebar.");
            ui.add_space(10.0);
            ui.separator();
            if ui.button("Reset to defaults").clicked() {
                let defaults = Settings::default();
                // Not preferences as such: where you are, not how you like it.
                let keep = (settings.last_dir.take(), settings.sidebar, settings.view, settings.volume, settings.loop_mode);
                *settings = Settings { last_dir: keep.0, sidebar: keep.1, view: keep.2, volume: keep.3, loop_mode: keep.4, ..defaults };
                keep_pitch = settings.keep_pitch;
            }
            if keep_pitch != self.settings.keep_pitch {
                self.set_keep_pitch(keep_pitch);
            }
            if choose_font {
                self.soundfont_dialog(ui.ctx());
            }
            if clear_font {
                self.settings.soundfont = None;
                self.load_soundfont(ui.ctx());
            } else if key_changed {
                self.apply_key_sound();
            }
        });
        self.show_preferences = open;
    }

    fn display_settings(&mut self, ui: &mut Ui) {
        let settings = &mut self.settings;
        let mut show_piano_range = false;
        let slider_width = (ui.available_width() - 150.0).max(60.0);
        ui.spacing_mut().slider_width = slider_width;
        egui::CollapsingHeader::new(RichText::new("Spectrogram").strong()).id_salt("spectrogram-settings").show(ui, |ui| {
            if settings.stereo.spectrogram.is_pair() {
                // Left and right are both on show, each in its own colours.
                let width = ui.available_width() - 60.0;
                for (name, theme) in [("left", &mut settings.stereo.theme_left), ("right", &mut settings.stereo.theme_right)] {
                    ui.horizontal(|ui| {
                        theme_combo(ui, name, theme, width);
                        ui.label(name);
                    });
                    theme_swatch(ui, *theme, ui.available_width() - 8.0);
                }
                if settings.stereo.spectrogram == SpectrogramSource::Overlaid {
                    ui.horizontal(|ui| {
                        let blend = &mut settings.stereo.blend;
                        egui::ComboBox::from_id_salt("blend").width(width).selected_text(blend.label()).show_ui(ui, |ui| {
                            for choice in Blend::ALL {
                                ui.selectable_value(blend, choice, choice.label());
                            }
                        });
                        ui.label("blend").on_hover_text(
                            "How the two channels' colours combine where they overlap.\n\
                             Added, with complementary schemes such as Amber and Azure, shows centred sound \
                             in white and sound on one side in that side's colour",
                        );
                    });
                }
            } else {
                theme_combo(ui, "theme", &mut settings.theme, ui.available_width() - 8.0);
                theme_swatch(ui, settings.theme, ui.available_width() - 8.0);
            }
            slider(ui, &mut settings.range_db, Settings::default().range_db, |v| egui::Slider::new(v, 30.0..=100.0).step_by(1.0).suffix(" dB").text("range"))
                .on_hover_text("Dynamic range shown: lower hides quiet detail");
            slider(ui, &mut settings.brightness_db, Settings::default().brightness_db, |v| egui::Slider::new(v, -20.0..=30.0).step_by(1.0).suffix(" dB").text("brightness"))
                .on_hover_text("Raise to bring out quiet notes, lower if loud ones wash out");
            let combo_width = ui.available_width() - 70.0;
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("freq-scale").width(combo_width).selected_text(settings.freq_scale.label()).show_ui(
                    ui,
                    |ui| {
                        for scale in FreqScale::ALL {
                            ui.selectable_value(&mut settings.freq_scale, scale, scale.label());
                        }
                    },
                );
                ui.label("axis").on_hover_text(
                    "How frequency is spread along the pitch axis.\n\
                     Pitch: every semitone the same size. Mel: closer to how pitch is heard, compressing the top.\n\
                     Linear: every hertz the same size, so harmonics are evenly spaced",
                );
            });
            egui::ComboBox::from_id_salt("level-scale").width(combo_width).selected_text(settings.level_scale.label()).show_ui(
                ui,
                |ui| {
                    for scale in LevelScale::ALL {
                        ui.selectable_value(&mut settings.level_scale, scale, scale.label());
                    }
                },
            );
            slider(ui, &mut settings.contrast, Settings::default().contrast, |v| egui::Slider::new(v, 0.4..=2.5).step_by(0.05).text("contrast"))
                .on_hover_text("Above 1 darkens the quiet parts so peaks stand out; below 1 lifts them");
            ui.checkbox(&mut settings.smooth, "Smooth").on_hover_text("Blend between cells instead of showing them as blocks");
            ui.checkbox(&mut settings.octave_lines, "Octave lines").on_hover_text("A line at every C");
            ui.checkbox(&mut settings.semitone_lines, "Semitone lines")
                .on_hover_text("A faint line between every pair of notes, when zoomed in far enough");
            ui.checkbox(&mut settings.harmonics, "Harmonics of the hovered pitch").on_hover_text(
                "Marks where the overtones of the pitch under the cursor would lie,\nto tell a played note from an overtone of a lower one",
            );
            ui.add_enabled_ui(settings.harmonics, |ui| {
                slider(ui, &mut settings.harmonic_count, Settings::default().harmonic_count, |v| {
                    egui::Slider::new(v, 2..=256).logarithmic(true).text("harmonics")
                })
                .on_hover_text("The highest overtone marked. Where they crowd together only some are drawn");
            });
            ui.separator();
            ui.label("Analysis").on_hover_text("Changing these analyses the track again");
            let analysis = &mut settings.analysis;
            egui::Grid::new("analysis").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                let width = (ui.available_width() - 62.0).max(80.0);
                ui.label("Pitch").on_hover_text(
                    "FFT window length. Higher separates close notes better but blurs when they start and stop;\n\
                     lower does the opposite",
                );
                egui::ComboBox::from_id_salt("resolution").width(width).selected_text(analysis.resolution.label()).show_ui(
                    ui,
                    |ui| {
                        for resolution in Resolution::ALL {
                            let samples = resolution.window();
                            let text = if analysis.multi_resolution {
                                format!("{} · {}–{} samples", resolution.label(), samples, samples * 4)
                            } else {
                                format!("{} · {} samples", resolution.label(), samples * 2)
                            };
                            ui.selectable_value(&mut analysis.resolution, resolution, text);
                        }
                    },
                );
                ui.end_row();
                ui.label("Time").on_hover_text("How often a column is taken. Finer steps cost more memory and time to analyse");
                egui::ComboBox::from_id_salt("time-step").width(width).selected_text(analysis.time_step.label()).show_ui(
                    ui,
                    |ui| {
                        for step in TimeStep::ALL {
                            ui.selectable_value(&mut analysis.time_step, step, step.label());
                        }
                    },
                );
                ui.end_row();
                ui.label("Window").on_hover_text("The shape applied to each slice of audio before the FFT");
                egui::ComboBox::from_id_salt("window").width(width).selected_text(analysis.window.label()).show_ui(ui, |ui| {
                    for window in WindowShape::ALL {
                        ui.selectable_value(&mut analysis.window, window, window.label());
                    }
                });
                ui.end_row();
            });
            ui.checkbox(&mut analysis.multi_resolution, "Longer windows for low notes").on_hover_text(
                "On: bass notes get windows four times longer than the treble, so each is resolved where it matters.\n\
                 Off: one window length for every pitch, like a conventional spectrogram",
            );
            ui.checkbox(&mut analysis.to_nyquist, "Up to half the sample rate").on_hover_text(
                "Off: the spectrogram stops at C9 (about 8.4 kHz), above the highest note of a piano.\n\
                 On: it runs to the highest frequency the file can hold (22 kHz for CD audio)",
            );
            if *analysis != Analysis::default() && ui.small_button("Reset analysis").clicked() {
                *analysis = Analysis::default();
            }
            ui.separator();
            ui.checkbox(&mut settings.piano_mode, "Piano mode").on_hover_text(
                "Piano along the bottom, low notes on the left, with time running vertically above it.\n\
                 With playhead following on, the playhead stays on the piano's edge",
            );
            ui.add_enabled(settings.piano_mode, egui::Checkbox::new(&mut settings.reverse, "Reverse direction")).on_hover_text(
                "Off: what is coming falls from the top towards the piano.\n\
                 On: what has been played rises from the piano",
            );
            slider(ui, &mut settings.tone_volume, Settings::default().tone_volume, |v| egui::Slider::new(v, 0.0..=1.0).show_value(false).text("piano tone volume"))
                .on_hover_text("Click or drag on the piano to hear a note");
            show_piano_range = ui.button("Show all 88 keys").clicked();
        });
        egui::CollapsingHeader::new(RichText::new("Waveform").strong()).id_salt("waveform-settings").show(ui, |ui| {
            slider(ui, &mut settings.wave_zoom, Settings::default().wave_zoom, |v| egui::Slider::new(v, 1.0..=32.0).logarithmic(true).suffix("×").text("zoom"))
                .on_hover_text("Magnify quiet passages; loud ones clip at the edge");
            ui.checkbox(&mut settings.wave_log, "Decibel scale")
                .on_hover_text("Shows level over a 60 dB range, so quiet detail is visible next to loud");
            ui.checkbox(&mut settings.wave_centre_line, "Centre line");
            ui.separator();
            ui.checkbox(&mut settings.oscilloscope, "Oscilloscope mode").on_hover_text(
                "Show the waveform as a live trace of the audio at the playhead, instead of along the timeline.\n\
                 Each trace starts where the signal crosses zero going up, so steady notes stand still",
            );
            ui.add_enabled_ui(settings.oscilloscope, |ui| {
                slider(ui, &mut settings.scope_ms, Settings::default().scope_ms, |v| egui::Slider::new(v, 2.0..=200.0).logarithmic(true).suffix(" ms").text("length"))
                    .on_hover_text("How much audio one trace shows: shorter for high notes, longer for low");
                ui.checkbox(&mut settings.scope_xy, "Left against right")
                    .on_hover_text("A vectorscope: mono sound is a vertical line, wide stereo spreads sideways,\nout-of-phase sound lies flat");
            });
            ui.horizontal(|ui| {
                ui.color_edit_button_srgb(&mut settings.wave_colour);
                ui.label("Colour");
                if ui.small_button("Reset").clicked() {
                    settings.wave_colour = Settings::default().wave_colour;
                }
            });
            if settings.view == ViewMode::Both {
                ui.weak("Drag the divider between waveform and spectrogram to resize them.");
            }
        });
        let stereo = &mut settings.stereo;
        egui::CollapsingHeader::new(RichText::new("Stereo").strong()).id_salt("stereo-settings").show(ui, |ui| {
            let combo = |ui: &mut Ui, id: &str, selected: &str, contents: &mut dyn FnMut(&mut Ui)| {
                egui::ComboBox::from_id_salt(id).width((ui.available_width() - 88.0).max(90.0)).selected_text(selected).show_ui(ui, contents);
            };
            ui.horizontal(|ui| {
                combo(ui, "listen", stereo.listen.label(), &mut |ui| {
                    for listen in Listen::ALL {
                        ui.selectable_value(&mut stereo.listen, listen, listen.label());
                    }
                });
                ui.label("listen to").on_hover_text(
                    "Which part of the stereo image plays.\n\
                     Side removes whatever is in the centre (often the lead vocal), leaving what is panned;\n\
                     Mid is the opposite",
                );
            });
            slider(ui, &mut stereo.balance, Stereo::default().balance, |v| egui::Slider::new(v, -1.0..=1.0).step_by(0.05).text("balance"))
                .on_hover_text("Left to right. Turns down the far side");
            slider(ui, &mut stereo.width, Stereo::default().width, |v| egui::Slider::new(v, 0.0..=2.0).step_by(0.05).text("width")).on_hover_text(
                "Mid/side processing: scales the side signal.\n0 is mono, 1 is unchanged, 2 is twice as wide",
            );
            ui.checkbox(&mut stereo.invert_right, "Invert right channel")
                .on_hover_text("Flips the right channel's polarity first, which swaps what counts as mid and side");
            ui.separator();
            ui.horizontal(|ui| {
                combo(ui, "wave-channels", stereo.wave.label(), &mut |ui| {
                    for wave in WaveChannels::ALL {
                        ui.selectable_value(&mut stereo.wave, wave, wave.label());
                    }
                });
                ui.label("waveform").on_hover_text("Which channels the waveform (and oscilloscope) draws, each in its own lane");
            });
            ui.horizontal(|ui| {
                combo(ui, "spectrogram-source", stereo.spectrogram.label(), &mut |ui| {
                    for source in SpectrogramSource::ALL {
                        ui.selectable_value(&mut stereo.spectrogram, source, source.label());
                    }
                });
                ui.label("spectrogram").on_hover_text(
                    "Which signal the spectrogram analyses. \"What is heard\" follows the channel chosen above.\n\
                     Left and right can also be shown together: side by side, each with its own piano, or \
                     overlaid in two colour schemes (chosen under Spectrogram).\n\
                     Changing it analyses the track again",
                );
            });
            if *stereo != Stereo::default() && ui.small_button("Reset stereo").clicked() {
                *stereo = Stereo::default();
            }
        });
        if show_piano_range {
            self.view.pitch_lo = PITCH_MIN;
            self.view.pitch_hi = 108.5;
        }
        ui.add_space(2.0);
    }

    /// Start the loop selection at the playhead.
    fn loop_in(&mut self) {
        let end = self.session.selection.map_or(self.duration(), |s| s.1);
        let end = if end > self.pos { end } else { self.duration() };
        self.session.selection = Some((self.pos, end));
        self.settings.loop_mode = LoopMode::Selection;
        self.touch_session();
    }

    /// End the loop selection at the playhead.
    fn loop_out(&mut self) {
        let start = self.session.selection.map_or(0.0, |s| s.0);
        let start = if start < self.pos { start } else { 0.0 };
        self.session.selection = Some((start, self.pos));
        self.settings.loop_mode = LoopMode::Selection;
        self.touch_session();
    }

    fn loop_combo(&mut self, ui: &mut Ui, width: f32) {
        egui::ComboBox::from_id_salt(ui.next_auto_id())
            .width(width)
            .selected_text(self.settings.loop_mode.label())
            .show_ui(ui, |ui| {
                for mode in LoopMode::ALL {
                    ui.selectable_value(&mut self.settings.loop_mode, mode, mode.label());
                }
            })
            .response
            .on_hover_text(
                "What to repeat (L toggles)\nSelection: drag across the display, or press I / O\n\
                 Bookmark section: between the bookmarks around the playhead",
            );
    }

    fn transport(&mut self, ui: &mut Ui) {
        let duration = self.duration();
        ui.add_space(4.0);
        // The usual full-song seek bar: elapsed, bar, total.
        ui.horizontal(|ui| {
            let mono = |t: f64| RichText::new(format_time(t, 0)).monospace();
            ui.label(mono(self.pos));
            let width = (ui.available_width() - 52.0).max(50.0);
            let (rect, response) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click_and_drag());
            self.seek_bar(ui, rect, &response);
            ui.label(mono(duration));
        });
        let narrow = ui.available_width() < 1100.0;
        ui.horizontal(|ui| {
            let enabled = self.loaded.is_some();
            if icon_button(ui, Icon::Previous, enabled).on_hover_text("Previous bookmark ( [ )").clicked() {
                self.previous_bookmark();
            }
            let icon = if self.playing { Icon::Pause } else { Icon::Play };
            if icon_button(ui, icon, enabled).on_hover_text("Play / pause (Space)").clicked() {
                self.toggle_play();
            }
            if icon_button(ui, Icon::Next, enabled).on_hover_text("Next bookmark ( ] )").clicked() {
                self.next_bookmark();
            }
            ui.checkbox(&mut self.settings.return_on_pause, "Return")
                .on_hover_text("When pausing, put the playhead back where playback started");
            ui.separator();
            ui.label("Loop");
            self.loop_combo(ui, 130.0);
            // Without a keyboard, I and O need buttons of their own.
            if cfg!(target_os = "android") {
                if ui.add_enabled(enabled, egui::Button::new("In")).on_hover_text("Start the loop here (I)").clicked() {
                    self.loop_in();
                }
                if ui.add_enabled(enabled, egui::Button::new("Out")).on_hover_text("End the loop here (O)").clicked() {
                    self.loop_out();
                }
            }
            if !narrow {
                ui.separator();
                self.speed_controls(ui);
            }
        });
        // A narrow window (a phone) puts speed and volume on a row of their own.
        if narrow {
            ui.horizontal(|ui| self.speed_controls(ui));
        }
        ui.add_space(2.0);
    }

    /// Speed, direction, pitch, then full screen and volume at the right.
    fn speed_controls(&mut self, ui: &mut Ui) {
        ui.label("Speed");
        let signed = self.settings.speed_signed;
        let limit = self.settings.speed_limit.clamp(1.0, MAX_SPEED) * 100.0;
        let speed = self.session.speed;
        let mut percent = if signed { speed * 100.0 } else { speed.abs() * 100.0 };
        let range = if signed { -limit..=limit } else { MIN_SPEED * 100.0..=limit };
        let slider = egui::Slider::new(&mut percent, range).step_by(1.0).suffix("%");
        let hint = if signed {
            "Playback speed (↑ / ↓); below zero plays backwards. Double-click for normal speed"
        } else {
            "Playback speed (↑ / ↓). Double-click for normal speed"
        };
        let response = ui.add(slider).on_hover_text(hint);
        if double_clicked(ui, &response) {
            self.set_speed(self.normal_speed());
        } else if response.changed() {
            self.set_speed(if signed { percent / 100.0 } else { (percent / 100.0).copysign(speed) });
        }
        let normal = self.normal_speed();
        if ui.add_enabled(speed != normal, egui::Button::new("1×")).on_hover_text("Back to normal speed").clicked() {
            self.set_speed(normal);
        }
        let mut reverse = speed < 0.0;
        if ui.checkbox(&mut reverse, "Reverse").on_hover_text("Play backwards (R)").changed() {
            self.toggle_reverse();
        }
        let mut keep_pitch = self.settings.keep_pitch;
        let hint = "On: time-stretch, so slowing down keeps the pitch.\n\
                    Off: plain resampling like a tape machine, so pitch follows speed (T)";
        if ui.checkbox(&mut keep_pitch, "Keep pitch").on_hover_text(hint).changed() {
            self.set_keep_pitch(keep_pitch);
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if self.fullscreen { "Exit full screen" } else { "Full screen" };
            if ui.button(label).on_hover_text("Toggle the full-screen display (F)").clicked() {
                self.set_fullscreen(!self.fullscreen, ui.ctx());
            }
            ui.separator();
            let slider = egui::Slider::new(&mut self.settings.volume, 0.0..=1.0).show_value(false);
            let volume = ui.add(slider);
            if double_clicked(ui, &volume) {
                self.settings.volume = Settings::default().volume;
            }
            if volume.changed() || double_clicked(ui, &volume) {
                self.engine.lock().unwrap().set_volume(self.settings.volume);
            }
            ui.label("Volume");
        });
    }

    fn seek_bar(&mut self, ui: &Ui, rect: Rect, response: &egui::Response) {
        let duration = self.duration();
        let painter = ui.painter_at(rect.expand(6.0));
        let groove = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
        painter.rect_filled(groove, CornerRadius::same(2), ui.visuals().extreme_bg_color);
        if duration <= 0.0 {
            return;
        }
        let x = |t: f64| rect.left() + (t / duration) as f32 * rect.width();
        if let Some(pointer) = response.interact_pointer_pos().filter(|_| response.is_pointer_button_down_on()) {
            let t = ((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * duration;
            self.seek_and_show(t);
        }
        // The stretch shown by the zoomed display.
        let window = Rect::from_x_y_ranges(
            x(self.view.start)..=x(self.view.start + self.view.span),
            groove.top() - 5.0..=groove.bottom() + 5.0,
        );
        painter.rect_filled(window, CornerRadius::same(2), Color32::from_white_alpha(18));
        if let Some((a, b)) = self.loop_region() {
            let band = Rect::from_x_y_ranges(x(a)..=x(b), groove.y_range());
            painter.rect_filled(band, CornerRadius::ZERO, LOOP.gamma_multiply(0.6));
        }
        let played = Rect::from_min_max(groove.min, pos2(x(self.pos), groove.bottom()));
        painter.rect_filled(played, CornerRadius::same(2), ACCENT.gamma_multiply(0.8));
        for bookmark in &self.session.bookmarks {
            let bx = x(bookmark.time);
            painter.vline(bx, groove.top() - 6.0..=groove.top() - 1.0, Stroke::new(1.5, BOOKMARK));
        }
        let radius = if response.hovered() || response.dragged() { 6.5 } else { 5.0 };
        painter.circle_filled(pos2(x(self.pos), groove.center().y), radius, ACCENT);
        if let Some(pointer) = response.hover_pos() {
            let t = ((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * duration;
            painter.text(
                pos2(pointer.x, rect.top() - 2.0),
                Align2::CENTER_BOTTOM,
                format_time(t, 0),
                FontId::monospace(10.0),
                ui.visuals().text_color(),
            );
        }
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        const KEYS: &[(&str, &str)] = &[
            ("Space", "Play / pause"),
            ("← / →", "Seek back / forward (Shift: further)"),
            ("Home", "Back to the start"),
            ("↑ / ↓", "Speed up / slow down by 5%"),
            ("T", "Speed keeps pitch (time-stretch) on / off"),
            ("R", "Play backwards / forwards"),
            ("E", "Play mode / edit mode"),
            ("Edit mode", ""),
            ("Drag a clip", "Move it, also to another track (Alt: no snapping)"),
            ("Drag a clip's edge", "Trim it"),
            ("Drag the squares at a clip's top", "Fade in / fade out"),
            ("S", "Split at the playhead"),
            ("X", "Crossfade the selected clip with those it overlaps"),
            ("Delete", "Delete the clip, or cut the loop selection from the track"),
            ("Ctrl+D", "Duplicate the clip"),
            ("Ctrl+Z / Ctrl+Shift+Z", "Undo / redo"),
            ("Ctrl+R", "Record / stop recording"),
            ("M", "Show or hide the mixer"),
            ("Ctrl+wheel, Shift+wheel", "Zoom and scroll the timeline"),
            ("N / P", "Next / previous track in the playlist"),
            ("B", "Drop a bookmark at the playhead (Shift+B: and name it)"),
            ("[ / ]", "Previous / next bookmark (also PgUp / PgDn)"),
            ("1 – 9", "Jump to bookmark 1 – 9"),
            ("L", "Loop on / off"),
            ("I / O", "Set the loop start / end at the playhead"),
            ("Esc", "Leave full screen, or clear the selection"),
            ("V", "Cycle the views"),
            ("F", "Full-screen display"),
            ("+ / −", "Zoom in / out"),
            ("Z", "Zoom out to the whole track"),
            ("Ctrl+O", "Open a file or playlist"),
            ("Ctrl+,", "Preferences"),
        ];
        const MOUSE: &[(&str, &str)] = &[
            ("Click or drag", "Move the playhead"),
            ("Ctrl+click", "Place loop points: start, then end; after that, move the nearer one"),
            ("Ctrl+drag", "Select a loop region (drag its edges to adjust)"),
            ("Click the piano", "Play that note"),
            ("Drag the divider", "Resize waveform against spectrogram"),
            ("Double-click a slider", "Put it back to its default"),
            ("Right-drag", "Pan the display"),
            ("Scroll", "Zoom the timeline (Shift: pan)"),
            ("Alt+scroll", "Zoom the pitch axis"),
            ("Scroll on the piano", "Pan the pitch axis (Ctrl: zoom)"),
            ("Drag a bookmark flag", "Move the bookmark"),
        ];
        let mut open = self.show_help;
        egui::Window::new("Shortcuts").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            for (title, rows) in [("Keyboard", KEYS), ("Mouse, in the display", MOUSE)] {
                ui.label(RichText::new(title).strong());
                egui::Grid::new(title).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                    for (keys, action) in rows {
                        ui.label(RichText::new(*keys).monospace().color(ACCENT));
                        ui.label(*action);
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);
            }
        });
        self.show_help = open;
    }

    fn empty_state(&self, ui: &mut Ui) {
        ui.centered_and_justified(|ui| match &self.loading {
            Some(loading) => {
                let done = loading.progress.load(Ordering::Relaxed) as f32 / 10.0;
                ui.label(format!("Decoding {}… {done:.0}%", loading.name));
            }
            None => {
                ui.weak("Open an audio file (Ctrl+O), or drop one here.");
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        // On Android the window runs under the status and navigation bars;
        // the app keeps to the part they leave.
        #[cfg(target_os = "android")]
        if let Some(safe) = crate::android::safe_area(ui.ctx()).map(|r| r.intersect(ui.max_rect())) {
            if safe != ui.max_rect() {
                ui.scope_builder(egui::UiBuilder::new().max_rect(safe), |ui| self.frame(ui));
                return;
            }
        }
        self.frame(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_recording();
        if let Some(edit) = &mut self.edit {
            let _ = edit.close();
        }
        self.session_dirty |= self.loaded.is_some();
        self.save_session();
        self.save_settings();
        self.library.save();
    }
}

impl App {
    /// One frame of the whole interface, inside `ui`.
    fn frame(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        self.poll_background(&ctx);
        let finished;
        {
            let mut engine = self.engine.lock().unwrap();
            self.pos = engine.position();
            self.playing = engine.is_playing();
            finished = engine.take_finished();
        }
        // A recording can run on past the end of what there is to play along to.
        if let Some(pos) = self.edit.as_ref().and_then(|e| e.recording_position()) {
            self.pos = pos;
            self.playing = true;
        } else if finished && self.mode == Mode::Edit {
            self.playing = false;
        } else if finished {
            // Move on through the playlist, unless a loop is being rehearsed.
            self.playing = true;
            let advance = self.settings.auto_advance && self.settings.loop_mode == LoopMode::Off && self.session.speed > 0.0;
            if !(advance && self.playlist_step(1, &ctx)) {
                self.playing = false;
                if self.settings.return_on_pause {
                    self.engine.lock().unwrap().seek(self.cue);
                    self.pos = self.cue;
                }
            }
        }
        let gone = match self.settings.view {
            ViewMode::Playlist => !self.settings.playlist_view,
            // The MIDI view only exists while a MIDI file is open.
            ViewMode::Midi => !self.has_midi() && self.loading.is_none(),
            _ => false,
        };
        if gone {
            self.settings.view = ViewMode::default();
        }
        self.hotkeys(&ctx);

        egui::Panel::bottom("transport").show(ui, |ui| self.transport(ui));
        if self.mode == Mode::Edit && self.edit.is_some() {
            // Folded, the mixer is just its title bar. (Separate panels, so the
            // height dragged for the open mixer is kept while it is folded.)
            let panel = if self.settings.mixer_open {
                egui::Panel::bottom("mixer")
            } else {
                egui::Panel::bottom("mixer-folded").resizable(false)
            };
            panel.show(ui, |ui| {
                self.mixer_header(ui);
                if self.settings.mixer_open {
                    self.mixer(ui);
                    ui.add_space(2.0);
                }
            });
        }
        if !self.fullscreen {
            egui::Panel::top("top").show(ui, |ui| {
                ui.add_space(3.0);
                self.top_bar(ui);
                ui.add_space(1.0);
            });
            egui::Panel::right("sidebar").default_size(260.0).size_range(200.0..=420.0).show(ui, |ui| self.sidebar(ui));
        }
        egui::CentralPanel::no_frame().show(ui, |ui| {
            if self.mode == Mode::Edit && self.loading.is_none() {
                self.edit_view(ui);
            } else if self.settings.view == ViewMode::Playlist {
                self.playlist_table(ui);
            } else if self.loaded.is_some() && self.loading.is_none() {
                self.display(ui);
            } else {
                self.empty_state(ui);
            }
        });
        if self.show_help {
            self.help_window(&ctx);
        }
        if self.show_preferences {
            self.preferences_window(&ctx);
        }
        crate::filedialog::show(&ctx);
        if ctx.zoom_factor() != self.settings.ui_scale {
            ctx.set_zoom_factor(self.settings.ui_scale);
        }

        // The speed stays within what the preferences now allow.
        if self.loaded.is_some() && self.settings.clamp_speed(self.session.speed) != self.session.speed {
            self.set_speed(self.session.speed);
        }
        self.settle_project(&ctx);
        self.reanalyse(&ctx);
        self.follow_playhead(now);
        let region = self.loop_region();
        {
            let mut engine = self.engine.lock().unwrap();
            engine.set_loop(region, self.settings.loop_gap);
            engine.set_stereo(self.settings.stereo.matrix());
        }

        if self.playing {
            ctx.request_repaint();
        } else if self.loading.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // Persist edits once the pointer and keyboard are idle.
        if !ctx.egui_is_using_pointer() && !ctx.text_edit_focused() {
            self.save_session();
            self.save_settings();
            if std::mem::take(&mut self.library_dirty) {
                self.library.save();
            }
        }
    }

}

/// Open a project: read it (a path that does not exist yet starts an
/// empty one), load the audio it uses, and mix it down to a track.
fn load_project(path: &Path, font: Option<&Arc<rustysynth::SoundFont>>, stream: bool, progress: &AtomicU32) -> Result<(Track, Editing), String> {
    let project = if path.exists() {
        Project::load(path)?
    } else {
        let new = Project::default();
        new.save(path)?;
        new
    };
    let mut pool = if stream { Pool::streaming(project.sample_rate, path) } else { Pool::new(project.sample_rate) };
    pool.load_all(&project, font, progress);
    let samples = mix::render(&project, &pool);
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Untitled".into());
    let track = Track { path: path.to_path_buf(), name, sample_rate: project.sample_rate, samples };
    Ok((track, Editing::new(project, pool, path.to_path_buf())))
}

#[derive(Clone, Copy)]
enum Icon {
    Play,
    Pause,
    Previous,
    Next,
}

/// Whether a widget was just double-clicked. Sliders only sense drags, so
/// this looks at the pointer itself; a double click that lands in a value
/// box being typed into does not count.
fn double_clicked(ui: &Ui, response: &egui::Response) -> bool {
    response.contains_pointer()
        && !ui.ctx().text_edit_focused()
        && ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary))
}

/// A slider that goes back to `default` when double-clicked.
pub(crate) fn slider<T: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut T,
    default: T,
    make: impl for<'a> FnOnce(&'a mut T) -> egui::Slider<'a>,
) -> egui::Response {
    let mut response = ui.add(make(value));
    if double_clicked(ui, &response) {
        *value = default;
        response.mark_changed();
    }
    response
}

/// In the preferences: a small button that puts a changed setting back to
/// its default, shown only while the setting differs from it.
fn reset_button<T: PartialEq>(ui: &mut Ui, value: &mut T, default: T) -> bool {
    if *value == default {
        return false;
    }
    let clicked = ui.small_button("Reset").on_hover_text("Back to the default").clicked();
    if clicked {
        *value = default;
    }
    clicked
}

/// A drop-down of the spectrogram themes, each with a sample.
fn theme_combo(ui: &mut Ui, id: &str, theme: &mut Theme, width: f32) {
    egui::ComboBox::from_id_salt(id).width(width).selected_text(theme.label()).show_ui(ui, |ui| {
        for choice in Theme::ALL {
            ui.horizontal(|ui| {
                theme_swatch(ui, choice, 48.0);
                ui.selectable_value(theme, choice, choice.label());
            });
        }
    });
}

/// A strip showing a spectrogram theme from quiet to loud.
fn theme_swatch(ui: &mut Ui, theme: Theme, width: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
    let steps = 48;
    for i in 0..steps {
        let [r, g, b] = theme.colour(i as f32 / (steps - 1) as f32);
        let x = |k: usize| rect.left() + rect.width() * k as f32 / steps as f32;
        let cell = Rect::from_x_y_ranges(x(i)..=x(i + 1) + 0.5, rect.y_range());
        ui.painter().rect_filled(cell, CornerRadius::ZERO, Color32::from_rgb(r, g, b));
    }
    ui.painter().rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, Color32::from_white_alpha(60)), egui::StrokeKind::Outside);
}

/// Absolute form of a path, so playlist entries survive a change of directory.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A transport button with a painted icon (no dependence on font glyphs).
fn icon_button(ui: &mut Ui, icon: Icon, enabled: bool) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(30.0, 24.0), sense);
    let visuals = ui.style().interact(&response);
    let colour = if enabled { visuals.fg_stroke.color } else { ui.visuals().weak_text_color() };
    ui.painter().rect_filled(rect, CornerRadius::same(4), visuals.bg_fill);
    let c = rect.center();
    let triangle = |x: f32, dir: f32| {
        Shape::convex_polygon(
            vec![pos2(x - 5.0 * dir, c.y - 6.0), pos2(x + 5.0 * dir, c.y), pos2(x - 5.0 * dir, c.y + 6.0)],
            colour,
            Stroke::NONE,
        )
    };
    let bar = |x: f32, w: f32| Shape::rect_filled(Rect::from_center_size(pos2(x, c.y), vec2(w, 12.0)), 0.0, colour);
    let painter = ui.painter();
    match icon {
        Icon::Play => drop(painter.add(triangle(c.x + 1.0, 1.0))),
        Icon::Pause => {
            painter.add(bar(c.x - 3.5, 4.0));
            painter.add(bar(c.x + 3.5, 4.0));
        }
        Icon::Previous => {
            painter.add(bar(c.x - 6.0, 2.5));
            painter.add(triangle(c.x + 1.5, -1.0));
        }
        Icon::Next => {
            painter.add(triangle(c.x - 1.5, 1.0));
            painter.add(bar(c.x + 6.0, 2.5));
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::format_time;

    #[test]
    fn time_formatting() {
        assert_eq!(format_time(0.0, 0), "0:00");
        assert_eq!(format_time(75.9, 0), "1:15");
        assert_eq!(format_time(75.25, 2), "1:15.25");
        assert_eq!(format_time(59.999, 1), "0:59.9");
        assert_eq!(format_time(3725.0, 0), "62:05");
    }
}
