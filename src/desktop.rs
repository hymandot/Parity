use eframe::egui::{
    self, Align, Button, Color32, Context, Frame, Layout, Margin, Rect, RichText, Sense, Stroke,
    TextEdit, Ui, Vec2, pos2, vec2,
};
use parity_recovery::{
    BlockState, Config, Error, Estimate, JobControl, MANIFEST_NAME, Phase, Progress, Report,
    estimate, protect, recover, verify,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

#[cfg(not(windows))]
mod file_picker;

const CANVAS: Color32 = Color32::from_rgb(242, 245, 243);
const WHITE: Color32 = Color32::WHITE;
const INK: Color32 = Color32::from_rgb(26, 41, 37);
const MUTED: Color32 = Color32::from_rgb(76, 97, 90);
const BORDER: Color32 = Color32::from_rgb(218, 227, 222);
const LIGHT: Color32 = Color32::from_rgb(232, 242, 236);
const ACCENT: Color32 = Color32::from_rgb(23, 100, 75);
const HEALTHY: Color32 = Color32::from_rgb(51, 137, 99);
const DAMAGED: Color32 = Color32::from_rgb(194, 117, 34);
const REPAIRED: Color32 = Color32::from_rgb(58, 113, 183);
const FAILED: Color32 = Color32::from_rgb(167, 51, 55);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Protect,
    Verify,
    Recover,
}

impl Tab {
    const ALL: [Self; 3] = [Self::Protect, Self::Verify, Self::Recover];

    fn title(self) -> &'static str {
        match self {
            Self::Protect => "Protect",
            Self::Verify => "Verify",
            Self::Recover => "Recover",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            Self::Protect => "Create recovery data",
            Self::Verify => "Inspect file integrity",
            Self::Recover => "Reconstruct a verified copy",
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::Protect => "Generate recovery files",
            Self::Verify => "Verify integrity",
            Self::Recover => "Recover a copy",
        }
    }
}

#[derive(Default)]
struct PathField {
    text: String,
    native: Option<PathBuf>,
}

impl PathField {
    fn path(&self) -> PathBuf {
        self.native
            .clone()
            .unwrap_or_else(|| PathBuf::from(&self.text))
    }

    fn set(&mut self, path: PathBuf) {
        self.text = display_path(&path);
        self.native = Some(path);
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

fn display_path(path: &Path) -> String {
    let path = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(verbatim) = path.strip_prefix(r"\\?\") {
            return verbatim.to_owned();
        }
    }
    path
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Input,
    Manifest,
    BundleParent,
    Replacement,
    Csv,
}

impl Picker {
    fn prompt(self) -> &'static str {
        match self {
            Self::Input => "Choose or drop a file",
            Self::Manifest => "Choose or drop manifest.parity",
            Self::BundleParent => "Choose a parent folder",
            Self::Replacement => "Choose a new file path",
            Self::Csv => "Optional · choose a new CSV path",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Input => "Original file",
            Self::Manifest => "Recovery manifest",
            Self::BundleParent => "Recovery folder location",
            Self::Replacement => "Recovered copy",
            Self::Csv => "Detailed block report",
        }
    }

    #[cfg(windows)]
    fn pick(self, current: &Path) -> Option<PathBuf> {
        let mut dialog = rfd::FileDialog::new();
        let current_parent = if matches!(self, Self::BundleParent) {
            Some(current)
        } else {
            current.parent()
        };
        if let Some(directory) = current_parent.filter(|path| path.is_dir()) {
            dialog = dialog.set_directory(directory);
        }
        match self {
            Self::Input => dialog.pick_file(),
            Self::Manifest => dialog
                .add_filter("Parity manifests", &["parity"])
                .pick_file(),
            Self::BundleParent => dialog.pick_folder(),
            Self::Replacement | Self::Csv => {
                if let Some(name) = current.file_name().and_then(|name| name.to_str()) {
                    dialog = dialog.set_file_name(name);
                }
                if matches!(self, Self::Csv) {
                    dialog = dialog.add_filter("CSV report", &["csv"]);
                }
                dialog.save_file()
            }
        }
    }
}

struct Running {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Option<Progress>>>,
    result: mpsc::Receiver<Result<Report, Error>>,
}

