//! File dialogs. On the desktop these are the system's own (through rfd),
//! run on a thread of their own; Android has none a native activity can
//! use, so there Woodshed draws a file browser of its own over the app.
//!
//! Either way the answer arrives later on the returned channel: `None` if
//! the dialog was cancelled.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

use eframe::egui;

pub struct FileDialog {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    title: String,
    filters: Vec<(String, Vec<String>)>,
    directory: Option<PathBuf>,
    file_name: Option<String>,
}

impl FileDialog {
    pub fn new(title: &str) -> FileDialog {
        FileDialog { title: title.to_owned(), filters: Vec::new(), directory: None, file_name: None }
    }

    pub fn add_filter(mut self, name: &str, extensions: &[&str]) -> FileDialog {
        self.filters.push((name.to_owned(), extensions.iter().map(|e| e.to_string()).collect()));
        self
    }

    /// Where to start; `None` leaves it to the system.
    pub fn set_directory(mut self, directory: Option<PathBuf>) -> FileDialog {
        self.directory = directory;
        self
    }

    pub fn set_file_name(mut self, name: impl Into<String>) -> FileDialog {
        self.file_name = Some(name.into());
        self
    }

    pub fn pick_file(self, ctx: &egui::Context) -> Receiver<Option<PathBuf>> {
        let (tx, rx) = channel();
        self.run(ctx, Kind::Open, Box::new(move |paths| drop(tx.send(paths.and_then(|p| p.into_iter().next())))));
        rx
    }

    pub fn pick_files(self, ctx: &egui::Context) -> Receiver<Option<Vec<PathBuf>>> {
        let (tx, rx) = channel();
        self.run(ctx, Kind::OpenMany, Box::new(move |paths| drop(tx.send(paths))));
        rx
    }

    pub fn save_file(self, ctx: &egui::Context) -> Receiver<Option<PathBuf>> {
        let (tx, rx) = channel();
        self.run(ctx, Kind::Save, Box::new(move |paths| drop(tx.send(paths.and_then(|p| p.into_iter().next())))));
        rx
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Open,
    OpenMany,
    Save,
}

type Reply = Box<dyn FnOnce(Option<Vec<PathBuf>>) + Send>;

#[cfg(not(target_os = "android"))]
impl FileDialog {
    fn run(self, ctx: &egui::Context, kind: Kind, reply: Reply) {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            for (name, extensions) in &self.filters {
                dialog = dialog.add_filter(name, extensions);
            }
            if let Some(dir) = self.directory {
                dialog = dialog.set_directory(dir);
            }
            if let Some(name) = self.file_name {
                dialog = dialog.set_file_name(name);
            }
            reply(match kind {
                Kind::Open => dialog.pick_file().map(|p| vec![p]),
                Kind::OpenMany => dialog.pick_files(),
                Kind::Save => dialog.save_file().map(|p| vec![p]),
            });
            ctx.request_repaint();
        });
    }
}

/// Draw the open file browser, if any (Android only; a no-op elsewhere).
#[cfg(not(target_os = "android"))]
pub fn show(_ctx: &egui::Context) {}

#[cfg(target_os = "android")]
pub use browser::show;

#[cfg(target_os = "android")]
impl FileDialog {
    fn run(self, ctx: &egui::Context, kind: Kind, reply: Reply) {
        browser::open(self, kind, reply);
        ctx.request_repaint();
    }
}

#[cfg(target_os = "android")]
mod browser {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use eframe::egui::{self, vec2, Align, Layout, RichText};

    use super::{FileDialog, Kind, Reply};
    use crate::android;

    static OPEN: Mutex<Option<Browser>> = Mutex::new(None);

    struct Entry {
        path: PathBuf,
        name: String,
        dir: bool,
    }

    struct Browser {
        title: String,
        kind: Kind,
        reply: Option<Reply>,
        filters: Vec<(String, Vec<String>)>,
        /// Index into `filters`, or `filters.len()` for all files.
        filter: usize,
        dir: PathBuf,
        entries: Vec<Entry>,
        error: Option<String>,
        selected: BTreeSet<PathBuf>,
        name: String,
        /// Storage access, as last checked, and when.
        access: bool,
        checked: f64,
    }

