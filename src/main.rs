#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use barnacle::batch::{Batch, Grade, Mode, Phase, Settings, Slot, State};
use barnacle::sound::{self, Sound};
use barnacle::console::{self, Level};
use barnacle::{platform, source, tr, trf};
use eframe::egui::{
    self, Align2, Button, Color32, ComboBox, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Id, Margin,
    Modal, Panel, Rect, RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::Arc;
use std::time::Duration;

const BG: Color32 = Color32::from_rgb(0x11, 0x16, 0x1b);
const PANEL: Color32 = Color32::from_rgb(0x1a, 0x21, 0x27);
const RAISED: Color32 = Color32::from_rgb(0x24, 0x2d, 0x35);
const INK: Color32 = Color32::from_rgb(0xe9, 0xef, 0xf3);
const MUTED: Color32 = Color32::from_rgb(0xa3, 0xb2, 0xbe);
const LINE: Color32 = Color32::from_rgb(0x35, 0x42, 0x4d);
const DASH: Color32 = Color32::from_rgb(0x5d, 0x6f, 0x7d);
const BLUE: Color32 = Color32::from_rgb(0x2c, 0x69, 0xd6);
const BLUE_SOFT: Color32 = Color32::from_rgb(0x1b, 0x31, 0x57);
const GREEN: Color32 = Color32::from_rgb(0x0b, 0x7a, 0x3b);
const GREEN_DIM: Color32 = Color32::from_rgb(0x06, 0x3f, 0x20);
const GREEN_TEXT: Color32 = Color32::from_rgb(0x5f, 0xd4, 0x8d);
const RED: Color32 = Color32::from_rgb(0xb9, 0x1c, 0x1c);
const RED_DIM: Color32 = Color32::from_rgb(0x5f, 0x0b, 0x0b);
const RED_TEXT: Color32 = Color32::from_rgb(0xff, 0x8f, 0x8f);
const YELLOW: Color32 = Color32::from_rgb(0xff, 0xd2, 0x3f);
const YELLOW_DIM: Color32 = Color32::from_rgb(0xd6, 0xa8, 0x1c);
const YELLOW_EMPTY: Color32 = Color32::from_rgb(0x4d, 0x40, 0x14);
const DARK: Color32 = Color32::from_rgb(0x14, 0x21, 0x2b);

fn main() -> eframe::Result {
    if platform::helper_main() {
        return Ok(());
    }
    console::info(trf!("Barnacle {} запущено, {}", "Barnacle {} started, {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS));
    if let Some(path) = config_dir().and_then(|dir| console::open_file(&dir)) {
        console::info(trf!("Журнал пишеться у {}", "The log is written to {}", path.display()));
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1400.0, 800.0]).with_min_inner_size([1100.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native("Barnacle", options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))))
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn plain(size: f32) -> FontId {
    FontId::proportional(size)
}

fn setup_style(ctx: &egui::Context) {
    const REGULAR: &[&str] = &[
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    const BOLD: &[&str] = &[
        "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
        "C:\\Windows\\Fonts\\segoeuib.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ];
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (family, name, paths) in
        [(FontFamily::Proportional, "regular", REGULAR), (FontFamily::Name("bold".into()), "bold", BOLD)]
    {
        let mut list = fallback.clone();
        if let Some(data) = paths.iter().find_map(|p| std::fs::read(p).ok()) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(data)));
            list.insert(0, name.into());
        }
        fonts.families.insert(family, list);
    }
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        for font in style.text_styles.values_mut() {
            font.size = 15.0;
        }
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 8.0);
        style.spacing.interact_size.y = 34.0;
        style.spacing.icon_width = 18.0;
        style.spacing.icon_width_inner = 10.0;
        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = BG;
        v.selection.bg_fill = BLUE;
        v.override_text_color = Some(INK);
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(6);
            w.weak_bg_fill = RAISED;
            w.bg_stroke = Stroke::new(1.0, LINE);
        }
        v.widgets.inactive.bg_fill = BG;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, DASH);
        v.widgets.inactive.fg_stroke = Stroke::new(1.5, INK);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, MUTED);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    });
}

fn config_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support")
    } else {
        PathBuf::from(std::env::var_os("HOME")?).join(".config")
    };
    Some(base.join("Barnacle"))
}

fn config_path() -> Option<PathBuf> {
    Some(config_dir()?.join("settings.json"))
}

