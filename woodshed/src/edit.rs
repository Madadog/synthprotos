//! Edit mode: the multitrack timeline, the mixer and the inspector of a
//! project. Whatever is changed here is mixed down again once the pointer
//! is let go, and the result is what plays (and what play mode shows).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Modifiers, PointerButton, Pos2, Rangef, Rect,
    RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder,
};

use crate::analysis::Peaks;
use crate::app::{format_time, slider, App, Mode, ACCENT, BOOKMARK, LOOP};
use crate::effects::{db_to_gain, Effect};
use crate::mix;
use crate::project::{self, Clip, FadeShape, Output, Pool, Process, Project, Slot, Strip, TrackKind};
use crate::record::Recorder;
use crate::session::{Channel, LoopMode};
use crate::track::Track;

const HEADER_WIDTH: f32 = 176.0;
const TRACK_HEIGHT: f32 = 74.0;
const RULER_HEIGHT: f32 = 24.0;
const GRAB: f32 = 6.0;
const HANDLE: f32 = 9.0;
const RECORD: Color32 = Color32::from_rgb(230, 70, 70);

/// Which channel of the mixer the inspector shows.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Selected {
    Track(u64),
    Bus(u64),
    #[default]
    Master,
}

/// What a drag on the timeline is doing.
#[derive(Clone, Copy)]
enum Grab {
    None,
    Move { clip: u64, grab: f64 },
    TrimStart { clip: u64 },
    TrimEnd { clip: u64 },
    FadeIn { clip: u64 },
    FadeOut { clip: u64 },
    Scrub,
    Select { anchor: f64 },
    Pan,
}

struct Recording {
    recorder: Recorder,
    track: u64,
    start: f64,
}

/// An open project and everything edit mode keeps about it.
pub struct Editing {
    pub project: Project,
    pub path: PathBuf,
    pub pool: Pool,
    cache: mix::Cache,
    /// The project as last mixed down and saved.
    mixed: Project,
    /// A mixdown being made in the background.
    mixing: Option<std::sync::mpsc::Receiver<(Track, Peaks, mix::Cache)>>,
    /// Play mode's spectrogram is of an older mixdown.
    pub stale: bool,
    undo: Vec<Project>,
    redo: Vec<Project>,
    /// The change waiting to be mixed down is an undo or redo.
    stepped: bool,
    pub selected_clip: Option<u64>,
    pub selected: Selected,
    grab: Grab,
    recording: Option<Recording>,
    pub show_mixer: bool,
    snap: bool,
    /// Where each track's lane was drawn on the last frame.
    lanes: Vec<(u64, Rect)>,
    /// The effect being set up to apply to a clip in place.
    in_place: Effect,
}

impl Editing {
    pub fn new(project: Project, pool: Pool, cache: mix::Cache, path: PathBuf) -> Editing {
        Editing {
            mixed: project.clone(),
            project,
            path,
            pool,
            cache,
            stale: false,
            mixing: None,
            undo: Vec::new(),
            redo: Vec::new(),
            stepped: false,
            selected_clip: None,
            selected: Selected::Master,
            grab: Grab::None,
            recording: None,
            show_mixer: true,
            snap: true,
            lanes: Vec::new(),
            in_place: Effect::KINDS[0],
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    /// Where the playhead is while recording, which can run past the end of the mix.
    pub fn recording_position(&self) -> Option<f64> {
        self.recording.as_ref().map(|r| r.start + r.recorder.seconds())
    }

    /// How far the timeline can be scrolled: some way past the last clip.
    pub fn view_limit(&self) -> f64 {
        (self.project.length() + 30.0).max(60.0)
    }

    fn selected_track(&self) -> Option<u64> {
        match self.selected {
            Selected::Track(id) if self.project.track(id).is_some() => Some(id),
            _ => None,
        }
    }

    fn strip_mut(&mut self) -> Option<(&mut Strip, bool)> {
        match self.selected {
            Selected::Track(id) => self.project.track_mut(id).map(|t| {
                let frozen = t.frozen.is_some();
                (&mut t.strip, frozen)
            }),
            Selected::Bus(id) => self.project.buses.iter_mut().find(|b| b.id == id).map(|b| (&mut b.strip, false)),
            Selected::Master => Some((&mut self.project.master, false)),
        }
    }

    fn undo(&mut self) {
        if let Some(previous) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.project, previous));
            self.stepped = true;
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.project, next));
            self.stepped = true;
        }
    }

    /// Times worth snapping to: clip edges, other than those of `except`.
    fn snap_points(&self, except: Option<u64>) -> Vec<f64> {
        let clips = self.project.tracks.iter().flat_map(|t| &t.clips).filter(|c| Some(c.id) != except);
        clips.flat_map(|c| [c.start, c.end()]).chain([0.0]).collect()
    }

    /// Put files on the timeline as clips: the first on `track` (or a new
    /// one of the right kind), each of the others on a track of its own.
    fn add_files(&mut self, files: &[PathBuf], mut track: Option<u64>, start: f64, font: Option<&Arc<rustysynth::SoundFont>>) -> Result<(), String> {
        let mut problems = Vec::new();
        for file in files {
            let source = match self.pool.load(file, font) {
                Ok(source) => source,
                Err(e) => {
                    problems.push(format!("{}: {e}", file.file_name().unwrap_or_default().to_string_lossy()));
                    continue;
                }
            };
            let (length, kind) = (source.audio.duration(), if source.notes.is_some() { TrackKind::Midi } else { TrackKind::Audio });
            let fits = |id: &u64| self.project.track(*id).is_some_and(|t| t.kind == kind && t.frozen.is_none());
            let target = match track.take().filter(fits) {
                Some(id) => id,
                None => {
                    let id = self.project.add_track(kind);
                    let name = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    self.project.track_mut(id).unwrap().strip.name = name;
                    id
                }
            };
            self.selected_clip = self.project.add_clip(target, file, start, length);
            self.selected = Selected::Track(target);
        }
        if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
    }
}

/// A colour for each track, by its place in the list.
fn track_colour(index: usize) -> Color32 {
    const COLOURS: [[u8; 3]; 8] =
        [[96, 150, 220], [220, 150, 70], [110, 190, 120], [210, 100, 120], [160, 130, 220], [200, 190, 90], [90, 190, 190], [210, 130, 190]];
    let [r, g, b] = COLOURS[index % COLOURS.len()];
    Color32::from_rgb(r, g, b)
}