pub struct Desktop {
    tab: Tab,
    input: PathField,
    manifest: PathField,
    bundle_parent: PathField,
    destination: PathField,
    csv: PathField,
    config: Config,
    running: Option<Running>,
    result: Option<Result<Report, Error>>,
    closing: bool,
    #[cfg(not(windows))]
    picker: Option<file_picker::FilePicker>,
}

impl Desktop {
    pub fn new(context: &Context) -> Self {
        let mut style = (*context.style()).clone();
        style.visuals = egui::Visuals::light();
        style.visuals.override_text_color = Some(INK);
        style.visuals.selection.bg_fill = LIGHT;
        style.visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        style.visuals.extreme_bg_color = CANVAS;
        style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
        style.visuals.widgets.inactive.bg_fill = CANVAS;
        style.visuals.widgets.inactive.weak_bg_fill = CANVAS;
        style.visuals.widgets.hovered.bg_fill = LIGHT;
        style.visuals.widgets.hovered.weak_bg_fill = LIGHT;
        style.visuals.widgets.active.bg_fill = LIGHT;
        style.visuals.widgets.active.weak_bg_fill = LIGHT;
        style.spacing.item_spacing = vec2(9.0, 9.0);
        style.spacing.button_padding = vec2(12.0, 7.0);
        style.spacing.interact_size.y = 30.0;
        context.set_style(style);
        Self {
            tab: Tab::Protect,
            input: PathField::default(),
            manifest: PathField::default(),
            bundle_parent: PathField::default(),
            destination: PathField::default(),
            csv: PathField::default(),
            config: Config::default(),
            running: None,
            result: None,
            closing: false,
            #[cfg(not(windows))]
            picker: None,
        }
    }

    fn suggest_paths(&mut self) {
        let path = self.input.path();
        if let (Some(folder), Some(name)) = (path.parent(), path.file_name()) {
            let folder = if folder.as_os_str().is_empty() {
                Path::new(".")
            } else {
                folder
            };
            if self.bundle_parent.is_empty() {
                self.bundle_parent.set(folder.to_path_buf());
            }
            if self.destination.is_empty() {
                let mut copy = OsString::from("recovered-");
                copy.push(name);
                self.destination.set(folder.join(copy));
            }
        }
    }

    fn bundle_path(&self) -> Option<PathBuf> {
        let input = self.input.path();
        let mut name = input.file_name()?.to_os_string();
        name.push(".parity");
        Some(self.bundle_parent.path().join(name))
    }