fn load_settings() -> Settings {
    config_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn save_settings(settings: &Settings) {
    if let (Some(path), Ok(data)) = (config_path(), serde_json::to_vec_pretty(settings)) {
        let _ = path.parent().map(std::fs::create_dir_all);
        // Through a temporary file: a crash halfway must not lose the settings.
        let new = path.with_extension("new");
        let _ = std::fs::write(&new, data).and_then(|()| std::fs::rename(&new, path));
    }
}

fn megabytes(bytes: u64) -> String {
    if bytes < 100_000 {
        return trf!("{} КБ", "{} KB", bytes.div_ceil(1000)); // "0,0 МБ" looks like an empty file
    }
    let size = bytes as f64 / 1e6;
    if cfg!(feature = "english") { format!("{size:.1} MB") } else { format!("{size:.1} МБ").replace('.', ",") }
}

/// "1 файл", "3 файли", "5 файлів".
fn count_files(n: usize) -> String {
    if cfg!(feature = "english") {
        return format!("{n} file{}", if n == 1 { "" } else { "s" });
    }
    let word = match (n % 10, n % 100) {
        (_, 11..=14) => "файлів",
        (1, _) => "файл",
        (2..=4, _) => "файли",
        _ => "файлів",
    };
    format!("{n} {word}")
}

struct Measured {
    dir: bool,
    /// Number of files and their size.
    size: Result<(usize, u64), String>,
}
type Channel<T> = (Sender<T>, Receiver<T>);

#[derive(Clone, Copy)]
enum Pick {
    Files,
    Folder,
    Stick,
}

struct App {
    settings: Settings,
    saved: String,
    batch: Batch,
    sizes: HashMap<PathBuf, Measured>,
    measured: Channel<(PathBuf, Measured)>,
    confirm: bool,
    /// The answer of the file dialog while it is open.
    picking: Option<Receiver<Vec<PathBuf>>>,
    /// Show the log of this tile only.
    only: Option<usize>,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        setup_style(ctx);
        let settings = load_settings();
        let app = Self {
            batch: Batch::new(settings.ports.clone()),
            saved: String::new(),
            sizes: HashMap::new(),
            measured: channel(),
            confirm: false,
            picking: None,
            only: None,
            settings,
        };
        // While no batch is running, watch USB only for the console.
        let (batch, repaint) = (app.batch.clone(), ctx.clone());
        std::thread::spawn(move || {
            loop {
                if batch.lock().phase == Phase::Idle {
                    if let Ok(scan) = platform::scan() {
                        batch.follow_hub(&scan);
                    }
                    repaint.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(1500));
            }
        });
        for path in app.settings.sources.clone() {
            app.measure(ctx, path);
        }
        app
    }

    fn add(&mut self, ctx: &egui::Context, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            if !self.settings.sources.contains(&path) {
                self.settings.sources.push(path.clone());
                self.measure(ctx, path);
            }
        }
    }

    /// The dialog opens from another thread and nobody waits for it. A blocking call
    /// in the middle of event handling crashed the program when the dialog was resized.
    fn pick(&mut self, ctx: &egui::Context, what: Pick) {
        if self.picking.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.picking = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let dialog = rfd::AsyncFileDialog::new();
            let picked = pollster::block_on(async {
                match what {
                    Pick::Files => dialog.pick_files().await,
                    Pick::Folder => dialog.pick_folder().await.map(|f| vec![f]),
                    Pick::Stick => {
                        let start = if cfg!(target_os = "macos") { "/Volumes" } else { "" };
                        dialog.set_directory(start).set_title(tr!("Обери флешку", "Choose a USB stick")).pick_folder().await.map(|f| vec![f])
                    }
                }
            });
            let _ = tx.send(picked.unwrap_or_default().iter().map(|f| f.path().to_path_buf()).collect());
            ctx.request_repaint();
        });
    }

    /// Measures the size in the background so the window does not freeze on large folders.
    fn measure(&self, ctx: &egui::Context, path: PathBuf) {
        let (tx, ctx) = (self.measured.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = Measured { dir: path.is_dir(), size: source::measure(&path).map_err(|e| e.to_string()) };
            let _ = tx.send((path, result));
            ctx.request_repaint();
        });
    }

    fn start(&mut self) {
        self.confirm = false;
        self.only = None;
        self.batch.start(self.settings.clone());
    }

    fn side(&mut self, ui: &mut Ui, phase: Phase) {
        let idle = phase == Phase::Idle;
        Panel::bottom("start").show_separator_line(true).frame(egui::Frame::new().fill(PANEL).inner_margin(Margin { left: 0, right: 14, top: 14, bottom: 14 })).show(
            ui,
            |ui| {
                let (note, text) = match phase {
                    Phase::Idle if self.settings.mode == Mode::Write => {
                        (tr!("Усе на вставлених флешках буде стерто.", "Everything on inserted sticks will be erased."), tr!("Почати", "Start"))
                    }
                    Phase::Idle if self.settings.mode == Mode::Add => {
                        (tr!("Однакові файли пропускаються, змінені перезаписуються, решта лишається.", "Identical files are skipped, changed ones overwritten, the rest stays."), tr!("Почати", "Start"))
                    }
                    Phase::Idle => (tr!("Файли, що не збігаються, замінюються без запиту.", "Files that differ are replaced without asking."), tr!("Почати", "Start")),
                    Phase::Preparing => (tr!("Читаю файли й готую доступ до флешок.", "Reading files and getting access to sticks."), tr!("Готую…", "Preparing…")),
                    Phase::Running => (tr!("Вставляй флешки, усе починається саме.", "Plug in sticks, everything starts by itself."), tr!("Зупинити", "Stop")),
                    Phase::Stopping => (tr!("Дописую розпочаті флешки, не витягуй їх.", "Finishing the started sticks, do not remove them."), tr!("Зупиняю…", "Stopping…")),
                    Phase::Ports => (tr!("Вставляй кардрідери чи флешки по черзі: 1, 2, 3… Уже вставлені витягни й встав.", "Plug in card readers or sticks one by one: 1, 2, 3… Replug those already in."), tr!("Порти готові", "Ports are ready")),
                };
                ui.label(RichText::new(note).size(13.0).color(MUTED));
                let enabled = match phase {
                    Phase::Idle => !self.settings.sources.is_empty(),
                    Phase::Running | Phase::Ports => true,
                    _ => false,
                };
                let fill = if idle { BLUE } else { RAISED };
                let button = Button::new(RichText::new(text).font(bold(20.0))).fill(fill);
                let size = vec2(ui.available_width(), 56.0);
                if ui.add_enabled_ui(enabled, |ui| ui.add_sized(size, button)).inner.clicked() {
                    match (idle, self.settings.mode) {
                        (true, Mode::Write) => self.confirm = true,
                        (true, Mode::Add | Mode::Fix) => self.start(),
                        _ => self.batch.stop(),
                    }
                }
            },
        );
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            // Margin on the right so the scroll bar does not cover the buttons.
            ui.set_max_width(ui.available_width() - 14.0);
            ui.add_enabled_ui(idle, |ui| {
                self.sources(ui);
                ui.add_space(14.0);
                self.modes(ui);
                ui.add_space(14.0);
                self.options(ui);
            });
        });
    }

    fn sources(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Правильні файли", "Correct files")).font(bold(17.0)));
            if self.settings.sources.len() > 1 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr!("Очистити", "Clear")).on_hover_text(tr!("Прибрати все зі списку. Самі файли лишаться", "Remove everything from the list. The files themselves stay")).clicked() {
                        self.settings.sources.clear();
                        self.sizes.clear();
                    }
                });
            }
        });
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let zone = egui::Frame::new().inner_margin(12.0).show(ui, |ui| {
            // Windows does not let files be dragged into a program with administrator rights.
            let text = if cfg!(windows) { tr!("Що записувати на флешки:", "What to write to the sticks:") } else { tr!("Перетягни сюди або додай:", "Drop here or add:") };
            ui.vertical_centered(|ui| ui.label(RichText::new(text).size(14.0)));
            ui.spacing_mut().button_padding.x = 4.0;
            ui.columns(3, |c| {
                let size = vec2(c[0].available_width(), 40.0);
                for (ui, (text, hint, what)) in c.iter_mut().zip([
                    (tr!("+ Файли", "+ Files"), tr!("Додати один або кілька файлів", "Add one or more files"), Pick::Files),
                    (tr!("+ Папка", "+ Folder"), tr!("Додати папку з усім, що в ній", "Add a folder with everything in it"), Pick::Folder),
                    (tr!("+ Флешка", "+ Stick"), tr!("Взяти файли з флешки-зразка", "Take the files from a sample stick"), Pick::Stick),
                ]) {
                    if ui.add_sized(size, Button::new(text)).on_hover_text(hint).clicked() {
                        self.pick(&ctx, what);
                    }
                }
            });
        });
        dashed(ui.painter(), zone.response.rect, if hovering { YELLOW } else { DASH });

        let mut remove = None;
        // A long list scrolls on its own and does not push the modes off the screen.
        // The height cuts the fourth card, so it is clear that there is more below.
        let long = self.settings.sources.len() > 4;
        ScrollArea::vertical().id_salt("sources").max_height(if long { 225.0 } else { f32::INFINITY }).show(ui, |ui| {
            if long {
                ui.set_max_width(ui.available_width() - 14.0);
            }
            for (i, path) in self.settings.sources.iter().enumerate() {
                if source_card(ui, path, self.sizes.get(path)) {
                    remove = Some(i);
                }
            }
        });
        if let Some(i) = remove {
            let path = self.settings.sources.remove(i);
            self.sizes.remove(&path);
        }
        let known = || self.settings.sources.iter().filter_map(|p| self.sizes.get(p)?.size.as_ref().ok());
        let (files, bytes) = known().fold((0, 0), |(n, s), (files, size)| (n + files, s + size));
        if files > 0 {
            ui.horizontal(|ui| {
                ui.label(RichText::new(trf!("Разом: {}", "Total: {}", count_files(files))).font(bold(15.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(megabytes(bytes)).font(bold(15.0)))
                });
            });
        }
    }

    fn modes(&mut self, ui: &mut Ui) {
        ui.label(RichText::new(tr!("Що робити з флешкою", "What to do with a stick")).font(bold(17.0)));
        for (mode, title, hint) in [
            (Mode::Write, tr!("Стерти й записати", "Erase and write"), tr!("Форматує у FAT32", "Formats as FAT32")),
            (Mode::Add, tr!("Просто записати", "Just write"), tr!("Дописує лише те, чого бракує", "Adds only what is missing")),
            (Mode::Fix, tr!("Порівняти й виправити", "Compare and fix"), tr!("Замінює лише файли, що не збігаються", "Replaces only the files that differ")),
        ] {
            let on = self.settings.mode == mode;
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::click());
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, title));
            let edge = if on || response.has_focus() { Color32::from_rgb(0x6b, 0x9c, 0xf2) } else { LINE };
            let painter = ui.painter();
            painter.rect(rect, 8.0, if on { BLUE_SOFT } else { PANEL }, Stroke::new(1.0, edge), StrokeKind::Inside);
            let dot = rect.left_center() + vec2(20.0, 0.0);
            painter.circle_stroke(dot, 7.0, Stroke::new(1.5, if on { INK } else { DASH }));
            if on {
                painter.circle_filled(dot, 3.5, INK);
            }
            painter.text(rect.left_top() + vec2(38.0, 10.0), Align2::LEFT_TOP, title, bold(15.0), INK);
            let hint = fit(painter, hint, plain(13.0), MUTED, rect.width() - 46.0);
            painter.galley(rect.left_top() + vec2(38.0, 32.0), hint, MUTED);
            if response.clicked() && ui.is_enabled() {
                self.settings.mode = mode;
            }
        }
        if self.settings.mode == Mode::Fix {
            ui.checkbox(&mut self.settings.delete_extra, tr!("Видаляти зайві файли", "Delete extra files"))
                .on_hover_text(tr!("Ті, що є на флешці, але яких немає серед правильних", "Those on the stick that are not among the correct files"));
        }
        if self.settings.mode != Mode::Write {
            ui.checkbox(&mut self.settings.quick, tr!("Швидке порівняння", "Quick compare")).on_hover_text(
                tr!(
                    "Звіряє назви, розміри й частини кожного файлу. \
                     Пошкодження всередині файлу може не помітити",
                    "Checks names, sizes and parts of every file. \
                     Damage inside a file may go unnoticed"
                ),
            );
        }
    }

    fn options(&mut self, ui: &mut Ui) {
        let ports = self.settings.ports.len();
        let s = &mut self.settings;
        ui.collapsing(RichText::new(tr!("Налаштування", "Settings")).font(bold(15.0)), |ui| {
            ui.checkbox(&mut s.contents_to_root, tr!("Класти вміст папки в корінь флешки", "Put folder contents in the stick root"))
                .on_hover_text(tr!("Без галочки на флешці буде сама папка", "Otherwise the folder itself goes to the stick"));
            ui.label(tr!("Перевіряти після запису", "Verify after writing"));
            let name = |n| match n {
                0 => tr!("Не перевіряти", "Do not verify").to_owned(),
                1 => tr!("Кожну флешку", "Every stick").to_owned(),
                n => trf!("Кожну {n}-ту", "Every {n}th"),
            };
            ComboBox::from_id_salt("verify").width(200.0).selected_text(name(s.verify_every)).show_ui(ui, |ui| {
                for n in [1, 10, 0] {
                    ui.selectable_value(&mut s.verify_every, n, name(n));
                }
            });
            ui.label(tr!("Назва флешки (латиниця, до 11 знаків)", "Stick name (Latin letters, up to 11)"));
            ui.add(TextEdit::singleline(&mut s.label).char_limit(11).desired_width(200.0).margin(Margin::symmetric(8, 8)));
            ui.label(tr!("Не чіпати флешки, більші за", "Leave alone sticks larger than"));
            ComboBox::from_id_salt("max").width(200.0).selected_text(trf!("{} ГБ", "{} GB", s.max_gb)).show_ui(ui, |ui| {
                for n in [8, 16, 32, 64, 128] {
                    ui.selectable_value(&mut s.max_gb, n, trf!("{n} ГБ", "{n} GB"));
                }
            });
            ui.label(tr!("Оцінка швидкості запису, МБ/с", "Write speed grades, MB/s"));
            ui.horizontal(|ui| {
                ui.label(tr!("Повільна до", "Slow below"));
                ui.add(egui::DragValue::new(&mut s.slow_below).range(1..=500));
            });
            ui.horizontal(|ui| {
                ui.label(tr!("Швидка від", "Fast from"));
                ui.add(egui::DragValue::new(&mut s.fast_from).range(1..=1000));
            });
            s.fast_from = s.fast_from.max(s.slow_below);
            ui.checkbox(&mut s.sound, tr!("Звукові сигнали", "Sounds"));
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr!("Звук «Готово»", "“Done” sound")).clicked() {
                    sound::play(Sound::Done);
                }
                if ui.button(tr!("Звук «Помилка»", "“Error” sound")).clicked() {
                    sound::play(Sound::Error);
                }
            });
            ui.label(if ports > 0 { trf!("Прив'язано портів: {ports}, збережено", "Ports assigned: {ports}, saved") } else { tr!("Порти ще не прив'язано", "No ports assigned yet").into() });
            if ui.button(tr!("Прив'язати порти по черзі", "Assign ports one by one")).clicked() {
                self.batch.learn_ports();
            }
            if let Some(on) = platform::passwordless() {
                let text = if on { tr!("Знову питати пароль", "Ask for the password again") } else { tr!("Не питати пароль", "Do not ask for the password") };
                if ui.button(text).on_hover_text(tr!("Пароль адміністратора треба ввести ще раз, востаннє", "The administrator password is needed one last time")).clicked() {
                    platform::set_passwordless(!on);
                }
            }
        });
    }

    fn main(&mut self, ui: &mut Ui, phase: Phase) {
        let (slots, counts, log, ports, error) = {
            let s = self.batch.lock();
            let log: Vec<_> = s.log.iter().filter(|l| self.only.is_none_or(|o| o == l.slot)).cloned().collect();
            (s.slots.clone(), [s.written, s.matched, s.fixed, s.failed, s.working() as u64], log, s.ports.len(), s.error.clone())
        };
        let [written, matched, fixed, failed, working] = counts;
        ui.horizontal(|ui| {
            let mut stat = |n: u64, text: &str, color: Color32| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(RichText::new(n.to_string()).font(bold(42.0)).color(color));
                    ui.label(RichText::new(text).color(color));
                });
                ui.add_space(26.0);
            };
            if written > 0 || self.settings.mode != Mode::Fix {
                stat(written, tr!("готово", "done"), GREEN_TEXT);
            } else {
                stat(matched, tr!("збіглося", "matched"), GREEN_TEXT);
                stat(fixed, tr!("виправлено", "fixed"), GREEN_TEXT);
            }
            stat(failed, tr!("з помилкою", "failed"), if failed > 0 { RED_TEXT } else { INK });
            stat(working, tr!("у роботі", "in progress"), INK);
            if !self.settings.console {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if ui.button(tr!("Консоль", "Console")).clicked() {
                        self.settings.console = true;
                    }
                });
            }
        });
        if let Some(error) = error {
            ui.label(RichText::new(error).font(bold(15.0)).color(RED_TEXT));
        }
        ui.add_space(6.0);

        // Tiles: up to 8 per row depending on the width, as many rows as needed.
        let gap = 12.0;
        let fits = ((ui.available_width() + gap) / (100.0 + gap)) as usize;
        let columns = slots.len().min(fits.min(8)).max(1);
        let rows = slots.len().div_ceil(columns);
        let width = (ui.available_width() - gap * (columns - 1) as f32) / columns as f32;
        let width = width.min(260.0); // a few tiles are not stretched over the whole window
        let height = ((ui.available_height() * 0.62 - gap * (rows - 1) as f32) / rows as f32).clamp(150.0, 460.0);
        let (area, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), height * rows as f32 + gap * (rows - 1) as f32),
            Sense::hover(),
        );
        for (i, slot) in slots.iter().enumerate() {
            let at = vec2((i % columns) as f32 * (width + gap), (i / columns) as f32 * (height + gap));
            let rect = Rect::from_min_size(area.min + at, vec2(width, height));
            if tile(ui, rect, i, slot, phase, ports, self.only == Some(i)) {
                self.only = if self.only == Some(i) { None } else { Some(i) };
            }
        }
        ui.add_space(10.0);

        egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(8.0).inner_margin(14.0).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.horizontal(|ui| {
                let title = self.only.map_or(tr!("Журнал", "Log").to_owned(), |i| trf!("Журнал порту {}", "Log of port {}", i + 1));
                ui.label(RichText::new(title).font(bold(17.0)));
                if self.only.is_some() && ui.button(tr!("Показати всі", "Show all")).clicked() {
                    self.only = None;
                }
            });
            if log.is_empty() {
                ui.label(RichText::new(tr!("Поки порожньо", "Nothing yet")).color(MUTED));
            }
            // Rows must be exactly as high as show_rows assumes, or the log cannot be scrolled to the end.
            ui.spacing_mut().interact_size.y = 22.0;
            ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, log.len(), |ui, range| {
                for line in &log[range] {
                    ui.horizontal(|ui| {
                        ui.set_height(22.0);
                        ui.add_sized([24.0, 20.0], egui::Label::new(RichText::new((line.slot + 1).to_string()).font(bold(15.0))));
                        let color = if line.ok { GREEN_TEXT } else { RED_TEXT };
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(8.0);
                            ui.label(RichText::new(&line.result).color(color));
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(&line.what).truncate())
                            });
                        });
                    });
                }
            });
        });
    }

    fn console(&mut self, ui: &mut Ui) {
        let lines = console::lines();
        ui.horizontal(|ui| {
            // In the narrowest console the buttons need all the space.
            if ui.available_width() > 290.0 {
                ui.label(RichText::new(tr!("Консоль", "Console")).font(bold(17.0)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr!("Сховати", "Hide")).clicked() {
                    self.settings.console = false;
                }
                if ui.button(tr!("Копіювати", "Copy")).clicked() {
                    let text: Vec<_> = lines.iter().map(|l| format!("{} {}", l.time, l.text)).collect();
                    ui.ctx().copy_text(text.join("\n"));
                }
            });
        });
        egui::Frame::new().fill(BG).corner_radius(6.0).inner_margin(10.0).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                for line in &lines {
                    let color = match line.level {
                        Level::Info => INK,
                        Level::Good => GREEN_TEXT,
                        Level::Error => RED_TEXT,
                    };
                    let mut text = egui::text::LayoutJob::default();
                    let font = FontId::monospace(12.5);
                    text.append(&line.time, 0.0, egui::TextFormat::simple(font.clone(), MUTED));
                    text.append(&line.text, 8.0, egui::TextFormat::simple(font, color));
                    ui.add(egui::Label::new(text).wrap());
                }
            });
        });
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::window(&ctx.global_style()).inner_margin(22.0);
        let modal = Modal::new(Id::unique("confirm")).frame(frame).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.label(RichText::new(tr!("Стирати всі вставлені флешки?", "Erase all inserted sticks?")).font(bold(22.0)));
            ui.label(trf!(
                "Поки йде робота, програма зітре кожну нову USB-флешку до {} ГБ без додаткового запиту.", "While working, the program erases every new USB stick up to {} GB without asking again.",
                self.settings.max_gb
            ));
            ui.label(tr!("•  Не вставляй особисті флешки.", "•  Do not plug in personal sticks."));
            ui.label(tr!("•  Диски, підключені зараз, програма не чіпатиме.", "•  Disks connected right now will not be touched."));
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(Button::new(RichText::new(tr!("Стирати й записувати", "Erase and write")).font(bold(15.0))).fill(RED)).clicked() {
                    self.start();
                }
                if ui.button(tr!("Скасувати", "Cancel")).clicked() {
                    self.confirm = false;
                }
            });
        });
        if modal.should_close() {
            self.confirm = false;
        }
    }
}