    impl Drop for Browser {
        fn drop(&mut self) {
            // Closing without a choice is a cancel.
            if let Some(reply) = self.reply.take() {
                reply(None);
            }
        }
    }

    pub(super) fn open(dialog: FileDialog, kind: Kind, reply: Reply) {
        let root = android::storage_root();
        let dir = dialog.directory.filter(|d| d.is_dir()).unwrap_or(root);
        let mut browser = Browser {
            title: dialog.title,
            kind,
            reply: Some(reply),
            filters: dialog.filters,
            filter: 0,
            dir,
            entries: Vec::new(),
            error: None,
            selected: BTreeSet::new(),
            name: dialog.file_name.unwrap_or_default(),
            access: android::has_storage_access(),
            checked: 0.0,
        };
        browser.list();
        // A dialog already showing is cancelled by the new one.
        *OPEN.lock().unwrap() = Some(browser);
    }

    impl Browser {
        fn list(&mut self) {
            self.entries.clear();
            self.error = None;
            let entries = match std::fs::read_dir(&self.dir) {
                Ok(entries) => entries,
                Err(e) => {
                    self.error = Some(format!("Can't read this folder: {e}"));
                    return;
                }
            };
            let extensions = self.filters.get(self.filter).map(|f| &f.1);
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let dir = path.is_dir();
                let shown = dir
                    || extensions.is_none_or(|list| {
                        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                        list.iter().any(|e| e.eq_ignore_ascii_case(&ext))
                    });
                if shown {
                    self.entries.push(Entry { path, name, dir });
                }
            }
            self.entries.sort_by_key(|e| (!e.dir, e.name.to_lowercase()));
        }

        fn go(&mut self, dir: PathBuf) {
            self.dir = dir;
            self.selected.clear();
            self.list();
        }

        fn finish(&mut self, paths: Vec<PathBuf>) {
            if let Some(reply) = self.reply.take() {
                reply(Some(paths));
            }
        }

        /// The path to save to, from the name typed.
        fn save_path(&self) -> Option<PathBuf> {
            let name = self.name.trim();
            (!name.is_empty() && !name.contains('/')).then(|| self.dir.join(name))
        }