    fn handle_drop(&mut self, context: &Context) {
        let dropped = context.input(|input| input.raw.dropped_files.clone());
        for path in dropped.into_iter().filter_map(|file| file.path) {
            if path.is_dir() {
                if self.tab == Tab::Protect {
                    self.bundle_parent.set(path);
                } else if path.join(MANIFEST_NAME).is_file() {
                    self.manifest.set(path.join(MANIFEST_NAME));
                } else {
                    continue;
                }
            } else if self.tab != Tab::Protect
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("parity"))
            {
                self.manifest.set(path);
            } else {
                self.input.set(path);
                self.suggest_paths();
            }
            self.result = None;
        }
    }

    fn start(&mut self, context: &Context) {
        self.suggest_paths();
        let tab = self.tab;
        let input = self.input.path();
        let manifest = self.manifest.path();
        let bundle = self.bundle_path();
        let destination = self.destination.path();
        let csv = (!self.csv.is_empty()).then(|| self.csv.path());
        let config = self.config;
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(None));
        let (sender, result) = mpsc::channel();
        let worker_cancel = cancel.clone();
        let worker_progress = progress.clone();
        let context = context.clone();
        self.result = None;
        let worker = thread::Builder::new()
            .name("parity-worker".into())
            .spawn(move || {
                let update = |progress| {
                    if let Ok(mut latest) = worker_progress.lock() {
                        *latest = Some(progress);
                    }
                };
                let control = JobControl::new(&worker_cancel, &update);
                let report = match tab {
                    Tab::Protect => match bundle {
                        Some(bundle) => protect(&input, &bundle, config, &control),
                        None => Err(Error::Path("Choose a file to protect.".into())),
                    },
                    Tab::Verify => verify(&input, &manifest, csv.as_deref(), &control),
                    Tab::Recover => recover(&input, &manifest, &destination, &control),
                };
                let _ = sender.send(report);
                context.request_repaint();
            });
        match worker {
            Ok(_) => {
                self.running = Some(Running {
                    cancel,
                    progress,
                    result,
                })
            }
            Err(error) => {
                self.result = Some(Err(Error::Path(format!(
                    "Could not start the worker. {error}"
                ))))
            }
        }
    }

    fn poll(&mut self, context: &Context) {
        let Some(job) = &self.running else { return };
        if context.input(|input| input.viewport().close_requested()) {
            context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            job.cancel.store(true, Ordering::Relaxed);
            self.closing = true;
        }
        let outcome = match job.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(70));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => Err(Error::Path(
                "The recovery worker stopped unexpectedly.".into(),
            )),
        };
        if self.tab == Tab::Protect
            && let Ok(report) = &outcome
            && let Some(path) = &report.output
        {
            self.manifest.set(path.clone());
        }
        self.result = Some(outcome);
        self.running = None;
        if self.closing {
            context.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ready(&self) -> bool {
        !self.input.is_empty()
            && match self.tab {
                Tab::Protect => self.bundle_path().is_some(),
                Tab::Verify => !self.manifest.is_empty(),
                Tab::Recover => !self.manifest.is_empty() && !self.destination.is_empty(),
            }
    }

    fn field(&mut self, picker: Picker) -> &mut PathField {
        match picker {
            Picker::Input => &mut self.input,
            Picker::Manifest => &mut self.manifest,
            Picker::BundleParent => &mut self.bundle_parent,
            Picker::Replacement => &mut self.destination,
            Picker::Csv => &mut self.csv,
        }
    }

    fn apply_selection(&mut self, picker: Picker, path: PathBuf) {
        self.field(picker).set(path);
        self.result = None;
        if picker == Picker::Input {
            self.suggest_paths();
        }
    }

    fn fields(&mut self, ui: &mut Ui) {
        let fields: &[Picker] = match self.tab {
            Tab::Protect => &[Picker::Input, Picker::BundleParent],
            Tab::Verify => &[Picker::Input, Picker::Manifest, Picker::Csv],
            Tab::Recover => &[Picker::Input, Picker::Manifest, Picker::Replacement],
        };
        for &picker in fields {
            let (changed, browse) = path_field(ui, self.field(picker), picker);
            if changed {
                self.result = None;
                if picker == Picker::Input {
                    self.suggest_paths();
                }
            }
            if browse {
                let current = self.field(picker).path();
                #[cfg(windows)]
                if let Some(path) = picker.pick(&current) {
                    self.apply_selection(picker, path);
                }
                #[cfg(not(windows))]
                {
                    self.picker = Some(file_picker::FilePicker::new(picker, &current));
                }
            }
        }
        if self.tab == Tab::Protect
            && let Some(bundle) = self.bundle_path()
        {
            ui.label(
                RichText::new(format!("New folder   {}", display_path(&bundle)))
                    .small()
                    .color(MUTED),
            );
        }
    }

    fn redundancy(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Parity blocks per stripe").strong());
            for blocks in 1..=8 {
                if ui
                    .add_sized(
                        [30.0, 29.0],
                        Button::selectable(self.config.parity_blocks == blocks, blocks.to_string()),
                    )
                    .clicked()
                {
                    self.config.parity_blocks = blocks;
                    self.result = None;
                }
            }
        });
        ui.label(
            RichText::new(format!(
                "16 data blocks · 256 KiB per block · up to {} erasures per stripe",
                self.config.parity_blocks
            ))
            .color(MUTED),
        );
        if let Ok(metadata) = self.input.path().metadata()
            && metadata.is_file()
            && let Ok(layout) = estimate(metadata.len(), self.config)
        {
            ui.label(
                RichText::new(format!(
                    "Estimated overhead   {}",
                    overhead(layout.overhead_bytes, layout)
                ))
                .color(ACCENT)
                .strong(),
            );
        }
    }

    fn job_panel(&self, ui: &mut Ui) {
        if let Some(job) = &self.running {
            let cancelling = job.cancel.load(Ordering::Relaxed);
            let progress = job.progress.lock().ok().and_then(|value| *value);
            card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    let label = if cancelling {
                        "Cancelling…"
                    } else if progress
                        .is_some_and(|value| value.phase == Phase::CheckingReplacement)
                    {
                        "Checking the recovered file"
                    } else {
                        self.tab.heading()
                    };
                    ui.label(RichText::new(label).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(!cancelling, Button::new("Cancel")).clicked() {
                            job.cancel.store(true, Ordering::Relaxed);
                        }
                    });
                });
                if let Some(progress) = progress {
                    let fraction = ratio(progress.bytes_done, progress.total_bytes) as f32;
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_width(ui.available_width())
                            .fill(ACCENT)
                            .show_percentage(),
                    );
                    let statistics = if progress.phase == Phase::CheckingReplacement {
                        format!(
                            "{} of {} checked",
                            size(progress.bytes_done),
                            size(progress.total_bytes)
                        )
                    } else {
                        format!(
                            "{} of {}  ·  {} of {} stripes  ·  {}",
                            size(progress.bytes_done),
                            size(progress.total_bytes),
                            progress.stripes_done,
                            progress.total_stripes,
                            speed(progress.bytes_done, progress.elapsed)
                        )
                    };
                    ui.label(RichText::new(statistics).small().color(MUTED));
                } else {
                    ui.spinner();
                }
            });
        }
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, context: &Context, _frame: &mut eframe::Frame) {
        self.poll(context);
        let busy = self.running.is_some();
        #[cfg(windows)]
        let picking = false;
        #[cfg(not(windows))]
        let picking = self.picker.is_some();
        if !busy && !picking {
            self.handle_drop(context);
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(CANVAS))
            .show(context, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let side_margin =
                            ((ui.available_width() - 920.0) / 2.0).clamp(27.0, 120.0) as i8;
                        Frame::new()
                            .inner_margin(Margin::symmetric(side_margin, 21))
                            .show(ui, |ui| {
                                ui.set_max_width(920.0);
                                ui.horizontal(|ui| {
                                    draw_mark(ui);
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        ui.label(RichText::new("Parity").size(28.0).strong());
                                        ui.label(
                                            RichText::new("File integrity & recovery")
                                                .size(13.0)
                                                .color(MUTED),
                                        );
                                    });
                                });
                                ui.add_space(13.0);
                                ui.add_enabled_ui(!busy, |ui| {
                                    ui.horizontal(|ui| {
                                        for tab in Tab::ALL {
                                            let selected = self.tab == tab;
                                            let text = RichText::new(tab.title())
                                                .strong()
                                                .color(if selected { WHITE } else { MUTED });
                                            if ui
                                                .add_sized(
                                                    [106.0, 36.0],
                                                    Button::new(text)
                                                        .fill(if selected { ACCENT } else { WHITE })
                                                        .corner_radius(7),
                                                )
                                                .clicked()
                                                && !selected
                                            {
                                                self.tab = tab;
                                                self.result = None;
                                            }
                                        }
                                    });
                                    ui.add_space(5.0);
                                    card().show(ui, |ui| {
                                        ui.label(
                                            RichText::new(self.tab.heading()).size(21.0).strong(),
                                        );
                                        ui.add_space(3.0);
                                        self.fields(ui);
                                        if self.tab == Tab::Protect {
                                            ui.add_space(2.0);
                                            ui.separator();
                                            self.redundancy(ui);
                                        }
                                        ui.add_space(6.0);
                                        let action = Button::new(
                                            RichText::new(self.tab.action()).strong().color(WHITE),
                                        )
                                        .fill(ACCENT)
                                        .corner_radius(7)
                                        .min_size(vec2(170.0, 35.0));
                                        if ui.add_enabled(self.ready(), action).clicked() {
                                            self.start(context);
                                        }
                                    });
                                });
                                self.job_panel(ui);
                                if let Some(result) = &self.result {
                                    card().show(ui, |ui| match result {
                                        Ok(report) => {
                                            ui.set_width(ui.available_width());
                                            show_report(ui, self.tab, report);
                                        }
                                        Err(error) => {
                                            let cancelled = matches!(error, Error::Cancelled);
                                            ui.label(
                                                RichText::new(error.to_string())
                                                    .color(if cancelled { MUTED } else { FAILED })
                                                    .strong(),
                                            );
                                        }
                                    });
                                }
                            });
                    });
            });
        #[cfg(not(windows))]
        if let Some(dialog) = &mut self.picker {
            let (close, selection) = dialog.show(context);
            if let Some((picker, path)) = selection {
                self.apply_selection(picker, path);
            }
            if close {
                self.picker = None;
            }
        }
    }
}