/// One added file or folder. Returns `true` if it should be removed from the list.
fn source_card(ui: &mut Ui, path: &Path, measured: Option<&Measured>) -> bool {
    let frame = egui::Frame::new().fill(BG).stroke(Stroke::new(1.0, LINE)).corner_radius(8.0);
    frame.inner_margin(Margin { left: 10, right: 8, top: 8, bottom: 8 }).show(ui, |ui| {
        let size = vec2(ui.available_width(), 38.0);
        ui.allocate_ui_with_layout(size, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let button = Button::new(RichText::new(tr!("Видалити", "Remove")).size(14.0).color(RED_TEXT));
            let removed = ui.add(button).on_hover_text(tr!("Прибрати зі списку. Сам файл лишиться на місці", "Remove from the list. The file itself stays where it is")).clicked();
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let (icon, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                source_icon(ui.painter(), icon, measured.is_some_and(|m| m.dir));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.spacing_mut().interact_size.y = 18.0;
                    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into());
                    ui.add(egui::Label::new(name).truncate()).on_hover_text(path.display().to_string());
                    let (text, color) = match measured {
                        None => (tr!("Рахую…", "Counting…").into(), MUTED),
                        Some(Measured { size: Err(_), .. }) => (tr!("Недоступно", "Unavailable").into(), RED_TEXT),
                        Some(Measured { size: Ok((n, size)), dir: true }) => {
                            (format!("{}, {}", count_files(*n), megabytes(*size)), MUTED)
                        }
                        Some(Measured { size: Ok((_, size)), dir: false }) => (megabytes(*size), MUTED),
                    };
                    let line = ui.add(egui::Label::new(RichText::new(text).size(13.0).color(color)).truncate());
                    if let Some(Measured { size: Err(e), .. }) = measured {
                        line.on_hover_text(e);
                    }
                });
            });
            removed
        })
        .inner
    })
    .inner
}