/// A small on/off button, lit in `colour` when on.
fn toggle(ui: &mut Ui, on: &mut bool, text: &str, colour: Color32, hint: &str) -> bool {
    let label = if *on { RichText::new(text).color(Color32::BLACK).strong() } else { RichText::new(text) };
    let mut button = egui::Button::new(label).min_size(vec2(22.0, 18.0));
    if *on {
        button = button.fill(colour);
    }
    let clicked = ui.add(button).on_hover_text(hint).clicked();
    if clicked {
        *on = !*on;
    }
    clicked
}

fn volume_slider(ui: &mut Ui, db: &mut f32, vertical: bool) {
    slider(ui, db, 0.0, |v| {
        let s = egui::Slider::new(v, -60.0..=12.0).suffix(" dB").fixed_decimals(1);
        if vertical { s.vertical() } else { s }
    })
    .on_hover_text("Volume. Double-click for 0 dB");
}

/// Controls for an effect's parameters. Returns whether anything changed.
fn effect_params(ui: &mut Ui, effect: &mut Effect) {
    let defaults = Effect::KINDS.iter().find(|k| k.name() == effect.name()).copied().unwrap_or(*effect);
    let mut default = defaults;
    let default_values: Vec<f32> = default.params().iter().map(|p| *p.value).collect();
    for (param, default) in effect.params().into_iter().zip(default_values) {
        let (name, range, unit, log) = (param.name, param.range, param.unit, param.logarithmic);
        slider(ui, param.value, default, |v| egui::Slider::new(v, range).suffix(unit).logarithmic(log).text(name));
    }
}

impl App {
    /// The project being edited, if the open file is one.
    fn editing(&mut self) -> Option<&mut Editing> {
        self.edit.as_mut()
    }

    /// Switch between play and edit mode.
    pub fn set_mode(&mut self, mode: Mode) {
        if mode == Mode::Play {
            self.stop_recording();
        }
        self.mode = mode;
        self.clamp_view();
    }