fn card() -> Frame {
    Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(10)
        .inner_margin(Margin::same(15))
        .outer_margin(Margin::symmetric(0, 3))
}

fn draw_mark(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(47.0, 47.0), Sense::hover());
    ui.painter().rect_filled(rect, 10, ACCENT);
    for row in 0..3 {
        for column in 0..3 {
            let origin = rect.min + vec2(10.0 + column as f32 * 10.0, 10.0 + row as f32 * 10.0);
            let color = if column == 2 || row == 2 {
                Color32::from_rgb(144, 202, 168)
            } else {
                WHITE
            };
            ui.painter()
                .rect_filled(Rect::from_min_size(origin, Vec2::splat(7.0)), 1.5, color);
        }
    }
}

fn path_field(ui: &mut Ui, field: &mut PathField, picker: Picker) -> (bool, bool) {
    ui.label(RichText::new(picker.label()).strong());
    ui.horizontal(|ui| {
        let browse_width = 82.0;
        let width =
            (ui.available_width() - ui.spacing().item_spacing.x - browse_width - 16.0).max(110.0);
        let edit = TextEdit::singleline(&mut field.text)
            .desired_width(width)
            .hint_text(picker.prompt())
            .background_color(CANVAS)
            .margin(Margin::symmetric(8, 7))
            .min_size(vec2(0.0, 31.0));
        let response = ui.add(edit);
        if response.changed() {
            field.native = None;
        }
        let changed =
            response.lost_focus() && field.native.as_deref() != Some(Path::new(&field.text));
        let browse = ui
            .add_sized(
                [browse_width, 31.0],
                Button::new("Browse…").corner_radius(5),
            )
            .clicked();
        (changed, browse)
    })
    .inner
}

