//! The conveyor: watches the ports and handles every new stick in its own thread.
use crate::console;
use crate::disk::{self, Blocks};
use crate::platform::{self, Drive, Scan, Session};
use crate::ports;
use crate::sound::{self, Sound};
use crate::source::{self, Source};
use crate::fat;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// How many tiles to show until ports are bound. After that, one per port.
pub const TILES: usize = 1;
const POLL: Duration = Duration::from_millis(400);
const STALLED: Duration = Duration::from_secs(45);
/// While opening, the system may be waiting for the user's permission.
const OPENING: Duration = Duration::from_secs(300);
const PREPARING: &str = tr!("Готую", "Preparing");
/// How long to wait for a disk before "replugging" the stick in software, and how many times.
const SILENCE: Duration = Duration::from_secs(6);
const REVIVALS: u32 = 3;
const LOG_LIMIT: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Mode {
    /// Format, then write.
    Write,
    /// Write next to what is already there, skipping identical files.
    Add,
    /// Compare and replace what differs.
    Fix,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    pub delete_extra: bool,
    /// Compare only parts of the files. Damage in between may go unnoticed.
    pub quick: bool,
    /// 0: never verify, 1: every stick, N: every Nth.
    pub verify_every: u64,
    pub label: String,
    pub max_gb: u64,
    /// Anything slower than this, MB/s, counts as slow.
    pub slow_below: u32,
    /// From this speed, MB/s, a stick counts as fast.
    pub fast_from: u32,
    pub sound: bool,
    pub contents_to_root: bool,
    pub sources: Vec<PathBuf>,
    pub ports: Vec<String>,
    /// Whether to show the console on the right.
    pub console: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Write,
            delete_extra: false,
            quick: false,
            verify_every: 1,
            label: "USB".into(),
            max_gb: 32,
            slow_below: 20,
            fast_from: 35,
            sound: true,
            contents_to_root: true,
            sources: Vec::new(),
            ports: Vec::new(),
            console: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Free,
    Skipped(String),
    /// The port has a device but no disk is visible: trying to wake it, attempt number.
    Searching(u32),
    Working {
        title: &'static str,
        /// Share of all the work on this stick, from 0 to 1.
        progress: f32,
        /// Bytes per second.
        speed: Option<f64>,
    },
    /// `ejected`: when the disk was ejected from the system; `None` if that failed.
    /// `speed`: grade and MB/s, if enough data was written.
    Done { title: &'static str, hint: String, ejected: Option<Instant>, speed: Option<(Grade, f64)> },
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Slot {
    pub state: State,
    pub size: u64,
    port: Option<String>,
    /// The disk handled here. One card reader takes different cards.
    drive: String,
    /// The medium is gone although the device is still in the port: the next card is welcome.
    vacant: bool,
    /// Tells the current stick from the previous one in the same port.
    generation: u64,
    touched: Instant,
}

impl Shared {
    /// Ports worth remembering between launches.
    pub fn saved_ports(&self) -> &[String] {
        let bound = if self.bound > 0 { self.bound } else { self.ports.len() };
        &self.ports[..bound.min(self.ports.len())]
    }
}

impl Slot {
    fn free() -> Self {
        Self { state: State::Free, size: 0, port: None, drive: String::new(), vacant: false, generation: 0, touched: Instant::now() }
    }
}

#[derive(Clone)]
pub struct LogLine {
    pub slot: usize,
    pub what: String,
    pub result: String,
    pub ok: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    Preparing,
    Running,
    Stopping,
    /// Port setup: sticks are only counted, nothing is written.
    Ports,
}

pub struct Shared {
    pub phase: Phase,
    pub slots: Vec<Slot>,
    pub ports: Vec<String>,
    /// How many of the first ports a person bound. The rest were added because something was plugged in.
    bound: usize,
    pub log: VecDeque<LogLine>,
    pub written: u64,
    pub matched: u64,
    pub fixed: u64,
    pub failed: u64,
    pub error: Option<String>,
    sound: bool,
    /// Never reset: a hung thread of an earlier batch must not match a new stick.
    counter: u64,
}

impl Shared {
    /// Whether tile `slot` still shows stick number `number`. The tile itself may be gone.
    fn shows(&self, slot: usize, number: u64) -> bool {
        self.slots.get(slot).is_some_and(|s| s.generation == number)
    }

    pub fn working(&self) -> usize {
        self.slots.iter().filter(|s| matches!(s.state, State::Working { .. })).count()
    }

    fn log(&mut self, slot: usize, what: impl Into<String>, result: &str, ok: bool) {
        self.log.push_front(LogLine { slot, what: what.into(), result: result.into(), ok });
        self.log.truncate(LOG_LIMIT);
    }

    fn fail(&mut self, slot: usize, reason: String) {
        self.failed += 1;
        console::error(trf!("Порт {}: {reason}", "Port {}: {reason}", slot + 1));
        self.log(slot, reason.clone(), tr!("Помилка", "Error"), false);
        self.slots[slot].state = State::Failed(reason);
        if self.sound {
            sound::play(Sound::Error);
        }
    }

    /// Tile index for a port; a new port gets the next number.
    fn slot_for(&mut self, port: &str) -> usize {
        let index = self.ports.iter().position(|p| p == port).unwrap_or_else(|| {
            self.ports.push(port.into());
            self.ports.len() - 1
        });
        while self.slots.len() <= index {
            self.slots.push(Slot::free());
        }
        index
    }
}

/// A storage device without a disk.
struct Silent {
    /// When we last tried to wake it (or first noticed it).
    since: Instant,
    seen: Instant,
    tries: u32,
}

/// What the loop remembers about ports between scans.
struct Watch {
    before: HashSet<String>,
    silent: HashMap<String, Silent>,
}

struct Job {
    settings: Settings,
    source: Source,
    session: Session,
    /// Ready images by stick size: it is mostly the same within a batch.
    images: Mutex<Vec<(u64, Arc<Blocks>)>>,
}

impl Job {
    fn image(&self, size: u64) -> io::Result<Arc<Blocks>> {
        let mut images = lock(&self.images);
        if let Some((_, image)) = images.iter().find(|(s, _)| *s == size) {
            return Ok(image.clone());
        }
        let started = Instant::now();
        let image = Arc::new(fat::build(size, &self.settings.label, &self.source)?);
        console::info(trf!(
            "Образ FAT32 для флешок {:.1} ГБ готовий за {:.1} с, писати {:.1} МБ", "FAT32 image for {:.1} GB sticks ready in {:.1} s, {:.1} MB to write",
            size as f64 / 1e9,
            started.elapsed().as_secs_f64(),
            disk::total(&image) as f64 / 1e6
        ));
        if images.len() >= 4 {
            images.remove(0);
        }
        images.push((size, image.clone()));
        Ok(image)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub struct Batch(Arc<Mutex<Shared>>);

impl Batch {
    pub fn new(ports: Vec<String>) -> Self {
        let slots = vec![Slot::free(); TILES.max(ports.len())];
        let bound = ports.len();
        if bound > 0 {
            console::good(trf!("Пам'ятаю прив'язані порти: {bound}. Прив'язувати знову не треба", "Assigned ports remembered: {bound}. No need to assign them again"));
        }
        Self(Arc::new(Mutex::new(Shared {
            phase: Phase::Idle,
            slots,
            ports,
            bound,
            log: VecDeque::new(),
            written: 0,
            matched: 0,
            fixed: 0,
            failed: 0,
            error: None,
            sound: true,
            counter: 0,
        })))
    }

    pub fn lock(&self) -> MutexGuard<'_, Shared> {
        lock(&self.0)
    }

    pub fn start(&self, settings: Settings) {
        {
            let mut s = self.lock();
            if s.phase != Phase::Idle {
                return;
            }
            s.phase = Phase::Preparing;
            s.error = None;
            s.log.clear();
            (s.written, s.matched, s.fixed, s.failed) = (0, 0, 0, 0);
            s.sound = settings.sound;
            s.slots.fill(Slot::free());
        }
        let batch = self.clone();
        thread::spawn(move || {
            let result = batch.run(settings);
            let mut s = batch.lock();
            match result {
                Ok(()) => console::info(trf!(
                    "Зупинено. Записано {}, збіглося {}, виправлено {}, помилок {}", "Stopped. Written {}, matched {}, fixed {}, errors {}",
                    s.written, s.matched, s.fixed, s.failed
                )),
                Err(e) => {
                    console::error(e.to_string());
                    s.error = Some(e.to_string());
                }
            }
            s.phase = Phase::Idle;
        });
    }

    /// No new sticks are taken, those already started are finished.
    pub fn stop(&self) {
        let mut s = self.lock();
        if matches!(s.phase, Phase::Running | Phase::Ports) {
            console::info(match s.phase {
                Phase::Ports => tr!("Прив'язку портів завершено", "Port assignment finished"),
                _ => tr!("Зупиняю: нові флешки не беру, розпочаті дописую", "Stopping: no new sticks, finishing the ones in progress"),
            });
            s.phase = Phase::Stopping;
        }
    }

    /// If the hub was moved to another socket, carries the numbers over to the same ports in it.
    pub fn follow_hub(&self, scan: &Scan) {
        let mut s = self.lock();
        if s.phase == Phase::Ports {
            return;
        }
        let bound = s.bound;
        if let Some(moved) = ports::moved(&s.ports[..bound], &scan.storage()) {
            // The same ports may already be in the list as unknown ones.
            let extra: Vec<_> = (bound..s.ports.len()).rev().filter(|&i| moved.contains(&s.ports[i])).collect();
            // Threads know tiles by index, so nothing shifts while sticks are being written.
            // Renaming a port without its tile would start a second write to the same stick.
            if !extra.is_empty() && s.working() > 0 {
                return;
            }
            for i in extra {
                let port = s.ports.remove(i);
                let slot = s.slots.remove(i);
                if let Some(own) = moved.iter().position(|p| *p == port) {
                    s.slots[own] = slot;
                }
            }
            s.ports[..bound].clone_from_slice(&moved);
            console::good(tr!("Хаб тепер в іншому гнізді: номери портів збережено", "The hub is in another socket now: port numbers kept"));
        }
    }

    /// Forgets the port numbers and assigns them in plugging order.
    pub fn learn_ports(&self) {
        let known;
        {
            let mut s = self.lock();
            if s.phase != Phase::Idle {
                return;
            }
            s.phase = Phase::Ports;
            s.error = None;
            s.slots = vec![Slot::free(); TILES];
            known = (std::mem::take(&mut s.ports), std::mem::take(&mut s.bound));
        }
        let batch = self.clone();
        thread::spawn(move || {
            let mut before: Option<HashSet<String>> = None;
            while batch.lock().phase == Phase::Ports {
                match platform::scan() {
                    Ok(scan) => {
                        // The device alone is enough: a card reader may have no card yet.
                        let now = scan.storage();
                        let old = before.get_or_insert_with(|| now.clone());
                        let mut s = batch.lock();
                        let mut new: Vec<_> = now.difference(old).filter(|p| !s.ports.contains(p)).collect();
                        new.sort();
                        for port in new {
                            let i = s.slot_for(port);
                            console::good(trf!("Порт {}: прив'язано {port}", "Port {}: assigned {port}", i + 1));
                            if s.sound {
                                sound::play(Sound::Done);
                            }
                        }
                        // The last tile invites the next one.
                        let shown = s.ports.len() + 1;
                        s.slots.resize_with(shown, Slot::free);
                        *old = now;
                    }
                    Err(e) => {
                        batch.lock().error = Some(e.to_string());
                        break;
                    }
                }
                thread::sleep(POLL);
            }
            let mut s = batch.lock();
            if s.ports.is_empty() {
                (s.ports, s.bound) = known; // nothing was plugged in: keep the previous binding
            } else {
                s.bound = s.ports.len();
            }
            let shown = s.ports.len().max(TILES);
            s.slots.resize_with(shown, Slot::free);
            s.phase = Phase::Idle;
        });
    }

    fn run(&self, settings: Settings) -> io::Result<()> {
        console::info(tr!("Читаю правильні файли", "Reading the correct files"));
        let source = source::load(&settings.sources, settings.contents_to_root)?;
        console::info(trf!("Прочитано файлів: {}, {:.1} МБ", "Files read: {}, {:.1} MB", source.files.len(), source.bytes() as f64 / 1e6));
        let session = Session::start()?;
        // Whatever was plugged in before the start is left alone until it is pulled out. This covers all
        // occupied ports, even if their disk cannot be read right now.
        // Must come after `start`: it waits for the password, and something may be plugged in meanwhile.
        let now = platform::scan()?;
        self.follow_hub(&now);
        let before = now.ports.difference(&now.empty).cloned().collect();
        let mut watch = Watch { before, silent: HashMap::new() };
        let job = Arc::new(Job { settings, source, session, images: Mutex::default() });
        self.lock().phase = Phase::Running;
        console::good(match job.settings.mode {
            Mode::Write => tr!("Готово до роботи: нові флешки буде стерто й записано", "Ready: new sticks will be erased and written"),
            Mode::Add => tr!("Готово до роботи: на нові флешки буде записано файли, решта на них лишиться", "Ready: files will be added to new sticks, everything else on them stays"),
            Mode::Fix => tr!("Готово до роботи: нові флешки буде порівняно й виправлено", "Ready: new sticks will be compared and fixed"),
        });

        loop {
            {
                let mut s = self.lock();
                if s.phase == Phase::Stopping && s.working() == 0 {
                    s.slots.iter_mut().filter(|x| matches!(x.state, State::Searching(_))).for_each(|x| *x = Slot::free());
                    return Ok(());
                }
            }
            let result = platform::scan();
            match result {
                Ok(scan) => {
                    self.lock().error = None;
                    self.update(&job, scan, &mut watch);
                }
                Err(e) => self.lock().error = Some(e.to_string()),
            }
            thread::sleep(POLL);
        }
    }

    fn update(&self, job: &Arc<Job>, scan: Scan, watch: &mut Watch) {
        self.follow_hub(&scan);
        // An empty card reader does not occupy the port: only the card in it matters.
        watch.before.retain(|p| scan.ports.contains(p) && !scan.empty.contains(p));
        let mut s = self.lock();

        for i in 0..s.slots.len() {
            let slot = &s.slots[i];
            let Some(port) = &slot.port else { continue };
            let present = scan.ports.contains(port);
            let working = matches!(slot.state, State::Working { .. });
            let opening = matches!(slot.state, State::Working { title: PREPARING, .. });
            let limit = if opening { OPENING } else { STALLED };
            if working && (!present || slot.touched.elapsed() > limit) {
                let reason = if present { tr!("Флешка не відповідає", "The stick does not respond") } else { tr!("Витягнуто зарано", "Removed too early") };
                s.slots[i].generation = 0; // further news from this thread is ignored
                s.fail(i, reason.into());
            } else if !present && !matches!(slot.state, State::Failed(_)) {
                s.slots[i] = Slot::free();
            }
            if !present {
                s.slots[i].port = None;
            } else if !working {
                let slot = &s.slots[i];
                let here = scan.drives.iter().any(|d| slot.port.as_ref() == Some(&d.port) && d.id == slot.drive);
                if !here && slot.port.as_ref().is_some_and(|p| !scan.silent.contains(p)) {
                    if matches!(slot.state, State::Skipped(_)) {
                        s.slots[i] = Slot::free();
                    } else {
                        s.slots[i].vacant = true; // the result stays visible until the next card
                    }
                }
            }
        }

        if s.phase != Phase::Running {
            return;
        }
        self.wake_silent(&mut s, job, &scan, watch);
        for drive in scan.drives {
            let i = s.slot_for(&drive.port);
            if s.slots[i].port.is_some() && !s.slots[i].vacant {
                continue; // this stick is already handled or in progress
            }
            let skip = if watch.before.contains(&drive.port) {
                Some(tr!("Вставлена до старту. Витягни і встав знову", "Plugged in before the start. Take it out and plug it in again").into())
            } else if drive.size > job.settings.max_gb.saturating_mul(1_100_000_000) {
                Some(trf!("Більша за {} ГБ", "Larger than {} GB", job.settings.max_gb))
            } else {
                None
            };
            s.counter += 1;
            let number = s.counter;
            s.slots[i] = Slot {
                state: State::Working { title: PREPARING, progress: 0.0, speed: None },
                size: drive.size,
                port: Some(drive.port.clone()),
                drive: drive.id.clone(),
                vacant: false,
                generation: number,
                touched: Instant::now(),
            };
            if let Some(reason) = skip {
                s.counter -= 1;
                console::info(trf!("Порт {}: {} не чіпаю. {reason}", "Port {}: leaving {} alone. {reason}", i + 1, drive.id));
                s.slots[i].state = State::Skipped(reason);
            } else if !drive.writable {
                s.fail(i, tr!("Захищена від запису", "Write-protected").into());
            } else if drive.sector != 512 {
                s.fail(i, tr!("Непідтримуваний розмір сектора", "Unsupported sector size").into());
            } else {
                let task = Task { batch: self.clone(), job: job.clone(), slot: i, number, drive };
                thread::spawn(move || task.run());
            }
        }
    }
}

impl Batch {
    /// The port has a stick but the system shows no disk: reconnect it in software.
    fn wake_silent(&self, s: &mut Shared, job: &Arc<Job>, scan: &Scan, watch: &mut Watch) {
        let now = Instant::now();
        for port in scan.silent.iter().filter(|p| !watch.before.contains(*p)) {
            let i = s.slot_for(port);
            if s.slots[i].port.is_some() {
                continue; // the stick is already handled and powered off, as it should be
            }
            let silent = watch.silent.entry(port.clone()).or_insert(Silent { since: now, seen: now, tries: 0 });
            silent.seen = now;
            if silent.since.elapsed() < SILENCE {
                continue;
            }
            silent.since = now;
            silent.tries += 1;
            if silent.tries > REVIVALS {
                s.slots[i] = Slot { port: Some(port.clone()), ..Slot::free() };
                s.fail(i, tr!("Диска не видно. Встав в інший порт або заміни флешку", "No disk found. Try another port or replace the stick").into());
                continue;
            }
            s.slots[i].state = State::Searching(silent.tries);
            console::info(trf!(
                "Порт {}: флешка є, а диска не видно. Перепідключаю, спроба {} з {REVIVALS}", "Port {}: a stick is there but its disk is not. Reconnecting, attempt {} of {REVIVALS}",
                i + 1,
                silent.tries
            ));
            let (job, port) = (job.clone(), port.clone());
            thread::spawn(move || {
                if let Err(e) = job.session.revive(&port) {
                    console::error(trf!("Порт {}: перепідключити не вдалося: {e}", "Port {}: reconnecting failed: {e}", i + 1));
                }
            });
        }
        // During a reset the device disappears briefly, so it is not forgotten at once.
        watch.silent.retain(|port, silent| {
            let awake = scan.drives.iter().any(|d| d.port == *port);
            let gone = silent.seen.elapsed() > SILENCE * 2;
            if gone && !awake {
                let i = s.slot_for(port);
                if matches!(s.slots[i].state, State::Searching(_)) {
                    s.slots[i] = Slot::free();
                }
            }
            !gone && !awake
        });
    }
}

/// English messages from the FAT32 library mean a damaged file system.
fn explain_damage(e: io::Error) -> io::Error {
    if fat::is_damage(&e) {
        console::error(format!("FAT32: {e}"));
        return io::Error::other(tr!("Файлова система пошкоджена. Обери «Стерти й записати»", "The file system is damaged. Choose “Erase and write”"));
    }
    e
}

struct Task {
    batch: Batch,
    job: Arc<Job>,
    slot: usize,
    number: u64,
    drive: Drive,
}

/// How fast the stick can be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grade {
    Slow,
    Medium,
    Fast,
}

impl Grade {
    /// A smaller write does not show the real speed: the stick's cache and pauses distort it.
    const MIN_BYTES: u64 = 40_000_000;

    fn of(mb_per_sec: f64, settings: &Settings) -> Self {
        if mb_per_sec < settings.slow_below as f64 {
            Grade::Slow
        } else if mb_per_sec < settings.fast_from as f64 {
            Grade::Medium
        } else {
            Grade::Fast
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Grade::Slow => tr!("Повільна", "Slow"),
            Grade::Medium => tr!("Середня", "Medium"),
            Grade::Fast => tr!("Швидка", "Fast"),
        }
    }
}

struct Finished {
    outcome: Outcome,
    ejected: bool,
    speed: Option<(Grade, f64)>,
}

enum Outcome {
    Written,
    Added { same: usize },
    Matched,
    Fixed(fat::Changes),
}

impl Task {
    fn run(self) {
        let started = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| self.process()))
            .unwrap_or_else(|_| Err(io::Error::other(tr!("Пошкоджена файлова система", "Damaged file system"))));
        // A card can be pulled while the reader stays in the port: then only a read error is visible.
        let result = result.map_err(|e| {
            let pulled = platform::scan().is_ok_and(|s| !s.drives.contains(&self.drive));
            if pulled {
                return io::Error::other(tr!("Витягнуто зарано", "Removed too early"));
            }
            // A failed stick is ejected too, if it is still the one in the port.
            if self.batch.lock().shows(self.slot, self.number) {
                self.eject(None);
            }
            e
        });
        let files = self.job.source.files.len();
        let mut s = self.batch.lock();
        if !s.shows(self.slot, self.number) {
            return; // the stick is already pulled out, and that has been reported
        }
        let quick = self.job.settings.quick;
        let Finished { outcome, ejected, speed } = match result {
            Ok(done) => done,
            Err(e) => return s.fail(self.slot, e.to_string()),
        };
        let (title, hint) = match outcome {
            Outcome::Written => {
                s.written += 1;
                s.log(self.slot, trf!("Записано файлів: {files}", "Files written: {files}"), tr!("Готово", "Done"), true);
                (tr!("Готово", "Done"), trf!("Файлів: {files}", "Files: {files}"))
            }
            Outcome::Added { same } => {
                s.written += 1;
                let new = files - same;
                if new > 0 {
                    s.log(self.slot, trf!("Записано файлів: {new}, вже були: {same}", "Files written: {new}, already there: {same}"), tr!("Готово", "Done"), true);
                    (tr!("Готово", "Done"), trf!("Записано: {new}, вже були: {same}", "Written: {new}, already there: {same}"))
                } else {
                    s.log(self.slot, trf!("Усі файли вже були на флешці: {same}", "All files were already on the stick: {same}"), tr!("Вже записано", "Up to date"), true);
                    (tr!("Вже записано", "Up to date"), trf!("Файлів: {same}", "Files: {same}"))
                }
            }
            Outcome::Matched => {
                s.matched += 1;
                s.log(self.slot, trf!("Перевірено{} файлів: {files}", "Files checked{}: {files}", if quick { tr!(" швидко", " quickly") } else { "" }), tr!("Збігається", "Matches"), true);
                (tr!("Збігається", "Matches"), if quick { tr!("Швидка перевірка", "Quick check").into() } else { trf!("Усі файли: {files}", "All files: {files}") })
            }
            Outcome::Fixed(changes) => {
                s.fixed += 1;
                for (list, result) in [
                    (&changes.replaced, tr!("Замінено", "Replaced")),
                    (&changes.added, tr!("Додано", "Added")),
                    (&changes.removed, tr!("Видалено", "Deleted")),
                ] {
                    for path in list {
                        console::info(trf!("Порт {}: {} «{path}»", "Port {}: {} “{path}”", self.slot + 1, result.to_lowercase()));
                        s.log(self.slot, path.clone(), result, true);
                    }
                }
                let how = if quick { tr!(". Швидка перевірка", ". Quick check") } else { "" };
                (tr!("Виправлено", "Fixed"), trf!("Файлів: {}{how}", "Files: {}{how}", changes.count()))
            }
        };
        if let Some((grade, speed)) = speed {
            let what = trf!("Швидкість запису {speed:.0} МБ/с", "Write speed {speed:.0} MB/s");
            console::info(trf!("Порт {}: флешка {}, {speed:.0} МБ/с", "Port {}: the stick is {}, {speed:.0} MB/s", self.slot + 1, grade.name().to_lowercase()));
            s.log(self.slot, what, grade.name(), grade != Grade::Slow);
        }
        console::good(trf!("Порт {}: {title} за {:.1} с", "Port {}: {title} in {:.1} s", self.slot + 1, started.elapsed().as_secs_f64()));
        let ejected = ejected.then(Instant::now);
        s.slots[self.slot].state = State::Done { title, hint, ejected, speed };
        if s.sound {
            sound::play(Sound::Done);
        }
    }

    fn process(&self) -> io::Result<Finished> {
        let settings = &self.job.settings;
        let mut speed = None;
        self.say(trf!("відкриваю {}", "opening {}", self.drive.id));
        let mut dev = self.job.session.open(&self.drive)?;
        let outcome = match settings.mode {
            Mode::Write => {
                let image = self.job.image(self.drive.size)?;
                speed = self.store_checked(&mut *dev, &image, 0.0)?;
                Outcome::Written
            }
            Mode::Add => {
                self.say(tr!("дивлюся, що вже є на флешці", "checking what is already on the stick"));
                let report = self.reporter(tr!("Порівнюю", "Comparing"), self.job.source.bytes(), 0.0..0.3, false);
                let (changes, blocks) =
                    fat::add(&mut *dev, self.drive.size, &self.job.source, settings.quick, report).map_err(explain_damage)?;
                self.say(trf!("вже записано файлів: {}", "files already there: {}", changes.same));
                if !blocks.is_empty() {
                    speed = self.store_checked(&mut *dev, &blocks, 0.3)?;
                }
                Outcome::Added { same: changes.same }
            }
            Mode::Fix => {
                let files = self.job.source.files.len();
                let how = if settings.quick { tr!("швидко порівнюю", "quickly comparing") } else { tr!("порівнюю", "comparing") };
                self.say(trf!("{how} файлів: {files}", "{how} files: {files}"));
                let report = self.reporter(tr!("Порівнюю", "Comparing"), self.job.source.bytes(), 0.0..0.6, false);
                let started = Instant::now();
                let (changes, blocks) =
                    fat::compare(&mut *dev, self.drive.size, &self.job.source, settings.delete_extra, settings.quick, report)
                    .map_err(explain_damage)?;
                self.say(trf!("порівняно за {:.1} с", "compared in {:.1} s", started.elapsed().as_secs_f64()));
                if !blocks.is_empty() {
                    speed = self.store(&mut *dev, tr!("Виправляю", "Fixing"), &blocks, 0.6..0.85)?;
                    self.check(&mut *dev, &blocks, 0.85..1.0)?;
                }
                if changes.count() == 0 { Outcome::Matched } else { Outcome::Fixed(changes) }
            }
        };
        Ok(Finished { outcome, ejected: self.eject(Some(dev)), speed })
    }

    /// Ejects the stick from the system; `false` if that failed.
    fn eject(&self, dev: Option<Box<dyn disk::Device>>) -> bool {
        self.say(tr!("виймаю із системи", "ejecting"));
        match self.job.session.eject(&self.drive, dev) {
            Ok(()) => {
                self.say(tr!("вийнято із системи, можна витягувати", "ejected, safe to remove"));
                true
            }
            Err(e) => {
                console::error(trf!("Порт {}: не вдалося вийняти із системи: {e}", "Port {}: could not eject: {e}", self.slot + 1));
                false
            }
        }
    }

    /// Writes and, if the settings ask for it, verifies. Progress goes from `from` to 1.
    fn store_checked(&self, dev: &mut dyn disk::Device, blocks: &Blocks, from: f32) -> io::Result<Option<(Grade, f64)>> {
        let verify = self.number.is_multiple_of(self.job.settings.verify_every); // always false for 0
        let written = if verify { 0.7 } else { 1.0 };
        let speed = self.store(dev, tr!("Записую", "Writing"), blocks, from..written)?;
        if verify {
            self.check(dev, blocks, written..1.0)?;
        }
        Ok(speed)
    }

    fn store(
        &self,
        dev: &mut dyn disk::Device,
        title: &'static str,
        blocks: &Blocks,
        part: Range<f32>,
    ) -> io::Result<Option<(Grade, f64)>> {
        let total = disk::total(blocks);
        self.say(trf!("{} {:.1} МБ", "{} {:.1} MB", title.to_lowercase(), total as f64 / 1e6));
        let started = Instant::now();
        disk::write(dev, blocks, self.reporter(title, total, part, true))?;
        let secs = started.elapsed().as_secs_f64();
        let speed = total as f64 / 1e6 / secs.max(0.001);
        self.say(trf!("записано за {secs:.1} с, {speed:.1} МБ/с", "written in {secs:.1} s, {speed:.1} MB/s"));
        Ok((total >= Grade::MIN_BYTES).then(|| (Grade::of(speed, &self.job.settings), speed)))
    }

    fn check(&self, dev: &mut dyn disk::Device, blocks: &Blocks, part: Range<f32>) -> io::Result<()> {
        self.say(tr!("перевіряю записане", "verifying what was written"));
        if disk::verify(dev, blocks, self.reporter(tr!("Перевіряю", "Verifying"), disk::total(blocks), part, true))? {
            Ok(())
        } else {
            Err(io::Error::other(tr!("Дані не збігаються", "The data does not match")))
        }
    }

    fn say(&self, text: impl std::fmt::Display) {
        console::info(trf!("Порт {}: {text}", "Port {}: {text}", self.slot + 1));
    }

    fn reporter(&self, title: &'static str, total: u64, part: Range<f32>, bytes: bool) -> impl FnMut(u64) + '_ {
        let started = Instant::now();
        let report = move |done: u64| {
            let mut s = self.batch.lock();
            if s.shows(self.slot, self.number) {
                let slot = &mut s.slots[self.slot];
                let secs = started.elapsed().as_secs_f64();
                let speed = (bytes && secs > 0.2).then(|| done as f64 / secs);
                let progress = part.start + (part.end - part.start) * (done as f32 / total.max(1) as f32);
                slot.state = State::Working { title, progress, speed };
                slot.touched = Instant::now();
            }
        };
        report(0);
        report
    }
}