    /// Make a project beside the open audio file, with the file as the one
    /// clip of its first track, and open it for editing.
    pub fn make_project(&mut self, ctx: &egui::Context) {
        let Some(loaded) = &self.loaded else { return };
        let source = loaded.track.path.clone();
        let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Project".into());
        let dir = source.parent().unwrap_or(Path::new(".")).to_path_buf();
        let path = (1..)
            .map(|n| dir.join(if n == 1 { format!("{stem}.{}", project::EXTENSION) } else { format!("{stem} {n}.{}", project::EXTENSION) }))
            .find(|p| !p.exists())
            .unwrap();
        let mut new = Project { sample_rate: loaded.track.sample_rate, ..Project::default() };
        let kind = if loaded.midi.is_some() { TrackKind::Midi } else { TrackKind::Audio };
        let track = new.add_track(kind);
        new.track_mut(track).unwrap().strip.name = stem;
        new.add_clip(track, &source, 0.0, loaded.track.duration());
        match new.save(&path) {
            Ok(()) => {
                self.enter_edit = true;
                self.open(&path, ctx);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Mix the project down again if it has changed, and save it. Left
    /// until the pointer is idle, so a drag is one change (and one undo
    /// step). The mixing runs in the background; what is playing is
    /// swapped for the new mixdown when it is ready.
    pub fn settle_project(&mut self, ctx: &egui::Context) {
        let idle = !ctx.egui_is_using_pointer() && !ctx.text_edit_focused();
        let Some(edit) = self.edit.as_mut() else { return };
        if let Some((track, peaks, cache)) = edit.mixing.as_ref().and_then(|rx| rx.try_recv().ok()) {
            edit.mixing = None;
            edit.cache = cache;
            edit.stale = true;
            if let Some(loaded) = self.loaded.as_mut() {
                let track = Arc::new(track);
                self.engine.lock().unwrap().replace_track(track.clone());
                loaded.peaks = Arc::new(peaks);
                loaded.track = track;
            }
            self.clamp_view();
        }
        let Some(edit) = self.edit.as_mut().filter(|e| idle && e.mixing.is_none() && e.project != e.mixed) else { return };
        let before = std::mem::replace(&mut edit.mixed, edit.project.clone());
        // Undo and redo move through the history themselves; anything else is a new step.
        if !std::mem::take(&mut edit.stepped) {
            edit.undo.push(before);
            edit.redo.clear();
        }
        let (project, pool, mut cache, path) = (edit.project.clone(), edit.pool.clone(), edit.cache.clone(), edit.path.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let samples = mix::render(&project, &pool, &mut cache);
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let track = Track { path, name, sample_rate: project.sample_rate, samples };
            let peaks = Peaks::build(&track);
            let _ = tx.send((track, peaks, cache)).map(|_| ctx.request_repaint());
        });
        edit.mixing = Some(rx);
        if let Err(e) = edit.project.save(&edit.path) {
            self.error = Some(e);
        }
    }

    pub fn toggle_recording(&mut self) {
        if self.edit.as_ref().is_some_and(|e| e.is_recording()) {
            return self.stop_recording();
        }
        let start = self.pos;
        let Some(edit) = self.edit.as_mut() else { return };
        // Record to the armed track, else the selected one, else a new one.
        let usable = |id: u64| edit.project.track(id).is_some_and(|t| t.kind == TrackKind::Audio && t.frozen.is_none());
        let armed = edit.project.tracks.iter().find(|t| t.armed && usable(t.id)).map(|t| t.id);
        let track = match armed.or(edit.selected_track().filter(|id| usable(*id))) {
            Some(id) => id,
            None => edit.project.add_track(TrackKind::Audio),
        };
        match Recorder::start() {
            Ok(recorder) => {
                edit.project.track_mut(track).unwrap().armed = true;
                edit.selected = Selected::Track(track);
                edit.recording = Some(Recording { recorder, track, start });
                self.engine.lock().unwrap().play();
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub fn stop_recording(&mut self) {
        let latency = self.settings.record_latency_ms as f64 / 1000.0;
        let Some(edit) = self.edit.as_mut() else { return };
        let Some(Recording { recorder, track, start }) = edit.recording.take() else { return };
        self.engine.lock().unwrap().pause();
        let rate = recorder.sample_rate;
        let samples = recorder.finish();
        if samples.len() < 64 {
            return;
        }
        let result = project::new_media_path(&edit.path, "take").and_then(|file| {
            project::write_wav(&file, rate, &samples)?;
            let length = edit.pool.insert(&file, rate, &samples, None).audio.duration();
            // What was played along to was heard, and so recorded, a little late.
            let begin = start - latency;
            let clip = edit.project.add_clip(track, &file, begin.max(0.0), length + begin.min(0.0)).ok_or("The track cannot take a clip")?;
            edit.project.clip_mut(clip).unwrap().offset = (-begin).max(0.0);
            edit.selected_clip = Some(clip);
            Ok(())
        });
        self.error = result.err();
    }

    /// Files dropped on the window, or chosen with "Add clip", become clips.
    pub fn add_clips(&mut self, files: Vec<PathBuf>, ctx: &egui::Context) {
        let (pos, font) = (self.pos, self.soundfont.clone());
        let (view_start, view_span) = (self.view.start, self.view.span);
        let Some(edit) = self.edit.as_mut() else { return };
        // On the lane under the pointer, if there is one; else the selected track at the playhead.
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let under = pointer.and_then(|p| edit.lanes.iter().find(|(_, r)| r.contains(p)).map(|(id, r)| (*id, *r, p)));
        let (track, start) = match under {
            Some((id, rect, p)) => (Some(id), view_start + ((p.x - rect.left()) / rect.width()) as f64 * view_span),
            None => (edit.selected_track(), pos),
        };
        self.error = edit.add_files(&files, track, start.max(0.0), font.as_ref()).err();
    }

    pub fn edit_hotkeys(&mut self, ctx: &egui::Context) {
        if ctx.text_edit_focused() {
            return;
        }
        let key = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let command = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        let redo = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)) || command(Key::Y);
        if command(Key::R) {
            self.toggle_recording();
        }
        let (pos, selection) = (self.pos, self.session.selection);
        let Some(edit) = self.editing() else { return };
        if redo {
            edit.redo();
        } else if command(Key::Z) {
            edit.undo();
        }
        if command(Key::D) {
            if let Some(copy) = edit.selected_clip.and_then(|c| edit.project.duplicate(c)) {
                edit.selected_clip = Some(copy);
            }
        }
        if key(Key::M) {
            edit.show_mixer = !edit.show_mixer;
        }
        if key(Key::S) {
            edit.split_at(pos);
        }
        if key(Key::X) {
            if let Some(clip) = edit.selected_clip {
                edit.project.crossfade(clip);
            }
        }
        if key(Key::Delete) || key(Key::Backspace) {
            edit.delete(selection);
        }
    }

    /// The mixer: a strip per track, bus and VCA, and the master.
    pub fn mixer(&mut self, ui: &mut Ui) {
        let pos = self.pos;
        let master_level = self.loaded.as_ref().map_or(0.0, |l| {
            let centre = (pos * l.track.sample_rate as f64) as i64;
            (centre - 1200..centre + 1200).map(|i| l.track.stereo(i)).fold(0.0f32, |a, s| a.max(s[0].abs()).max(s[1].abs()))
        });
        let Some(edit) = self.edit.as_mut() else { return };
        let sr = edit.project.sample_rate;
        let mut remove = None;
        egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let buses: Vec<(u64, String)> = edit.project.buses.iter().map(|b| (b.id, b.strip.name.clone())).collect();
                let vcas: Vec<(u64, String, f32, bool)> =
                    edit.project.vcas.iter().map(|v| (v.id, v.name.clone(), v.volume_db, v.mute)).collect();
                let mut selected = edit.selected;
                for (index, lane) in edit.project.tracks.iter_mut().enumerate() {
                    let vca = lane.vca.and_then(|id| vcas.iter().find(|v| v.0 == id));
                    let gain = db_to_gain(lane.strip.volume_db + vca.map_or(0.0, |v| v.2));
                    let level = if lane.strip.mute || vca.is_some_and(|v| v.3) { 0.0 } else { edit.cache.level(lane.id, pos, sr) * gain };
                    let id = lane.id;
                    strip_frame(ui, selected == Selected::Track(id), track_colour(index), |ui| {
                        if strip_controls(ui, &mut lane.strip, level, true) {
                            selected = Selected::Track(id);
                        }
                        let output = match lane.output {
                            Output::Bus(bus) => buses.iter().find(|b| b.0 == bus).map_or("Master", |b| b.1.as_str()),
                            Output::Master => "Master",
                        };
                        egui::ComboBox::from_id_salt(("out", id)).width(74.0).selected_text(output).show_ui(ui, |ui| {
                            ui.selectable_value(&mut lane.output, Output::Master, "Master");
                            for (bus, name) in &buses {
                                ui.selectable_value(&mut lane.output, Output::Bus(*bus), name);
                            }
                        });
                        let name = vca.map_or("No VCA", |v| v.1.as_str());
                        egui::ComboBox::from_id_salt(("vca", id)).width(74.0).selected_text(name).show_ui(ui, |ui| {
                            ui.selectable_value(&mut lane.vca, None, "No VCA");
                            for (vca, name, ..) in &vcas {
                                ui.selectable_value(&mut lane.vca, Some(*vca), name);
                            }
                        });
                    });
                }
                for bus in &mut edit.project.buses {
                    let id = bus.id;
                    strip_frame(ui, selected == Selected::Bus(id), Color32::from_rgb(150, 150, 160), |ui| {
                        if strip_controls(ui, &mut bus.strip, 0.0, true) {
                            selected = Selected::Bus(id);
                        }
                        ui.weak("bus");
                        if ui.small_button("Remove").clicked() {
                            remove = Some(Selected::Bus(id));
                        }
                    });
                }
                for vca in &mut edit.project.vcas {
                    strip_frame(ui, false, Color32::from_rgb(190, 170, 110), |ui| {
                        ui.add(egui::TextEdit::singleline(&mut vca.name).desired_width(78.0));
                        ui.horizontal(|ui| {
                            volume_slider(ui, &mut vca.volume_db, true);
                            toggle(ui, &mut vca.mute, "M", Color32::from_rgb(230, 190, 60), "Mute every track on this VCA");
                        });
                        ui.weak("VCA");
                        if ui.small_button("Remove").clicked() {
                            remove = Some(Selected::Track(vca.id));
                        }
                    });
                }
                strip_frame(ui, selected == Selected::Master, ACCENT, |ui| {
                    if strip_controls(ui, &mut edit.project.master, master_level, false) {
                        selected = Selected::Master;
                    }
                });
                edit.selected = selected;
            });
        });
        match remove {
            Some(Selected::Bus(id)) => edit.project.remove_bus(id),
            Some(Selected::Track(id)) => edit.project.remove_vca(id),
            _ => {}
        }
    }

    /// The inspector: the selected clip, and the selected channel's effects.
    pub fn inspector(&mut self, ui: &mut Ui) {
        let pos = self.pos;
        let Some(edit) = self.edit.as_mut() else { return };
        let mut error = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.spacing_mut().slider_width = (ui.available_width() - 150.0).max(60.0);
            ui.add_space(4.0);
            ui.label(RichText::new("Clip").size(15.0).strong());
            let clip_id = edit.selected_clip.filter(|id| edit.project.clip(*id).is_some());
            let frozen = clip_id.is_some_and(|id| edit.project.clip(id).is_some_and(|(t, _)| t.frozen.is_some()));
            match clip_id {
                None => {
                    ui.weak("Click a clip to select it.");
                }
                Some(_) if frozen => {
                    ui.weak("This track is frozen: unfreeze it (F on the track) to change its clips.");
                }
                Some(id) => {
                    let source_length = edit.project.clip(id).and_then(|(_, c)| edit.pool.get(&c.source)).map_or(0.0, |s| s.audio.duration());
                    let clip = edit.project.clip_mut(id).unwrap();
                    ui.add(egui::TextEdit::singleline(&mut clip.name).desired_width(f32::INFINITY));
                    ui.horizontal(|ui| {
                        ui.label("starts");
                        ui.add(egui::DragValue::new(&mut clip.start).speed(0.01).range(0.0..=36000.0).suffix(" s").fixed_decimals(3));
                        ui.label("length");
                        let longest = (source_length - clip.offset).max(0.01);
                        ui.add(egui::DragValue::new(&mut clip.length).speed(0.01).range(0.01..=longest).suffix(" s").fixed_decimals(3));
                    });
                    slider(ui, &mut clip.gain_db, 0.0, |v| egui::Slider::new(v, -36.0..=24.0).suffix(" dB").text("gain"));
                    let longest = clip.length;
                    slider(ui, &mut clip.fade_in, 0.0, |v| egui::Slider::new(v, 0.0..=longest).suffix(" s").text("fade in"));
                    let longest = clip.length - clip.fade_in;
                    slider(ui, &mut clip.fade_out, 0.0, |v| egui::Slider::new(v, 0.0..=longest).suffix(" s").text("fade out"));
                    ui.horizontal(|ui| {
                        ui.label("Fades");
                        ui.selectable_value(&mut clip.fade_shape, FadeShape::EqualPower, "Equal power");
                        ui.selectable_value(&mut clip.fade_shape, FadeShape::Linear, "Linear");
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Split").on_hover_text("Cut in two at the playhead (S)").clicked() {
                            edit.split_at(pos);
                        }
                        if ui.button("Duplicate").on_hover_text("A copy straight after (Ctrl+D)").clicked() {
                            edit.selected_clip = edit.project.duplicate(id);
                        }
                        if ui.button("Crossfade").on_hover_text("Fade against the clips this one overlaps (X)").clicked() {
                            edit.project.crossfade(id);
                        }
                        if ui.button("Delete").on_hover_text("Delete").clicked() {
                            edit.project.remove_clip(id);
                        }
                    });
                    ui.add_space(4.0);
                    egui::CollapsingHeader::new("Process in place").id_salt("in-place").show(ui, |ui| {
                        ui.weak("Changes the clip's audio itself, writing a new file beside the project. Undo brings the old audio back.");
                        let mut process = None;
                        ui.horizontal(|ui| {
                            if ui.button("Normalize").on_hover_text("Bring the loudest point to full scale").clicked() {
                                process = Some(Process::Normalize);
                            }
                            if ui.button("Reverse").clicked() {
                                process = Some(Process::Reverse);
                            }
                        });
                        egui::ComboBox::from_id_salt("in-place-effect").selected_text(edit.in_place.name()).show_ui(ui, |ui| {
                            for kind in Effect::KINDS {
                                if ui.selectable_label(kind.name() == edit.in_place.name(), kind.name()).clicked() {
                                    edit.in_place = kind;
                                }
                            }
                        });
                        effect_params(ui, &mut edit.in_place);
                        if ui.button(format!("Apply {} to the clip", edit.in_place.name())).clicked() {
                            process = Some(Process::Effect(edit.in_place));
                        }
                        if let Some(process) = process {
                            error = project::process_clip(&mut edit.project, &mut edit.pool, &edit.path, id, process).err();
                        }
                    });
                }
            }
            ui.separator();
            let title = match edit.selected {
                Selected::Track(_) => "Track effects",
                Selected::Bus(_) => "Bus effects",
                Selected::Master => "Master effects",
            };
            ui.label(RichText::new(title).size(15.0).strong());
            let Some((strip, frozen)) = edit.strip_mut() else {
                ui.weak("Select a channel in the mixer or a track.");
                return;
            };
            ui.weak(strip.name.clone());
            ui.add_enabled_ui(!frozen, |ui| {
                let (mut remove, mut raise) = (None, None);
                for (i, slot) in strip.effects.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut slot.enabled, RichText::new(slot.effect.name()).strong());
                        if i > 0 && ui.small_button("up").on_hover_text("Move earlier in the chain").clicked() {
                            raise = Some(i);
                        }
                        if ui.small_button("×").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                    ui.push_id(i, |ui| ui.add_enabled_ui(slot.enabled, |ui| effect_params(ui, &mut slot.effect)));
                }
                if let Some(i) = raise {
                    strip.effects.swap(i, i - 1);
                }
                if let Some(i) = remove {
                    strip.effects.remove(i);
                }
                ui.menu_button("Add effect", |ui| {
                    for kind in Effect::KINDS {
                        if ui.button(kind.name()).clicked() {
                            strip.effects.push(Slot { effect: kind, enabled: true });
                        }
                    }
                });
            });
            if frozen {
                ui.weak("Frozen: the effects are part of the frozen audio.");
            }
        });
        if error.is_some() {
            self.error = error;
        }
    }

    /// The timeline: a toolbar, the ruler, and a lane of clips per track.
    pub fn edit_view(&mut self, ui: &mut Ui) {
        if self.edit.is_none() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.4);
                    ui.label("Editing works on projects: tracks of clips with a mixer.");
                    if self.loaded.is_some() {
                        if ui.button("Make a project from this file").on_hover_text("Creates a .woodshed project beside the file, with the file on its first track").clicked() {
                            self.make_project(ui.ctx());
                        }
                    } else {
                        ui.weak("Open a file to make a project from it, or use New project.");
                    }
                });
            });
            return;
        }
        self.edit_toolbar(ui);
        let duration = self.duration();
        let now = ui.input(|i| i.time);
        let full = ui.available_rect_before_wrap();
        let lanes_x = Rangef::new(full.left() + HEADER_WIDTH, full.right() - 12.0);
        let (start, span) = (self.view.start, self.view.span);
        let x_of = move |t: f64| lanes_x.min + ((t - start) / span) as f32 * lanes_x.span();
        let t_of = move |x: f32| start + ((x - lanes_x.min) / lanes_x.span()) as f64 * span;
        let per_point = span / lanes_x.span() as f64;

        // Zooming and sideways scrolling, anywhere over the timeline.
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| full.contains(*p) && p.x >= lanes_x.min) {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta() as f64));
            if zoom != 1.0 {
                self.zoom_time(1.0 / zoom, t_of(p.x));
            }
            if scroll.x != 0.0 {
                self.view.start -= scroll.x as f64 * per_point;
                self.last_pan = now;
                self.clamp_view();
            }
        }

        // The ruler: click or drag to move the playhead, Ctrl+drag for a loop.
        let ruler = Rect::from_x_y_ranges(lanes_x, full.top()..=full.top() + RULER_HEIGHT);
        let response = ui.interact(ruler, ui.scope_id().with("edit-ruler"), Sense::click_and_drag());
        let ctrl = ui.input(|i| i.modifiers.command);
        if let Some(p) = response.interact_pointer_pos() {
            let t = t_of(p.x).max(0.0);
            if ctrl && response.drag_started() {
                self.loop_anchor = Some(t);
            }
            match self.loop_anchor.filter(|_| response.dragged()) {
                Some(anchor) => {
                    self.session.selection = Some((anchor.min(t), anchor.max(t)));
                    self.settings.loop_mode = LoopMode::Selection;
                    self.touch_session();
                }
                None => self.seek(t.min(duration)),
            }
        }
        if response.drag_stopped() {
            self.loop_anchor = None;
        }
        let painter = ui.painter_at(Rect::from_min_max(full.min, pos2(full.right(), ruler.bottom())));
        painter.rect_filled(Rect::from_min_max(full.min, ruler.right_bottom()), CornerRadius::ZERO, Color32::from_rgb(28, 28, 34));
        draw_ticks(&painter.with_clip_rect(ruler), ruler, start, span);
        if let Some((a, b)) = self.session.selection {
            let band = Rect::from_x_y_ranges(x_of(a)..=x_of(b), ruler.bottom() - 4.0..=ruler.bottom());
            painter.with_clip_rect(ruler).rect_filled(band, CornerRadius::ZERO, LOOP);
        }
        for bookmark in &self.session.bookmarks {
            painter.with_clip_rect(ruler).vline(x_of(bookmark.time), ruler.y_range(), Stroke::new(1.0, BOOKMARK));
        }

        let body = Rect::from_min_max(pos2(full.left(), ruler.bottom()), full.max);
        let (pos, selection) = (self.pos, self.session.selection);
        let mut edit = self.edit.take().unwrap();
        let recording = edit.recording.as_ref().map(|r| (r.track, r.start, r.recorder.seconds()));
        let mut seek = None;
        let mut new_selection = None;
        let mut pan = 0.0;
        let mut remove_track = None;
        let mut freeze = None;
        let mut lanes = Vec::new();
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for index in 0..edit.project.tracks.len() {
                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), TRACK_HEIGHT), Sense::hover());
                    let header = Rect::from_min_max(row.min, pos2(lanes_x.min - 2.0, row.bottom()));
                    let lane_rect = Rect::from_x_y_ranges(lanes_x, row.y_range());
                    let colour = track_colour(index);
                    let id = edit.project.tracks[index].id;
                    lanes.push((id, lane_rect));

                    // ---- header
                    let chosen = edit.selected == Selected::Track(id);
                    let fill = if chosen { Color32::from_rgb(52, 54, 64) } else { Color32::from_rgb(36, 37, 43) };
                    ui.painter().rect_filled(header, CornerRadius::ZERO, fill);
                    ui.painter().rect_filled(Rect::from_min_size(header.min, vec2(4.0, header.height())), CornerRadius::ZERO, colour);
                    if ui.interact(header, ui.scope_id().with(("header", id)), Sense::click()).clicked() {
                        edit.selected = Selected::Track(id);
                    }
                    let lane = &mut edit.project.tracks[index];
                    let is_frozen = lane.frozen.is_some();
                    ui.scope_builder(UiBuilder::new().max_rect(header.shrink2(vec2(8.0, 3.0))), |ui| {
                        ui.spacing_mut().item_spacing = vec2(3.0, 2.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut lane.strip.name).desired_width(112.0));
                            ui.weak(if lane.kind == TrackKind::Midi { "MIDI" } else { "" });
                        });
                        ui.horizontal(|ui| {
                            toggle(ui, &mut lane.strip.mute, "M", Color32::from_rgb(230, 190, 60), "Mute");
                            toggle(ui, &mut lane.strip.solo, "S", Color32::from_rgb(110, 200, 120), "Solo");
                            if lane.kind == TrackKind::Audio {
                                toggle(ui, &mut lane.armed, "R", RECORD, "Arm: recording goes to this track");
                            }
                            let mut frozen = is_frozen;
                            let hint = "Freeze: render the clips and effects to a file that is played instead, \
                                        and lock them. Click again to unfreeze";
                            if toggle(ui, &mut frozen, "F", Color32::from_rgb(130, 190, 240), hint) {
                                freeze = Some((id, frozen));
                            }
                            if ui.small_button("×").on_hover_text("Delete this track").clicked() {
                                remove_track = Some(id);
                            }
                        });
                        ui.spacing_mut().slider_width = 70.0;
                        volume_slider(ui, &mut lane.strip.volume_db, false);
                    });

                    // ---- lane
                    let response = ui.interact(lane_rect, ui.scope_id().with(("lane", id)), Sense::click_and_drag());
                    let painter = ui.painter_at(lane_rect);
                    painter.rect_filled(lane_rect, CornerRadius::ZERO, Color32::from_rgb(20, 20, 25));
                    if let Some((a, b)) = selection {
                        let band = Rect::from_x_y_ranges(x_of(a)..=x_of(b), lane_rect.y_range());
                        painter.rect_filled(band, CornerRadius::ZERO, LOOP.gamma_multiply(0.10));
                    }
                    let clip_rect = |c: &Clip| Rect::from_x_y_ranges(x_of(c.start)..=x_of(c.end()).max(x_of(c.start) + 2.0), lane_rect.shrink(2.0).y_range());
                    // What part of which clip a point is on (topmost first).
                    let hit = |p: Pos2, clips: &[Clip]| -> Option<Grab> {
                        let clip = clips.iter().rev().find(|c| clip_rect(c).expand2(vec2(GRAB * 0.5, 0.0)).contains(p))?;
                        let (rect, id) = (clip_rect(clip), clip.id);
                        let top = p.y < rect.top() + HANDLE + 3.0;
                        Some(if top && (p.x - x_of(clip.start + clip.fade_in)).abs() <= HANDLE && rect.width() > 30.0 {
                            Grab::FadeIn { clip: id }
                        } else if top && (p.x - x_of(clip.end() - clip.fade_out)).abs() <= HANDLE && rect.width() > 30.0 {
                            Grab::FadeOut { clip: id }
                        } else if (p.x - rect.left()).abs() <= GRAB && rect.width() > 14.0 {
                            Grab::TrimStart { clip: id }
                        } else if (p.x - rect.right()).abs() <= GRAB && rect.width() > 14.0 {
                            Grab::TrimEnd { clip: id }
                        } else {
                            Grab::Move { clip: id, grab: t_of(p.x) - clip.start }
                        })
                    };
                    let clips = &edit.project.tracks[index].clips;
                    let hover = response.hover_pos().and_then(|p| hit(p, clips)).filter(|_| !is_frozen);
                    match hover {
                        Some(Grab::TrimStart { .. } | Grab::TrimEnd { .. } | Grab::FadeIn { .. } | Grab::FadeOut { .. }) => {
                            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal)
                        }
                        Some(Grab::Move { .. }) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                        _ => {}
                    }
                    let (origin, primary) = ui.input(|i| (i.pointer.press_origin(), i.pointer.button_down(PointerButton::Primary)));
                    if response.drag_started() {
                        let origin = origin.unwrap_or(lane_rect.center());
                        edit.grab = match hit(origin, clips) {
                            _ if !primary => Grab::Pan,
                            Some(grab) if !is_frozen => grab,
                            _ if ctrl => Grab::Select { anchor: t_of(origin.x).max(0.0) },
                            _ => Grab::Scrub,
                        };
                        if let Grab::Move { clip, .. } | Grab::TrimStart { clip } | Grab::TrimEnd { clip } | Grab::FadeIn { clip } | Grab::FadeOut { clip } = edit.grab {
                            edit.selected_clip = Some(clip);
                            edit.selected = Selected::Track(id);
                        }
                    }
                    if let (true, Some(p)) = (response.dragged(), response.interact_pointer_pos()) {
                        let alt = ui.input(|i| i.modifiers.alt);
                        let grabbed = match edit.grab {
                            Grab::Move { clip, .. } | Grab::TrimStart { clip } | Grab::TrimEnd { clip } => Some(clip),
                            _ => None,
                        };
                        let points: Vec<f64> = if edit.snap && !alt { edit.snap_points(grabbed).into_iter().chain([pos]).collect() } else { Vec::new() };
                        let snap = |t: f64| points.iter().copied().find(|s| (s - t).abs() < 7.0 * per_point).unwrap_or(t);
                        let t = t_of(p.x);
                        match edit.grab {
                            Grab::Move { clip, grab } => {
                                let target = edit.lanes.iter().find(|(_, r)| r.y_range().contains(p.y)).map(|(id, _)| *id);
                                if let Some(c) = edit.project.clip_mut(clip) {
                                    let begin = t - grab;
                                    // Either end can snap.
                                    let snapped = if snap(begin) != begin { snap(begin) } else { snap(begin + c.length) - c.length };
                                    c.start = snapped.max(0.0);
                                }
                                if let Some(target) = target {
                                    edit.project.move_to_track(clip, target);
                                }
                            }
                            Grab::TrimStart { clip } => {
                                if let Some(c) = edit.project.clip_mut(clip) {
                                    let begin = snap(t).clamp((c.start - c.offset).max(0.0), c.end() - 0.01);
                                    let moved = begin - c.start;
                                    (c.start, c.offset, c.length) = (begin, c.offset + moved, c.length - moved);
                                    c.fade_in = c.fade_in.min(c.length - c.fade_out).max(0.0);
                                }
                            }
                            Grab::TrimEnd { clip } => {
                                let source = edit.project.clip(clip).and_then(|(_, c)| edit.pool.get(&c.source)).map_or(f64::MAX, |s| s.audio.duration());
                                if let Some(c) = edit.project.clip_mut(clip) {
                                    c.length = (snap(t) - c.start).clamp(0.01, (source - c.offset).max(0.01));
                                    c.fade_out = c.fade_out.min(c.length - c.fade_in).max(0.0);
                                }
                            }
                            Grab::FadeIn { clip } => {
                                if let Some(c) = edit.project.clip_mut(clip) {
                                    c.fade_in = (t - c.start).clamp(0.0, c.length - c.fade_out);
                                }
                            }
                            Grab::FadeOut { clip } => {
                                if let Some(c) = edit.project.clip_mut(clip) {
                                    c.fade_out = (c.end() - t).clamp(0.0, c.length - c.fade_in);
                                }
                            }
                            Grab::Scrub => seek = Some(t),
                            Grab::Select { anchor } => new_selection = Some((anchor.min(t.max(0.0)), anchor.max(t))),
                            Grab::Pan => pan -= response.drag_delta().x as f64 * per_point,
                            Grab::None => {}
                        }
                    }
                    if response.drag_stopped() {
                        edit.grab = Grab::None;
                    }
                    if let Some(p) = response.interact_pointer_pos().filter(|_| response.clicked()) {
                        edit.selected = Selected::Track(id);
                        match hit(p, &edit.project.tracks[index].clips) {
                            Some(Grab::Move { clip, .. } | Grab::TrimStart { clip } | Grab::TrimEnd { clip } | Grab::FadeIn { clip } | Grab::FadeOut { clip }) => {
                                edit.selected_clip = Some(clip)
                            }
                            _ => {
                                edit.selected_clip = None;
                                seek = Some(t_of(p.x));
                            }
                        }
                    }

                    // ---- clips
                    let lane = &edit.project.tracks[index];
                    for clip in &lane.clips {
                        let rect = clip_rect(clip);
                        if rect.right() < lane_rect.left() || rect.left() > lane_rect.right() {
                            continue;
                        }
                        let chosen = edit.selected_clip == Some(clip.id);
                        let body = if is_frozen { colour.gamma_multiply(0.22) } else { colour.gamma_multiply(0.38) };
                        painter.rect_filled(rect, CornerRadius::same(3), body);
                        let visible = rect.intersect(lane_rect);
                        let inner = painter.with_clip_rect(visible);
                        match edit.pool.get(&clip.source) {
                            None => {
                                inner.text(visible.center(), Align2::CENTER_CENTER, "missing file", FontId::proportional(11.0), Color32::from_rgb(255, 120, 120));
                            }
                            Some(source) => match &source.notes {
                                Some(song) => draw_notes(&inner, rect, clip, song, x_of, colour),
                                None => {
                                    let sr = source.audio.sample_rate as f64;
                                    let (mid, half) = (rect.center().y + 5.0, rect.height() * 0.5 - 7.0);
                                    let gain = db_to_gain(clip.gain_db);
                                    for i in 0..visible.width().ceil() as usize {
                                        let x = visible.left() + i as f32;
                                        let (t0, t1) = (t_of(x) - clip.start, t_of(x + 1.0) - clip.start);
                                        let (lo, hi) = source.peaks.range(&source.audio, Channel::Mix, (t0 + clip.offset) * sr, (t1 + clip.offset) * sr);
                                        let g = gain * clip.fade_gain(t0.max(0.0));
                                        let (lo, hi) = ((lo * g).clamp(-1.0, 1.0), (hi * g).clamp(-1.0, 1.0));
                                        inner.vline(x + 0.5, mid - hi * half..=(mid - lo * half).max(mid - hi * half + 1.0), Stroke::new(1.0, colour));
                                    }
                                }
                            },
                        }
                        // The fades, as the lines the level follows.
                        let fade = Stroke::new(1.0, Color32::from_white_alpha(170));
                        let (fade_in, fade_out) = (x_of(clip.start + clip.fade_in), x_of(clip.end() - clip.fade_out));
                        if clip.fade_in > 0.0 {
                            inner.line_segment([rect.left_bottom(), pos2(fade_in, rect.top())], fade);
                        }
                        if clip.fade_out > 0.0 {
                            inner.line_segment([pos2(fade_out, rect.top()), rect.right_bottom()], fade);
                        }
                        let hovered = matches!(hover, Some(Grab::Move { clip: c, .. } | Grab::FadeIn { clip: c } | Grab::FadeOut { clip: c } | Grab::TrimStart { clip: c } | Grab::TrimEnd { clip: c }) if c == clip.id);
                        if (chosen || hovered) && !is_frozen && rect.width() > 30.0 {
                            for x in [fade_in, fade_out] {
                                let handle = Rect::from_center_size(pos2(x, rect.top() + HANDLE * 0.5 + 1.0), vec2(HANDLE, HANDLE));
                                inner.rect_filled(handle, CornerRadius::same(2), Color32::WHITE);
                            }
                        }
                        let name = if is_frozen { format!("{} (frozen)", clip.name) } else { clip.name.clone() };
                        inner.text(pos2(rect.left().max(lane_rect.left()) + 5.0, rect.top() + 2.0), Align2::LEFT_TOP, name, FontId::proportional(11.0), Color32::from_white_alpha(220));
                        let outline = if chosen { Stroke::new(1.5, Color32::WHITE) } else { Stroke::new(1.0, colour.gamma_multiply(0.8)) };
                        painter.rect_stroke(rect, CornerRadius::same(3), outline, StrokeKind::Inside);
                    }
                    if let Some((_, from, seconds)) = recording.filter(|r| r.0 == id) {
                        let rect = Rect::from_x_y_ranges(x_of(from)..=x_of(from + seconds).max(x_of(from) + 2.0), lane_rect.shrink(2.0).y_range());
                        painter.rect_filled(rect, CornerRadius::same(3), RECORD.gamma_multiply(0.5));
                        painter.text(rect.left_top() + vec2(5.0, 2.0), Align2::LEFT_TOP, "Recording", FontId::proportional(11.0), Color32::WHITE);
                    }
                    painter.vline(x_of(pos), lane_rect.y_range(), Stroke::new(1.5, ACCENT));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(HEADER_WIDTH);
                    ui.weak(if edit.project.tracks.is_empty() {
                        "No tracks yet. Add one above, record, or drop audio files here."
                    } else {
                        "Drop audio or MIDI files on a track, or below the tracks for a new one."
                    });
                });
            });
        });
        // The playhead in the ruler, over everything.
        let x = x_of(pos);
        if lanes_x.contains(x) {
            let painter = ui.painter_at(ruler);
            painter.add(egui::Shape::convex_polygon(vec![pos2(x - 5.0, ruler.bottom() - 9.0), pos2(x + 5.0, ruler.bottom() - 9.0), pos2(x, ruler.bottom() - 1.0)], ACCENT, Stroke::NONE));
        }
        edit.lanes = lanes;
        if let Some(id) = remove_track {
            edit.project.tracks.retain(|t| t.id != id);
        }
        let mut error = None;
        match freeze {
            Some((id, true)) => error = mix::freeze(&mut edit.project, &mut edit.pool, &edit.path, id).err(),
            Some((id, false)) => edit.project.track_mut(id).unwrap().frozen = None,
            None => {}
        }
        self.edit = Some(edit);
        if error.is_some() {
            self.error = error;
        }
        if let Some(t) = seek {
            self.seek(t.clamp(0.0, duration));
        }
        if let Some(selection) = new_selection {
            self.session.selection = Some(selection);
            self.settings.loop_mode = LoopMode::Selection;
            self.touch_session();
        }
        if pan != 0.0 {
            self.view.start += pan;
            self.last_pan = now;
            self.clamp_view();
        }
    }

    fn edit_toolbar(&mut self, ui: &mut Ui) {
        let mut add_clip = false;
        let mut record = false;
        let Some(edit) = self.edit.as_mut() else { return };
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            if ui.button("+ Audio track").clicked() {
                let id = edit.project.add_track(TrackKind::Audio);
                edit.selected = Selected::Track(id);
            }
            if ui.button("+ MIDI track").clicked() {
                let id = edit.project.add_track(TrackKind::Midi);
                edit.selected = Selected::Track(id);
            }
            if ui.button("+ Bus").on_hover_text("A channel several tracks can be sent through, with its own effects").clicked() {
                edit.selected = Selected::Bus(edit.project.add_bus());
            }
            if ui.button("+ VCA").on_hover_text("A fader that moves a group of tracks' levels together").clicked() {
                edit.project.add_vca();
                edit.show_mixer = true;
            }
            ui.separator();
            add_clip = ui.button("Add clip…").on_hover_text("Put audio or MIDI files on the selected track at the playhead").clicked();
            let recording = edit.is_recording();
            let label = if recording { RichText::new("Stop recording").color(Color32::WHITE) } else { RichText::new("Record").color(RECORD) };
            let mut button = egui::Button::new(label);
            if recording {
                button = button.fill(RECORD);
            }
            record = ui.add(button).on_hover_text("Record from the default input to the armed track, from the playhead (Ctrl+R)").clicked();
            ui.separator();
            if ui.add_enabled(!edit.undo.is_empty(), egui::Button::new("Undo")).on_hover_text("Ctrl+Z").clicked() {
                edit.undo();
            }
            if ui.add_enabled(!edit.redo.is_empty(), egui::Button::new("Redo")).on_hover_text("Ctrl+Shift+Z").clicked() {
                edit.redo();
            }
            ui.separator();
            ui.checkbox(&mut edit.snap, "Snap").on_hover_text("Clips snap to each other's edges and the playhead. Hold Alt to drag freely");
            ui.toggle_value(&mut edit.show_mixer, "Mixer").on_hover_text("Show the mixer (M)");
            if edit.mixing.is_some() {
                ui.weak("mixing…");
            }
            if let Some((file, why)) = edit.pool.missing.first() {
                let text = format!("{} file(s) missing", edit.pool.missing.len());
                ui.colored_label(ui.visuals().warn_fg_color, text).on_hover_text(format!("{}: {why}", file.display()));
            }
        });
        ui.add_space(2.0);
        if add_clip {
            self.clip_dialog(ui.ctx());
        }
        if record {
            self.toggle_recording();
        }
    }
}