fn ratio(done: u64, total: u64) -> f64 {
    if total == 0 {
        1.0
    } else {
        done as f64 / total as f64
    }
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        unit += 1;
        value /= 1024.0;
    }
    format!("{value:.2} {}", UNITS[unit])
}

fn overhead(bytes: u64, layout: Estimate) -> String {
    if layout.original_bytes == 0 {
        size(bytes)
    } else {
        format!(
            "{} ({:.2}%)",
            size(bytes),
            100.0 * ratio(bytes, layout.original_bytes)
        )
    }
}

fn speed(bytes: u64, elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds > 0.0 {
        format!("{:.1} MiB/s", bytes as f64 / (1_048_576.0 * seconds))
    } else {
        "— MiB/s".to_owned()
    }
}

fn show_report(ui: &mut Ui, tab: Tab, report: &Report) {
    let (title, color) = match tab {
        Tab::Protect => ("Recovery files created", ACCENT),
        Tab::Recover if report.output.is_some() => ("Verified copy saved", ACCENT),
        Tab::Recover if report.unrecoverable_stripes > 0 => {
            ("Recovery capacity exceeded or stripe inconsistent", FAILED)
        }
        Tab::Recover => ("Replacement hash check failed", FAILED),
        Tab::Verify if report.is_healthy() => ("File and recovery data are healthy", ACCENT),
        Tab::Verify if report.unrecoverable_stripes > 0 => ("Unrecoverable stripes found", FAILED),
        Tab::Verify if report.damaged_data_blocks == 0 && report.hash_matches == Some(false) => {
            ("The full-file BLAKE3 hash does not match", FAILED)
        }
        Tab::Verify => ("Integrity issues found", DAMAGED),
    };
    ui.label(RichText::new(title).size(19.0).strong().color(color));
    if let Some(output) = &report.output {
        ui.add(
            egui::Label::new(display_path(output))
                .selectable(true)
                .wrap(),
        );
    }
    if let Some(output) = &report.issue_report {
        ui.add(
            egui::Label::new(format!("Block report   {}", display_path(output)))
                .selectable(true)
                .wrap(),
        );
    }
    ui.label(
        RichText::new(format!(
            "{}  ·  Actual overhead {}  ·  Up to {} erasures per stripe",
            speed(report.layout.original_bytes, report.elapsed),
            overhead(report.observed_bundle_bytes, report.layout),
            report.config.parity_blocks
        ))
        .color(MUTED),
    );
    if tab != Tab::Protect {
        if !report.input_size_matches() {
            let actual = report
                .observed_input_bytes
                .map_or_else(|| "missing".to_owned(), size);
            ui.label(
                RichText::new(format!(
                    "Original file size   {actual} · expected {}",
                    size(report.layout.original_bytes)
                ))
                .color(DAMAGED),
            );
        }
        for (lane, length) in &report.parity_size_issues {
            let actual = length.map_or_else(|| "missing".to_owned(), size);
            ui.label(
                RichText::new(format!(
                    "Parity lane {}   {actual} · expected {}",
                    lane + 1,
                    size(report.layout.bytes_per_parity_file)
                ))
                .color(DAMAGED),
            );
        }
        ui.label(format!(
            "{} data blocks damaged  ·  {} parity blocks damaged  ·  {} recovered  ·  {} unrecoverable stripes",
            report.damaged_data_blocks, report.damaged_parity_blocks, report.recovered_blocks, report.unrecoverable_stripes
        ));
        integrity_map(ui, report);
        if !report.issues.is_empty() {
            let total = report.damaged_data_blocks + report.damaged_parity_blocks;
            egui::CollapsingHeader::new(format!(
                "Affected blocks · showing {} of {total}",
                report.issues.len()
            ))
            .show(ui, |ui| {
                for issue in &report.issues {
                    ui.label(
                        RichText::new(format!(
                            "Stripe {}  ·  {} lane {}  ·  Byte {}  ·  {:?}",
                            issue.stripe + 1,
                            if issue.parity { "parity" } else { "data" },
                            issue.lane + 1,
                            issue.byte_offset,
                            issue.state
                        ))
                        .monospace()
                        .color(state_color(issue.state)),
                    );
                }
            });
        }
    }
    ui.add(
        egui::Label::new(
            RichText::new(format!("Original BLAKE3   {}", report.original_hash))
                .small()
                .color(MUTED)
                .monospace(),
        )
        .selectable(true)
        .wrap(),
    );
}

