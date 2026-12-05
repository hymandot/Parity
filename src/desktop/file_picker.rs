use super::{ACCENT, CANVAS, FAILED, MUTED, PathField, Picker, WHITE};
use eframe::egui::{self, Button, Context, Modal, RichText, TextEdit};
use std::fs;
use std::path::{Component, Path, PathBuf};

const ENTRY_LIMIT: usize = 2048;

pub(super) struct FilePicker {
    picker: Picker,
    location: PathField,
    directory: PathBuf,
    entries: Vec<(bool, PathBuf)>,
    selected: Option<PathBuf>,
    save_name: String,
    truncated: bool,
    error: Option<String>,
}

impl FilePicker {
    pub(super) fn new(picker: Picker, current: &Path) -> Self {
        let initial = if picker == Picker::BundleParent {
            Some(current)
        } else {
            current.parent()
        };
        let directory = initial
            .filter(|path| path.is_dir())
            .and_then(|path| fs::canonicalize(path).ok())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let mut dialog = Self {
            picker,
            location: PathField::default(),
            directory: directory.clone(),
            entries: Vec::new(),
            selected: None,
            save_name: current
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            truncated: false,
            error: None,
        };
        dialog.navigate(&directory);
        dialog
    }

    fn navigate(&mut self, path: &Path) {
        let result = fs::canonicalize(path)
            .and_then(|directory| fs::read_dir(&directory).map(|entries| (directory, entries)));
        let (directory, entries) = match result {
            Ok(value) => value,
            Err(error) => {
                self.error = Some(format!("Could not open “{}”. {error}", path.display()));
                return;
            }
        };
        self.entries.clear();
        self.error = None;
        self.selected = None;
        self.truncated = false;
        for (index, item) in entries.enumerate() {
            if index >= ENTRY_LIMIT {
                self.truncated = true;
                break;
            }
            match item.and_then(|item| item.file_type().map(|kind| (kind, item.path()))) {
                Ok((kind, path)) if kind.is_dir() => self.entries.push((true, path)),
                Ok((kind, path)) if kind.is_file() && self.picker != Picker::BundleParent => {
                    self.entries.push((false, path));
                }
                Ok(_) => {}
                Err(error) => {
                    self.error = Some(format!("Could not read a directory entry. {error}"))
                }
            }
        }
        self.entries
            .sort_unstable_by(|(a_folder, a_path), (b_folder, b_path)| {
                b_folder.cmp(a_folder).then_with(|| a_path.cmp(b_path))
            });
        self.location.set(directory.clone());
        self.directory = directory;
    }

    fn save_mode(&self) -> bool {
        matches!(self.picker, Picker::Replacement | Picker::Csv)
    }

    fn candidate(&self) -> Option<PathBuf> {
        if self.picker == Picker::BundleParent {
            return Some(self.directory.clone());
        }
        if self.save_mode() {
            let name = Path::new(&self.save_name);
            return matches!(name.components().next(), Some(Component::Normal(_)))
                .then_some(())
                .filter(|_| !self.save_name.contains('/'))
                .map(|_| self.directory.join(name));
        }
        self.selected.clone()
    }

    pub(super) fn show(&mut self, context: &Context) -> (bool, Option<(Picker, PathBuf)>) {
        let dialog = Modal::new(egui::Id::new("parity-file-picker")).show(context, |ui| {
            ui.set_width((context.content_rect().width() - 72.0).clamp(270.0, 560.0));
            ui.heading(self.picker.label());
            let mut navigate = None;
            ui.horizontal(|ui| {
                if ui.add_enabled(self.directory.parent().is_some(), Button::new("Up")).clicked() {
                    navigate = self.directory.parent().map(Path::to_path_buf);
                }
                let width = (ui.available_width() - 110.0).max(80.0);
                let location = ui.add(TextEdit::singleline(&mut self.location.text)
                    .background_color(CANVAS).desired_width(width).hint_text("Folder path"));
                if location.changed() {
                    self.location.native = None;
                }
                let enter = location.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if ui.button("Open folder").clicked() || enter {
                    let path = self.location.path();
                    navigate = Some(if path.is_absolute() { path } else { self.directory.join(path) });
                }
            });
            let mut chosen = None;
            egui::ScrollArea::vertical().id_salt(&self.directory).max_height(265.0)
                .min_scrolled_height(155.0).auto_shrink([false, false])
                .show_rows(ui, 30.0, self.entries.len(), |ui, rows| {
                    for index in rows {
                        let (folder, path) = &self.entries[index];
                        let kind = if *folder { "Folder" } else { "File" };
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        let selected = self.selected.as_ref() == Some(path);
                        let row = ui.add_sized([ui.available_width(), 30.0],
                            Button::selectable(selected, format!("{kind:7}  {name}")).truncate());
                        if row.clicked() {
                            if *folder {
                                navigate = Some(path.clone());
                            } else {
                                self.selected = Some(path.clone());
                                if self.save_mode() {
                                    self.save_name = name.into_owned();
                                }
                            }
                        }
                        if row.double_clicked() && !folder && !self.save_mode() {
                            chosen = Some(path.clone());
                        }
                    }
                });
            if let Some(path) = navigate {
                self.navigate(&path);
            }
            if self.truncated {
                ui.label(RichText::new(format!("Showing entries from the first {ENTRY_LIMIT} items. Enter a path directly for other files.")).small().color(MUTED));
            }
            if let Some(error) = &self.error {
                ui.label(RichText::new(error).color(FAILED));
            }
            if self.save_mode() {
                ui.add(TextEdit::singleline(&mut self.save_name).background_color(CANVAS)
                    .desired_width(ui.available_width()).hint_text("New file name"));
            }
            let label = match self.picker {
                Picker::BundleParent => "Choose this folder",
                Picker::Replacement | Picker::Csv => "Use this path",
                _ => "Choose file",
            };
            let mut cancel = false;
            ui.horizontal(|ui| {
                let candidate = self.candidate();
                if ui.add_enabled(candidate.is_some(), Button::new(RichText::new(label).color(WHITE)).fill(ACCENT)).clicked() {
                    chosen = candidate;
                }
                cancel = ui.button("Cancel").clicked();
            });
            (cancel, chosen)
        });
        let dismissed = dialog.should_close();
        let (cancel, chosen) = dialog.inner;
        (
            cancel || chosen.is_some() || dismissed,
            chosen.map(|path| (self.picker, path)),
        )
    }
}