/// Drawn by hand: fonts of different systems do not have the same symbols.
fn source_icon(painter: &egui::Painter, rect: Rect, dir: bool) {
    if dir {
        let body = Rect::from_min_max(rect.min + vec2(1.0, 6.0), rect.max - vec2(1.0, 3.0));
        painter.rect_filled(Rect::from_min_size(rect.min + vec2(1.0, 3.0), vec2(9.0, 6.0)), 2.0, YELLOW_DIM);
        painter.rect_filled(body, 2.0, YELLOW);
    } else {
        let page = rect.shrink2(vec2(3.0, 1.0));
        painter.rect_filled(page, 2.0, INK);
        for y in [6.0, 10.0, 14.0] {
            painter.hline(page.left() + 3.0..=page.right() - 3.0, page.top() + y, Stroke::new(1.5, DASH));
        }
    }
}

/// One line of text; the font shrinks until the line fits.
fn fit(painter: &egui::Painter, text: &str, mut font: FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    loop {
        let line = painter.layout_no_wrap(text.into(), font.clone(), color);
        if line.size().x <= width || font.size <= 10.0 {
            return line;
        }
        font.size -= 0.5;
    }
}

fn dashed(painter: &egui::Painter, rect: Rect, color: Color32) {
    let r = rect.shrink(1.0);
    let path = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    painter.extend(Shape::dashed_line(&path, Stroke::new(1.5, color), 7.0, 6.0));
}