impl Editing {
    /// Cut the selected clip at `time`, or every clip of the selected track there.
    fn split_at(&mut self, time: f64) {
        let on_track = |edit: &Editing| -> Vec<u64> {
            let lane = edit.selected_track().and_then(|id| edit.project.track(id));
            lane.map(|t| t.clips.iter().map(|c| c.id).collect()).unwrap_or_default()
        };
        let clips = match self.selected_clip.filter(|c| self.project.clip(*c).is_some()) {
            Some(clip) => vec![clip],
            None => on_track(self),
        };
        for clip in clips {
            self.project.split(clip, time);
        }
    }

    /// Delete the selected clip; with none selected, cut the loop
    /// selection out of the selected track.
    fn delete(&mut self, selection: Option<(f64, f64)>) {
        match (self.selected_clip.take(), self.selected_track(), selection) {
            (Some(clip), ..) => self.project.remove_clip(clip),
            (None, Some(track), Some((from, to))) => self.project.cut_range(track, from, to),
            _ => {}
        }
    }
}

/// A frame for one mixer strip, with a colour bar and a highlight when selected.
fn strip_frame(ui: &mut Ui, selected: bool, colour: Color32, contents: impl FnOnce(&mut Ui)) {
    let fill = if selected { Color32::from_rgb(52, 54, 64) } else { Color32::from_rgb(36, 37, 43) };
    egui::Frame::new().fill(fill).inner_margin(egui::Margin::same(5)).corner_radius(CornerRadius::same(3)).show(ui, |ui| {
        ui.vertical(|ui| {
            ui.set_width(88.0);
            let (bar, _) = ui.allocate_exact_size(vec2(88.0, 3.0), Sense::hover());
            ui.painter().rect_filled(bar, CornerRadius::ZERO, colour);
            ui.spacing_mut().item_spacing.y = 3.0;
            contents(ui);
        });
    });
}