fn state_color(state: BlockState) -> Color32 {
    match state {
        BlockState::Healthy => HEALTHY,
        BlockState::Damaged => DAMAGED,
        BlockState::Recovered => REPAIRED,
        BlockState::Unrecoverable => FAILED,
    }
}

fn integrity_map(ui: &mut Ui, report: &Report) {
    if report.map.cells.is_empty() {
        return;
    }
    ui.label(RichText::new("Integrity map").strong());
    let columns = ((ui.available_width() / 13.0) as usize)
        .max(1)
        .min(report.map.cells.len());
    let rows = report.map.cells.len().div_ceil(columns);
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), rows as f32 * 13.0),
        Sense::hover(),
    );
    let width = rect.width() / columns as f32;
    let pointer = ui.input(|input| input.pointer.hover_pos());
    let mut hovered = None;
    for (index, state) in report.map.cells.iter().copied().enumerate() {
        let x = (index % columns) as f32 * width;
        let y = (index / columns) as f32 * 13.0;
        let cell = Rect::from_min_size(rect.min + vec2(x, y), vec2(width - 2.0, 11.0));
        ui.painter().rect_filled(cell, 2, state_color(state));
        if pointer.is_some_and(|point| cell.contains(point)) {
            hovered = Some((index, state));
        }
    }
    if let Some((index, state)) = hovered {
        let range = report.map.slot_range(index);
        let lanes = u64::from(report.config.data_blocks + report.config.parity_blocks);
        let coordinate = |slot: u64| {
            let lane = slot % lanes;
            let data = u64::from(report.config.data_blocks);
            let (kind, lane) = if lane < data {
                ("data", lane)
            } else {
                ("parity", lane - data)
            };
            format!("stripe {}, {kind} lane {}", slot / lanes + 1, lane + 1)
        };
        let first = coordinate(*range.start());
        let label = if range.start() == range.end() {
            format!("{state:?} · {first}")
        } else {
            format!("{state:?} · {first} through {}", coordinate(*range.end()))
        };
        response.on_hover_text(label);
    }
    ui.horizontal_wrapped(|ui| {
        for (state, label) in [
            (BlockState::Healthy, "Healthy"),
            (BlockState::Damaged, "Damaged"),
            (BlockState::Recovered, "Recovered"),
            (BlockState::Unrecoverable, "Unrecoverable"),
        ] {
            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 15.0), Sense::hover());
            ui.painter().circle_filled(
                pos2(dot.center().x, dot.center().y),
                4.0,
                state_color(state),
            );
            ui.label(RichText::new(label).small().color(MUTED));
        }
    });
}