        /// Draw it; true once it is finished with.
        fn ui(&mut self, ui: &mut egui::Ui) -> bool {
            let now = ui.input(|i| i.time);
            // The settings page for storage access opens over the app, so
            // look again now and then for the answer.
            if !self.access && now - self.checked > 1.0 {
                self.checked = now;
                self.access = android::has_storage_access();
                if self.access {
                    self.list();
                }
            }
            let mut done = false;
            let spacing = ui.spacing_mut();
            spacing.button_padding = vec2(10.0, 8.0);
            spacing.item_spacing.y = 6.0;

            ui.heading(&self.title);
            if !self.access {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Woodshed needs access to your files to show them here.");
                    if ui.button("Allow access…").clicked() {
                        android::request_storage_access();
                    }
                });
            }
            // Places.
            let root = android::storage_root();
            ui.horizontal_wrapped(|ui| {
                let mut place = |ui: &mut egui::Ui, label: &str, path: PathBuf| {
                    if path.is_dir() && ui.selectable_label(self.dir == path, label).clicked() {
                        self.go(path);
                    }
                };
                place(ui, "Storage", root.clone());
                for name in ["Music", "Download", "Documents", "Recordings"] {
                    place(ui, name, root.join(name));
                }
                if let Some(data) = android::data_dir() {
                    place(ui, "App folder", data);
                }
            });
            ui.horizontal(|ui| {
                let parent = self.dir.parent().map(Path::to_path_buf);
                if ui.add_enabled(parent.is_some(), egui::Button::new("Up")).clicked() {
                    if let Some(parent) = parent {
                        self.go(parent);
                    }
                }
                let shown = match self.dir.strip_prefix(&root) {
                    Ok(rest) if rest.as_os_str().is_empty() => "Storage".to_owned(),
                    Ok(rest) => format!("Storage/{}", rest.display()),
                    Err(_) => self.dir.display().to_string(),
                };
                ui.label(RichText::new(shown).monospace());
            });
            if !self.filters.is_empty() {
                let names: Vec<&str> = self.filters.iter().map(|f| f.0.as_str()).chain(["All files"]).collect();
                let before = self.filter;
                egui::ComboBox::from_id_salt("file_browser_filter")
                    .selected_text(names[self.filter])
                    .show_ui(ui, |ui| {
                        for (i, name) in names.iter().enumerate() {
                            ui.selectable_value(&mut self.filter, i, *name);
                        }
                    });
                if self.filter != before {
                    self.list();
                }
            }
            ui.separator();

            // The listing.
            // The listing takes what the rest leaves of the screen.
            let footer = if self.kind == Kind::Save { 130.0 } else { 55.0 };
            let used = ui.min_rect().height();
            let height = (screen_rect(ui.ctx()).height() - 50.0 - used - footer).max(80.0);
            let mut go = None;
            egui::ScrollArea::vertical().min_scrolled_height(height).max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                    if let Some(error) = &self.error {
                        ui.colored_label(ui.visuals().warn_fg_color, error);
                    } else if self.entries.is_empty() {
                        ui.weak("Nothing here");
                    }
                    for entry in &self.entries {
                        if entry.dir {
                            if ui.selectable_label(false, RichText::new(format!("{}/", entry.name)).strong()).clicked() {
                                go = Some(entry.path.clone());
                            }
                            continue;
                        }
                        let selected = self.selected.contains(&entry.path);
                        if ui.selectable_label(selected, &entry.name).clicked() {
                            match self.kind {
                                Kind::Open => {
                                    self.selected = BTreeSet::from([entry.path.clone()]);
                                    done = true;
                                }
                                Kind::OpenMany if selected => drop(self.selected.remove(&entry.path)),
                                Kind::OpenMany => drop(self.selected.insert(entry.path.clone())),
                                Kind::Save => self.name = entry.name.clone(),
                            }
                        }
                    }
                });
            });
            if let Some(dir) = go {
                self.go(dir);
            }
            if done {
                let chosen = std::mem::take(&mut self.selected).into_iter().collect();
                self.finish(chosen);
                return true;
            }
            ui.separator();

            // Buttons.
            if self.kind == Kind::Save {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                });
                if self.save_path().is_some_and(|p| p.exists()) {
                    ui.colored_label(ui.visuals().warn_fg_color, "A file of this name is already here; saving replaces it.");
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    done = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| match self.kind {
                    Kind::Open => {}
                    Kind::OpenMany => {
                        let files: Vec<PathBuf> = self.entries.iter().filter(|e| !e.dir).map(|e| e.path.clone()).collect();
                        let count = self.selected.len();
                        let label = if count == 1 { "Add 1 file".to_owned() } else { format!("Add {count} files") };
                        if ui.add_enabled(count > 0, egui::Button::new(label)).clicked() {
                            let chosen = std::mem::take(&mut self.selected).into_iter().collect();
                            self.finish(chosen);
                            done = true;
                        }
                        if !files.is_empty() && ui.button("Select all").clicked() {
                            self.selected.extend(files);
                        }
                    }
                    Kind::Save => {
                        let path = self.save_path();
                        if ui.add_enabled(path.is_some(), egui::Button::new("Save")).clicked() {
                            if let Some(path) = path {
                                self.finish(vec![path]);
                                done = true;
                            }
                        }
                    }
                });
            });
            done
        }
    }

    /// The screen, less the system bars.
    fn screen_rect(ctx: &egui::Context) -> egui::Rect {
        android::safe_area(ctx).unwrap_or_else(|| ctx.content_rect())
    }

    /// Draw the open file browser, if any.
    pub fn show(ctx: &egui::Context) {
        let mut open = OPEN.lock().unwrap();
        let Some(browser) = open.as_mut() else { return };
        let screen = screen_rect(ctx);
        let modal = egui::Modal::new(egui::Id::unique("file_browser")).show(ctx, |ui| {
            ui.set_width((screen.width() - 48.0).clamp(200.0, 720.0));
            browser.ui(ui)
        });
        if modal.inner || modal.should_close() {
            *open = None;
        }
        // While storage access is missing, keep looking for the answer
        // from the settings page.
        if open.as_ref().is_some_and(|b| !b.access) {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }
}