const PULL_OUT: &str = tr!("Витягни диск", "Remove disk");
/// How long a tile stays green before asking to pull the disk out.
const GREEN_TIME: Duration = Duration::from_secs(2);

/// A port tile. While working it fills with yellow from the bottom up.
/// Returns `true` if it was clicked.
fn tile(ui: &mut Ui, rect: Rect, index: usize, slot: &Slot, phase: Phase, ports: usize, selected: bool) -> bool {
    let response = ui.interact(rect, Id::unique(("tile", index)), Sense::click());
    let time = ui.input(|i| i.time);
    // Smooth blinking, slower than 3 times per second.
    let blink = |a: Color32, b: Color32, period: f64| {
        if phase == Phase::Idle {
            return a; // the batch is stopped, ports are no longer watched
        }
        a.lerp_to_gamma(b, (0.5 - 0.5 * (time / period * std::f64::consts::TAU).cos()) as f32)
    };
    let learned = phase == Phase::Ports && index < ports;
    let next = phase == Phase::Ports && index == ports;
    let mut fill = None;
    let (back, title, hint) = match &slot.state {
        State::Free if learned => (Some(BLUE_SOFT), tr!("Порт є", "Port set").into(), tr!("Номер збережено", "Number saved").into()),
        State::Free if next => (None, tr!("Наступний", "Next").into(), tr!("Встав кардрідер або флешку", "Plug in a card reader or a stick").into()),
        State::Free if phase == Phase::Ports => (None, tr!("Далі", "Later").into(), String::new()),
        State::Free => (None, tr!("Порожньо", "Empty").to_owned(), tr!("Встав флешку або картку", "Insert a stick or a card").to_owned()),
        State::Searching(n) => (Some(RAISED), tr!("Шукаю диск", "Looking for disk").into(), trf!("Перепідключаю флешку, спроба {n}", "Reconnecting the stick, attempt {n}")),
        State::Skipped(reason) => (Some(RAISED), tr!("Не чіпаю", "Left alone").into(), reason.clone()),
        State::Working { title, progress, speed } => {
            let shown = ui.ctx().animate_value_with_time(Id::unique(("fill", index)), *progress, 0.35);
            fill = Some(shown.clamp(0.0, 1.0));
            let speed = speed.map_or(String::new(), |s| trf!("{:.0} МБ/с", "{:.0} MB/s", s / 1e6));
            (Some(YELLOW_EMPTY), (*title).into(), speed)
        }
        // Briefly green first: all is well. Then blue: the disk is ejected, waiting for it to be pulled out.
        State::Done { title, hint, ejected: Some(at), .. } if at.elapsed() >= GREEN_TIME => {
            (Some(blink(BLUE, BLUE_SOFT, 1.0)), PULL_OUT.into(), format!("{title}. {hint}"))
        }
        State::Done { title, hint, ejected, .. } => {
            let hint = if ejected.is_some() { hint.clone() } else { trf!("Вийми через систему. {hint}", "Eject it in the system. {hint}") };
            (Some(blink(GREEN, GREEN_DIM, 1.0)), title.to_string(), hint)
        }
        State::Failed(reason) => (Some(blink(RED, RED_DIM, 0.7)), tr!("Помилка", "Error").into(), reason.clone()),
    };
    if fill.is_none() {
        ui.ctx().animate_value_with_time(Id::unique(("fill", index)), 0.0, 0.0);
    }
    let painter = ui.painter().with_clip_rect(rect.expand(2.0));
    let radius = 8.0;
    match back {
        Some(color) => {
            painter.rect_filled(rect, radius, color);
        }
        None => {
            dashed(&painter, rect, if next { blink(YELLOW, DASH, 1.0) } else { DASH });
        }
    }

    let free = back.is_none();
    let (narrow, low) = (rect.width() < 130.0, rect.height() < 220.0);
    let draw = |painter: &egui::Painter, color: Color32| {
        let pad = if narrow { 10.0 } else { 14.0 };
        let inner = rect.width() - pad * 2.0;
        let number = painter.text(rect.min + Vec2::splat(pad), Align2::LEFT_TOP, index + 1, bold(if low { 38.0 } else { 54.0 }), color);
        if let Some(part) = fill {
            let text = format!("{:.0}%", part * 100.0);
            if low {
                // In a low tile the percentage goes to the right of the number, instead of the size.
                let line = fit(painter, &text, bold(30.0), color, rect.right() - pad - number.right() - 4.0);
                painter.galley(pos2(rect.right() - pad - line.size().x, number.center().y - line.size().y / 2.0), line, color);
            } else {
                painter.text(rect.center(), Align2::CENTER_CENTER, text, bold((inner * 0.32).clamp(20.0, 56.0)), color);
            }
        }
        if slot.size > 0 && !free && !(low && matches!(slot.state, State::Working { .. } | State::Skipped(_))) {
            let size = trf!("{:.0} ГБ", "{:.0} GB", slot.size as f64 / 1e9);
            if narrow {
                painter.text(pos2(number.left(), number.bottom()), Align2::LEFT_TOP, size, plain(13.0), color);
            } else {
                painter.text(rect.right_top() + vec2(-pad, pad + 6.0), Align2::RIGHT_TOP, size, plain(14.0), color);
            }
        }
        // The hint font is chosen so words do not break in the middle and the text does not cover the number.
        let word = |size: f32| {
            hint.split(' ').map(|w| painter.layout_no_wrap(w.into(), plain(size), color).size().x).fold(0.0, f32::max)
        };
        let mut size = 14.0;
        let mut text = painter.layout(hint.clone(), plain(size), color, inner);
        while size > 9.0 && (word(size) > inner || text.size().y > rect.height() * 0.35) {
            size -= 0.5;
            text = painter.layout(hint.clone(), plain(size), color, inner);
        }
        // The request to pull the disk out must be readable from afar: large words, each on its own line.
        let title_text = if title == PULL_OUT {
            let widest = |size: f32| {
                title.split(' ').map(|w| painter.layout_no_wrap(w.into(), bold(size), color).size().x).fold(0.0, f32::max)
            };
            let mut size = if low { 24.0 } else { 40.0 };
            while size > 10.0 && widest(size) > inner {
                size -= 1.0;
            }
            painter.layout_no_wrap(title.replace(' ', "\n"), bold(size), color)
        } else {
            fit(painter, &title, bold(22.0), color, inner)
        };
        let y = rect.bottom() - pad - text.size().y;
        if let State::Done { speed: Some((grade, speed)), .. } = &slot.state {
            // Speed grade: a dark badge between the number and the title.
            let top = number.bottom() + if narrow { 18.0 } else { 4.0 };
            let bottom = y - 8.0 - title_text.size().y;
            let color = match grade {
                Grade::Slow => RED_TEXT,
                Grade::Medium => YELLOW,
                Grade::Fast => GREEN_TEXT,
            };
            let name = fit(painter, grade.name(), bold(if low { 18.0 } else { 30.0 }), color, inner - 8.0);
            let value = painter.layout_no_wrap(trf!("{speed:.0} МБ/с", "{speed:.0} MB/s"), plain(if low { 12.0 } else { 16.0 }), INK);
            let height = name.size().y + value.size().y + if low { 4.0 } else { 14.0 };
            let badge = Rect::from_center_size(pos2(rect.center().x, (top + bottom) / 2.0), vec2(inner, height));
            painter.rect_filled(badge, 6.0, BG);
            let name_at = badge.center_top() + vec2(-name.size().x / 2.0, if low { 2.0 } else { 7.0 });
            let value_at = pos2(badge.center().x - value.size().x / 2.0, name_at.y + name.size().y);
            painter.galley(name_at, name, color);
            painter.galley(value_at, value, INK);
        }
        painter.galley(pos2(rect.left() + pad, y - 4.0 - title_text.size().y), title_text, color);
        painter.galley(pos2(rect.left() + pad, y), text, color);
    };
    if let Some(part) = fill {
        // The text is drawn twice so it is readable on both the dark and the filled background.
        let level = rect.bottom() - rect.height() * part;
        let (above, below) = rect.split_top_bottom_at_y(level);
        let filled = painter.with_clip_rect(below);
        filled.rect_filled(rect, radius, blink(YELLOW, YELLOW_DIM, 1.6));
        draw(&filled, DARK);
        draw(&painter.with_clip_rect(above), INK);
    } else {
        draw(&painter, if free { MUTED } else { INK });
    }
    if selected || response.hovered() || response.has_focus() {
        let stroke = Stroke::new(if selected { 3.0 } else { 1.5 }, INK);
        painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr!("Показати журнал цього порту", "Show the log of this port")).clicked()
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        while let Ok((path, result)) = self.measured.1.try_recv() {
            self.sizes.insert(path, result);
        }
        match self.picking.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(paths)) => {
                self.picking = None;
                self.add(&ctx, paths);
            }
            Some(Err(TryRecvError::Disconnected)) => self.picking = None,
            _ => {}
        }
        let phase = {
            let s = self.batch.lock();
            // Not saved while binding: an unfinished list must not replace the finished one.
            if !matches!(s.phase, Phase::Ports | Phase::Stopping) && self.settings.ports != s.saved_ports() {
                self.settings.ports = s.saved_ports().to_vec();
            }
            s.phase
        };
        if phase == Phase::Idle {
            let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
            self.add(&ctx, dropped);
        } else {
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        Panel::left("side")
            .resizable(false)
            .exact_size(330.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(Margin { left: 18, right: 4, top: 16, bottom: 0 }))
            .show(ui, |ui| self.side(ui, phase));
        if self.settings.console {
            // Always leave enough room for the tiles.
            let widest = (ui.available_width() - 540.0).clamp(220.0, 600.0);
            Panel::right("console")
                .resizable(true)
                .default_size(340.0)
                .size_range(220.0..=widest)
                .frame(egui::Frame::new().fill(PANEL).inner_margin(14.0))
                .show(ui, |ui| self.console(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(20.0))
            .show(ui, |ui| self.main(ui, phase));
        if self.confirm {
            self.confirm(&ctx);
        }

        // Save the settings as soon as they change.
        let now = serde_json::to_string(&self.settings).unwrap_or_default();
        if now != self.saved {
            if !self.saved.is_empty() {
                save_settings(&self.settings);
            }
            self.saved = now;
        }
    }
}