/// The controls every mixer strip has. Returns whether its name was
/// clicked, to select it for the inspector.
fn strip_controls(ui: &mut Ui, strip: &mut Strip, level: f32, solo: bool) -> bool {
    let effects = if strip.effects.is_empty() { "no effects".to_owned() } else { strip.effects.iter().map(|s| s.effect.name()).collect::<Vec<_>>().join(", ") };
    let name = ui.add(egui::Label::new(RichText::new(strip.name.as_str()).strong()).truncate().sense(Sense::click()));
    let effects = ui.add(egui::Label::new(RichText::new(effects).small().weak()).truncate().sense(Sense::click()));
    let clicked = name.clicked() || effects.on_hover_text("Click to edit the effects in the inspector").clicked();
    ui.spacing_mut().slider_width = 50.0;
    slider(ui, &mut strip.pan, 0.0, |v| egui::Slider::new(v, -1.0..=1.0).show_value(false)).on_hover_text("Pan. Double-click to centre");
    ui.horizontal(|ui| {
        ui.spacing_mut().slider_width = 86.0;
        volume_slider(ui, &mut strip.volume_db, true);
        // A meter of the level at the playhead, on a 60 dB scale.
        let (meter, _) = ui.allocate_exact_size(vec2(6.0, 86.0), Sense::hover());
        ui.painter().rect_filled(meter, CornerRadius::ZERO, Color32::from_rgb(18, 18, 22));
        let db = 20.0 * level.max(1e-6).log10();
        let height = ((db + 60.0) / 60.0).clamp(0.0, 1.0) * meter.height();
        let colour = if db > -0.1 { RECORD } else { Color32::from_rgb(110, 200, 120) };
        ui.painter().rect_filled(Rect::from_min_max(pos2(meter.left(), meter.bottom() - height), meter.max), CornerRadius::ZERO, colour);
    });
    ui.horizontal(|ui| {
        toggle(ui, &mut strip.mute, "M", Color32::from_rgb(230, 190, 60), "Mute");
        if solo {
            toggle(ui, &mut strip.solo, "S", Color32::from_rgb(110, 200, 120), "Solo");
        }
    });
    clicked
}

/// A MIDI clip's notes as a small piano roll.
fn draw_notes(painter: &egui::Painter, rect: Rect, clip: &Clip, song: &crate::midi::MidiSong, x_of: impl Fn(f64) -> f32, colour: Color32) {
    let (lo, hi) = song.notes.iter().fold((127u8, 0u8), |(lo, hi), n| (lo.min(n.key), hi.max(n.key)));
    let keys = (hi.saturating_sub(lo) as f32 + 1.0).max(12.0);
    let area = Rect::from_min_max(rect.min + vec2(0.0, 14.0), rect.max - vec2(0.0, 2.0));
    for note in &song.notes {
        let (from, to) = (note.start - clip.offset, note.end - clip.offset);
        if to < 0.0 || from > clip.length {
            continue;
        }
        let y = area.bottom() - (note.key.saturating_sub(lo) as f32 + 0.5) / keys * area.height();
        let (a, b) = (x_of(clip.start + from.max(0.0)), x_of(clip.start + to.min(clip.length)));
        painter.hline(a..=b.max(a + 1.5), y, Stroke::new((area.height() / keys).clamp(1.0, 3.0), colour));
    }
}

/// Time ticks and labels along the top of the timeline.
fn draw_ticks(painter: &egui::Painter, rect: Rect, start: f64, span: f64) {
    const STEPS: [f64; 14] = [0.01, 0.05, 0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0];
    let per_point = span / rect.width() as f64;
    let step = STEPS.into_iter().find(|s| s / per_point >= 70.0).unwrap_or(1800.0);
    let colour = Color32::from_white_alpha(150);
    for i in (start / step).floor().max(0.0) as i64..=((start + span) / step).ceil() as i64 {
        let t = i as f64 * step;
        let x = rect.left() + ((t - start) / span) as f32 * rect.width();
        painter.vline(x, rect.bottom() - 8.0..=rect.bottom(), Stroke::new(1.0, colour));
        let decimals = if step < 0.1 { 2 } else if step < 1.0 { 1 } else { 0 };
        painter.text(pos2(x + 3.0, rect.bottom() - 5.0), Align2::LEFT_BOTTOM, format_time(t, decimals), FontId::monospace(10.5), colour);
    }
}
