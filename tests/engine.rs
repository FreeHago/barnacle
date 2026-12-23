//! Engine tests on image files. The result is checked by third-party programs
//! fsck.vfat and mtools, so the tests are meant for the container from tests/Dockerfile.
#![cfg(target_os = "linux")]
use barnacle::batch::{Batch, Grade, Mode, Phase, Settings, State};
use barnacle::disk::{self, Device};
use barnacle::fat;
use barnacle::source::{self, Source, SourceFile};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Disk(File, u64); // the second number: how many bytes were read

impl Device for Disk {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert!(offset.is_multiple_of(512) && buf.len().is_multiple_of(512));
        self.1 += buf.len() as u64;
        self.0.read_exact_at(buf, offset)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        assert!(offset.is_multiple_of(512) && buf.len().is_multiple_of(512));
        self.0.write_all_at(buf, offset)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("barnacle-{name}"));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn disk(path: &Path, size: u64) -> Disk {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).unwrap();
    file.set_len(size).unwrap();
    Disk(file, 0)
}

fn bytes(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// A folder with Ukrainian names, nesting and Mac service files.
fn sample(root: &Path) -> Source {
    fs::create_dir_all(root.join("Каталог/Ціни")).unwrap();
    fs::create_dir_all(root.join("Порожня")).unwrap();
    fs::create_dir_all(root.join(".fseventsd")).unwrap();
    fs::write(root.join("Каталог/Ціни/прайс їжі.xlsx"), bytes(70_001, 1)).unwrap();
    fs::write(root.join("Каталог/dovga nazva failu, yaka ne vlizaye v 8.3.txt"), b"abc").unwrap();
    // Cyrillic "й" stored as two characters, the way macOS does it
    fs::write(root.join("Чаи\u{306}.bin"), bytes(3_000_000, 2)).unwrap();
    fs::write(root.join("порожній.txt"), b"").unwrap();
    for junk in [".DS_Store", "._Чай.bin", "Каталог/.DS_Store", ".fseventsd/x"] {
        fs::write(root.join(junk), b"junk").unwrap();
    }
    source::load(&[root.into()], true).unwrap()
}

fn run(cmd: &str, args: &[&str]) -> String {
    let out = Command::new(cmd).args(args).env("MTOOLS_SKIP_CHECK", "0").env("LC_ALL", "C.UTF-8").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{cmd} {args:?}\n{text}");
    text
}

/// Third-party check: the FAT32 structure and the content of all files.
fn check(image: &Path, source: &Source, work: &Path) {
    let image = image.to_str().unwrap();
    let part = work.join("part.fat");
    let len = fs::metadata(image).unwrap().len();
    run("dd", &[&format!("if={image}"), &format!("of={}", part.display()), "bs=1M", "skip=1",
        &format!("count={}", len - 2 * 1024 * 1024), "iflag=count_bytes", "conv=sparse"]);
    run("fsck.vfat", &["-n", part.to_str().unwrap()]);
    let out = work.join("out");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    run("mcopy", &["-s", "-i", part.to_str().unwrap(), "::*", out.to_str().unwrap()]);
    let back = source::load(&[out], true).unwrap();
    let list = |s: &Source| {
        let mut v: Vec<_> = s.files.iter().map(|f| (f.path.clone(), f.data.clone())).collect();
        v.sort();
        v
    };
    let (a, b) = (list(source), list(&back));
    assert_eq!(a.iter().map(|x| &x.0).collect::<Vec<_>>(), b.iter().map(|x| &x.0).collect::<Vec<_>>());
    assert!(a == b, "вміст відрізняється");
}

const GB: u64 = 1024 * 1024 * 1024;

#[test]
fn writes_valid_fat32_over_garbage() {
    let work = dir("write");
    let source = sample(&work.join("src"));
    assert_eq!(source.files.len(), 4, "службові файли мали бути пропущені");
    assert!(source.files.iter().any(|f| f.path == "Чай.bin"));
    for size in [GB, 4 * GB, 16 * GB + 512 * 7] {
        let path = work.join("a.img");
        let _ = fs::remove_file(&path);
        let mut dev = disk(&path, size);
        // Garbage where the FAT tables and the data will be.
        for mb in (0..64).chain([size / 1024 / 1024 - 1]) {
            dev.0.write_all_at(&vec![0xFF; 1024 * 1024], mb * 1024 * 1024).unwrap();
        }
        let image = fat::build(size, "Мій KATALOG", &source).unwrap();
        disk::write(&mut dev, &image, |_| {}).unwrap();
        assert!(disk::verify(&mut dev, &image, |_| {}).unwrap());
        check(&path, &source, &work);
        assert!(run("sfdisk", &["-d", path.to_str().unwrap()]).contains("type=c"));
    }
}

#[test]
fn verify_catches_one_wrong_byte() {
    let work = dir("verify");
    let source = sample(&work.join("src"));
    let mut dev = disk(&work.join("a.img"), GB);
    let image = fat::build(GB, "X", &source).unwrap();
    disk::write(&mut dev, &image, |_| {}).unwrap();
    let at = *image.keys().nth(image.len() / 2).unwrap() + 77;
    let mut byte = [0];
    dev.0.read_exact_at(&mut byte, at).unwrap();
    dev.0.write_all_at(&[byte[0] ^ 1], at).unwrap();
    assert!(!disk::verify(&mut dev, &image, |_| {}).unwrap());
}

#[test]
fn compare_fixes_only_what_differs() {
    let work = dir("fix");
    let good = sample(&work.join("src"));
    let path = work.join("a.img");
    let mut dev = disk(&path, GB);
    disk::write(&mut dev, &fat::build(GB, "X", &good).unwrap(), |_| {}).unwrap();

    // A correct stick: not a single write.
    let (changes, blocks) = fat::compare(&mut dev, GB, &good, true, false, |_| {}).unwrap();
    assert_eq!((changes.count(), blocks.len()), (0, 0));

    // Damage it with a third-party program: other content, a missing file, an extra one, a service one.
    let at = format!("{}@@1M", path.display());
    let other = work.join("other");
    let mut wrong = good.files.iter().find(|f| f.path == "Чай.bin").unwrap().data.to_vec();
    wrong[2_000_000] ^= 1; // the same size, one byte differs
    fs::write(&other, wrong).unwrap();
    let other = other.to_str().unwrap();
    run("mcopy", &["-o", "-i", &at, other, "::Чай.bin"]);
    run("mdel", &["-i", &at, "::Каталог/Ціни/прайс їжі.xlsx"]);
    run("mcopy", &["-i", &at, other, "::зайве.bin"]);
    run("mcopy", &["-i", &at, other, "::._сміття"]);

    let (changes, blocks) = fat::compare(&mut dev, GB, &good, false, false, |_| {}).unwrap();
    assert_eq!(changes.replaced, ["Чай.bin"]);
    assert_eq!(changes.added, ["Каталог/Ціни/прайс їжі.xlsx"]);
    assert!(changes.removed.is_empty());
    disk::write(&mut dev, &blocks, |_| {}).unwrap();
    let listing = run("mdir", &["-a", "-b", "-i", &at, "::"]);
    assert!(listing.contains("зайве.bin") && !listing.contains("._"), "{listing}");

    let (changes, blocks) = fat::compare(&mut dev, GB, &good, true, false, |_| {}).unwrap();
    assert_eq!((changes.count(), &changes.removed[..]), (1, &["зайве.bin".to_string()][..]));
    disk::write(&mut dev, &blocks, |_| {}).unwrap();
    check(&path, &good, &work);
    assert_eq!(fat::compare(&mut dev, GB, &good, true, false, |_| {}).unwrap().1.len(), 0);
}

#[test]
fn compare_works_on_foreign_sticks_and_rejects_others() {
    let work = dir("foreign");
    let good = sample(&work.join("src"));
    let path = work.join("a.img");
    let mut dev = disk(&path, GB);
    assert!(fat::compare(&mut dev, GB, &good, false, false, |_| {}).is_err(), "не FAT32");

    run("mkfs.vfat", &["-F", "32", path.to_str().unwrap()]); // unpartitioned
    let (changes, blocks) = fat::compare(&mut dev, GB, &good, false, false, |_| {}).unwrap();
    assert_eq!(changes.count(), 5);
    disk::write(&mut dev, &blocks, |_| {}).unwrap();
    run("fsck.vfat", &["-n", path.to_str().unwrap()]);
    assert_eq!(fat::compare(&mut dev, GB, &good, false, false, |_| {}).unwrap().0.count(), 0);
}

#[test]
fn refuses_what_does_not_fit() {
    let source = Source {
        dirs: vec![],
        files: vec![source::SourceFile { path: "a".into(), data: vec![1; 330 * 1024 * 1024].into() }],
    };
    let e = fat::build(320 * 1024 * 1024, "X", &source).unwrap_err();
    assert_eq!(e.to_string(), "Не вистачає місця");
}

#[test]
fn many_small_files() {
    let work = dir("many");
    let src = work.join("src");
    for i in 0..3000 {
        let d = src.join(format!("Папка {}", i % 7));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(format!("Довга назва документа номер {i}.txt")), bytes(i * 5, i as u64)).unwrap();
    }
    let source = source::load(&[src], true).unwrap();
    let started = Instant::now();
    let image = fat::build(16 * GB, "X", &source).unwrap();
    println!("3000 файлів: образ за {:?}, {} МБ", started.elapsed(), disk::total(&image) >> 20);
    let path = work.join("a.img");
    let mut dev = disk(&path, 16 * GB);
    disk::write(&mut dev, &image, |_| {}).unwrap();
    check(&path, &source, &work);
    let started = Instant::now();
    assert_eq!(fat::compare(&mut dev, 16 * GB, &source, true, false, |_| {}).unwrap().0.count(), 0);
    println!("3000 файлів: порівняння за {:?}", started.elapsed());
}

static SIM: Mutex<()> = Mutex::new(());

fn wait(batch: &Batch, what: &str, mut ok: impl FnMut(&barnacle::batch::Shared) -> bool) {
    let started = Instant::now();
    while !ok(&batch.lock()) {
        assert!(started.elapsed() < Duration::from_secs(60), "не дочекались: {what}; {:?}", batch.lock().slots);
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn state(s: &barnacle::batch::Shared, port: &str) -> State {
    s.ports.iter().position(|p| p == port).map_or(State::Free, |i| s.slots[i].state.clone())
}

/// The whole conveyor: plugging in, writing, defects, early removal, retry, stopping.
#[test]
fn whole_batch() {
    let _one = SIM.lock();
    let work = dir("batch");
    let good = sample(&work.join("src"));
    let ports = work.join("ports");
    fs::create_dir_all(&ports).unwrap();
    // SAFETY: other tests do not read this variable.
    unsafe { std::env::set_var("BARNACLE_SIM", &ports) };
    let plug = |name: &str, size: u64| {
        // first next to it, then a rename: the port sees the whole stick at once
        let tmp = work.join("plug");
        disk(&tmp, size);
        fs::rename(tmp, ports.join(format!("{name}.img"))).unwrap();
    };
    let pull = |name: &str| fs::remove_file(ports.join(format!("{name}.img"))).unwrap();

    plug("old", GB);
    plug("unread", 0);
    let batch = Batch::new(vec![]);
    let settings = Settings { sound: false, sources: vec![work.join("src")], ..Settings::default() };
    batch.start(settings.clone());
    wait(&batch, "пропуск старої", |s| matches!(state(s, "old"), State::Skipped(_)));

    disk(&ports.join("unread.img"), GB); // became readable only after the start
    wait(&batch, "unread", |s| matches!(state(s, "unread"), State::Skipped(_)));
    plug("a", GB);
    plug("b", 2 * GB);
    plug("bad", GB);
    plug("huge", 64 * GB);
    wait(&batch, "a", |s| matches!(state(s, "a"), State::Done { .. }));
    wait(&batch, "b", |s| matches!(state(s, "b"), State::Done { .. }));
    wait(&batch, "bad", |s| state(s, "bad") == State::Failed("Дані не збігаються".into()));
    wait(&batch, "huge", |s| matches!(state(s, "huge"), State::Skipped(_)));
    check(&ports.join("a.img"), &good, &work);
    check(&ports.join("b.img"), &good, &work);
    for untouched in ["old", "huge", "unread"] {
        let mut head = vec![1; 1024];
        File::open(ports.join(format!("{untouched}.img"))).unwrap().read_exact_at(&mut head, 0).unwrap();
        assert!(head.iter().all(|b| *b == 0), "{untouched} не можна було чіпати");
    }

    // There is a device but no disk: one stick can be woken, the other cannot.
    plug("sleepy", 0);
    plug("dead", 0);
    wait(&batch, "пробуємо розбудити", |s| matches!(state(s, "dead"), State::Searching(1)));
    wait(&batch, "sleepy", |s| matches!(state(s, "sleepy"), State::Done { .. }));
    check(&ports.join("sleepy.img"), &good, &work);
    wait(&batch, "dead", |s| matches!(state(s, "dead"), State::Failed(_)));
    pull("sleepy");
    pull("dead");

    // A new stick in the same port gets the same number.
    pull("a");
    wait(&batch, "порт вільний", |s| state(s, "a") == State::Free);
    plug("a", GB);
    wait(&batch, "a вдруге", |s| s.written == 4);
    // The old one is handled now that it was replugged.
    pull("old");
    wait(&batch, "old вільний", |s| state(s, "old") == State::Free);
    plug("old", GB);
    wait(&batch, "old", |s| matches!(state(s, "old"), State::Done { .. }));

    plug("slow1", GB);
    wait(&batch, "slow1 пише", |s| matches!(state(s, "slow1"), State::Working { title: "Записую", .. }));
    pull("slow1");
    wait(&batch, "зарано", |s| state(s, "slow1") == State::Failed("Витягнуто зарано".into()));

    // Stopping waits until the started stick is finished.
    plug("slow2", GB);
    wait(&batch, "slow2 пише", |s| matches!(state(s, "slow2"), State::Working { title: "Записую", .. }));
    batch.stop();
    wait(&batch, "зупинка", |s| s.phase == Phase::Idle);
    // Too little data, so the speed is not graded.
    assert!(matches!(state(&batch.lock(), "slow2"), State::Done { speed: None, .. }));
    check(&ports.join("slow2.img"), &good, &work);
    let counts = { let s = batch.lock(); (s.written, s.failed) };
    assert_eq!(counts, (6, 3));

    // Comparing: "a" is correct, "b" is damaged.
    let (a, b) = (ports.join("a.img"), ports.join("b.img"));
    let (a2, b2) = (work.join("a2"), work.join("b2"));
    fs::rename(&a, &a2).unwrap();
    fs::rename(&b, &b2).unwrap();
    run("mdel", &["-i", &format!("{}@@1M", b2.display()), "::Чай.bin"]);
    batch.start(Settings { mode: Mode::Fix, ..settings.clone() });
    wait(&batch, "старт", |s| s.phase == Phase::Running);
    fs::rename(&a2, &a).unwrap();
    fs::rename(&b2, &b).unwrap();
    wait(&batch, "a збігається", |s| matches!(state(s, "a"), State::Done { title: "Збігається", .. }));
    wait(&batch, "b виправлено", |s| matches!(state(s, "b"), State::Done { title: "Виправлено", .. }));
    check(&b, &good, &work);
    batch.stop();
    wait(&batch, "кінець", |s| s.phase == Phase::Idle);

    // Plain writing: a file missing from the stick comes back, a foreign one stays.
    fs::rename(&b, &b2).unwrap();
    let part = format!("{}@@1M", b2.display());
    run("mdel", &["-i", &part, "::Чай.bin"]);
    run("mcopy", &["-i", &part, "/etc/hostname", "::чужий.txt"]);
    batch.start(Settings { mode: Mode::Add, ..settings });
    wait(&batch, "старт", |s| s.phase == Phase::Running);
    fs::rename(&b2, &b).unwrap();
    wait(&batch, "b записано", |s| matches!(state(s, "b"), State::Done { title: "Готово", .. }));
    let part = format!("{}@@1M", b.display());
    run("mdir", &["-i", &part, "::чужий.txt"]);
    run("mdel", &["-i", &part, "::чужий.txt"]);
    check(&b, &good, &work);
    // The same stick again: all files are already there.
    fs::rename(&b, &b2).unwrap();
    wait(&batch, "порт b вільний", |s| state(s, "b") == State::Free);
    fs::rename(&b2, &b).unwrap();
    wait(&batch, "b вже записано", |s| matches!(state(s, "b"), State::Done { title: "Вже записано", speed: None, .. }));
    batch.stop();
    wait(&batch, "кінець", |s| s.phase == Phase::Idle);
}

#[test]
fn adding_keeps_other_files_and_overwrites_same_names() {
    let work = dir("add");
    let file = |path: &str, data: Vec<u8>| SourceFile { path: path.into(), data: data.into() };
    let old = Source {
        dirs: vec!["Фото".into()],
        files: vec![
            file("Фото/моє.jpg", bytes(700_000, 1)),
            file("Фото/спільне.jpg", bytes(900_000, 2)),
            file("ПРАЙС.txt", bytes(50_000, 3)),
            file(".DS_Store", b"junk".to_vec()),
        ],
    };
    let new = Source {
        dirs: vec!["Фото".into(), "Нова".into()],
        files: vec![
            file("Фото/спільне.jpg", bytes(1_200_000, 4)),
            file("прайс.txt", bytes(10, 5)),
            file("Нова/ще.bin", bytes(2_000_000, 6)),
        ],
    };
    let path = work.join("a.img");
    let mut dev = disk(&path, GB);
    disk::write(&mut dev, &fat::build(GB, "X", &old).unwrap(), |_| {}).unwrap();
    // The second time everything is already there, so nothing is written.
    for same in [0, 3] {
        let (changes, blocks) = fat::add(&mut dev, GB, &new, false, |_| {}).unwrap();
        assert_eq!(changes.same, same);
        assert_eq!(blocks.is_empty(), same == 3);
        disk::write(&mut dev, &blocks, |_| {}).unwrap();
        assert!(disk::verify(&mut dev, &blocks, |_| {}).unwrap());
        let mut all = vec![file("Фото/моє.jpg", bytes(700_000, 1))];
        all.extend(new.files.iter().map(|f| file(&f.path, f.data.to_vec())));
        check(&path, &Source { dirs: vec![], files: all }, &work);
    }
    let listing = run("mdir", &["-a", "-b", "-i", &format!("{}@@1M", path.display()), "::"]);
    assert!(!listing.contains(".DS_Store"), "{listing}");

    // One byte changed, same size: only that file is written.
    let mut edited = bytes(2_000_000, 6);
    edited[1_000_001] ^= 1;
    let edited = Source {
        dirs: new.dirs.clone(),
        files: vec![file("Фото/спільне.jpg", bytes(1_200_000, 4)), file("Нова/ще.bin", edited)],
    };
    let (changes, blocks) = fat::add(&mut dev, GB, &edited, false, |_| {}).unwrap();
    assert_eq!((changes.same, changes.replaced), (1, vec!["Нова/ще.bin".to_owned()]));
    assert!(disk::total(&blocks) < 2_300_000, "зайвий запис: {}", disk::total(&blocks));

    // A folder in place of a file is not cleared: the files in it were promised to stay.
    let clash = Source { dirs: vec![], files: vec![file("Фото", b"x".to_vec())] };
    assert!(fat::add(&mut dev, GB, &clash, false, |_| {}).unwrap_err().to_string().contains("вже є папка"));
    let clash = Source { dirs: vec!["прайс.txt".into()], files: vec![file("прайс.txt/a", b"x".to_vec())] };
    assert!(fat::add(&mut dev, GB, &clash, false, |_| {}).unwrap_err().to_string().contains("вже є файл"));

    // An unformatted stick is refused, not erased.
    let mut empty = disk(&work.join("b.img"), GB);
    assert!(fat::add(&mut empty, GB, &new, false, |_| {}).unwrap_err().to_string().contains("FAT32"));
}

/// What daily work needs: 50 MB, 20 files, a 16 GB stick.
#[test]
fn typical_load_timing() {
    let work = dir("typical");
    let files = (0..20)
        .map(|i| source::SourceFile { path: format!("файл {i}.bin"), data: bytes(2_500_000, i).into() })
        .collect();
    let source = Source { dirs: vec![], files };
    let started = Instant::now();
    let image = fat::build(16 * GB, "X", &source).unwrap();
    println!("50 МБ: образ за {:?}, на флешку піде {:.1} МБ", started.elapsed(), disk::total(&image) as f64 / 1e6);
    assert!(disk::total(&image) < 60_000_000, "забагато зайвих даних");
    let mut dev = disk(&work.join("a.img"), 16 * GB);
    disk::write(&mut dev, &image, |_| {}).unwrap();
    let started = Instant::now();
    assert_eq!(fat::compare(&mut dev, 16 * GB, &source, true, false, |_| {}).unwrap().1.len(), 0);
    println!("50 МБ: порівняння за {:?}", started.elapsed());
}

#[test]
fn replacing_does_not_read_what_it_overwrites() {
    let work = dir("replace");
    let make = |seed: u64| Source {
        dirs: vec!["п".into()],
        files: (0..40)
            .map(|i| source::SourceFile {
                path: format!("п/файл {i}.bin"),
                data: bytes(2_000_000 + i as usize * 777, seed + i).into(),
            })
            .collect(),
    };
    let (old, good) = (make(100), make(500));
    let path = work.join("a.img");
    let mut dev = disk(&path, 4 * GB);
    disk::write(&mut dev, &fat::build(4 * GB, "X", &old).unwrap(), |_| {}).unwrap();

    dev.1 = 0;
    let (changes, blocks) = fat::compare(&mut dev, 4 * GB, &good, true, false, |_| {}).unwrap();
    println!("заміна 80 МБ: прочитано {:.1} МБ", dev.1 as f64 / 1e6);
    assert_eq!(changes.count(), 40);
    assert!(dev.1 < 25_000_000, "зайве читання: {}", dev.1);
    let copied: usize =
        blocks.values().map(|b| if let disk::Data::Own(b) = b { b.len() } else { 0 }).sum();
    assert!(copied < 15_000_000, "зайві копії в пам'яті: {copied}");
    disk::write(&mut dev, &blocks, |_| {}).unwrap();
    assert!(disk::verify(&mut dev, &blocks, |_| {}).unwrap());
    check(&path, &good, &work);
    assert!(fat::compare(&mut dev, 4 * GB, &good, true, false, |_| {}).unwrap().1.is_empty());
}

#[test]
fn quick_compare_reads_little_and_finds_wrong_versions() {
    let work = dir("quick");
    let make = |changed: Option<(usize, usize)>| Source {
        dirs: vec![],
        files: (0..10)
            .map(|i| {
                let mut data = bytes(8_000_000, 900 + i as u64);
                if let Some((file, at)) = changed && file == i {
                    data[at] ^= 1;
                }
                source::SourceFile { path: format!("файл {i}.bin"), data: data.into() }
            })
            .collect(),
    };
    let good = make(None);
    let path = work.join("a.img");
    let mut dev = disk(&path, GB);
    disk::write(&mut dev, &fat::build(GB, "X", &good).unwrap(), |_| {}).unwrap();

    dev.1 = 0;
    let (changes, blocks) = fat::compare(&mut dev, GB, &good, true, true, |_| {}).unwrap();
    println!("швидке порівняння 80 МБ: прочитано {:.1} МБ", dev.1 as f64 / 1e6);
    assert!(changes.count() == 0 && blocks.is_empty());
    assert!(dev.1 < 10_000_000, "зайве читання: {}", dev.1);

    // The start, middle and end are checked.
    for at in [0, 4_000_000, 7_999_999] {
        let (changes, _) = fat::compare(&mut dev, GB, &make(Some((3, at))), true, true, |_| {}).unwrap();
        assert_eq!(changes.replaced, ["файл 3.bin"]);
    }
    // The rest is not, only a full compare sees it.
    let hidden = make(Some((3, 2_000_000)));
    assert_eq!(fat::compare(&mut dev, GB, &hidden, true, true, |_| {}).unwrap().0.count(), 0);
    assert_eq!(fat::compare(&mut dev, GB, &hidden, true, false, |_| {}).unwrap().0.count(), 1);
}

#[test]
fn card_reader_stays_plugged_while_cards_change() {
    let work = dir("reader");
    let ports = work.join("ports");
    fs::create_dir_all(&ports).unwrap();
    let good = sample(&work.join("src"));
    let _one = SIM.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: SIM keeps two tests from changing this variable at the same time.
    unsafe { std::env::set_var("BARNACLE_SIM", &ports) };
    let insert = |name: &str| {
        let tmp = work.join("card");
        disk(&tmp, GB);
        fs::rename(tmp, ports.join(format!("{name}.img"))).unwrap();
    };
    let empty = |name: &str| {
        File::create(work.join("none")).unwrap();
        fs::rename(work.join("none"), ports.join(format!("{name}.img"))).unwrap();
    };

    empty("reader1");
    insert("reader2"); // the card is in the reader before the start
    let batch = Batch::new(vec![]);
    batch.start(Settings { sound: false, sources: vec![work.join("src")], ..Settings::default() });
    wait(&batch, "стара картка", |s| matches!(state(s, "reader2"), State::Skipped(_)));
    empty("reader3");
    std::thread::sleep(Duration::from_secs(8)); // longer than the wait for a silent stick
    for name in ["reader1", "reader3"] {
        assert_eq!(state(&batch.lock(), name), State::Free, "порожній {name} не флешка");
    }

    // Two cards in a row, the reader is not pulled out.
    for n in 1..=2 {
        insert("reader1");
        wait(&batch, "картку записано", |s| s.written == n && matches!(state(s, "reader1"), State::Done { .. }));
        check(&ports.join("reader1.card"), &good, &work);
        std::thread::sleep(Duration::from_secs(2));
        assert!(matches!(state(&batch.lock(), "reader1"), State::Done { .. }), "результат лишається видимим");
        assert_eq!(batch.lock().written, n, "порожній рідер не запускає запис");
    }
    // The old card was replaced with a new one.
    empty("reader2");
    wait(&batch, "рідер звільнився", |s| state(s, "reader2") == State::Free);
    insert("reader2");
    wait(&batch, "нова картка", |s| matches!(state(s, "reader2"), State::Done { .. }));
    let counts = { let s = batch.lock(); (s.written, s.failed) };
    assert_eq!(counts, (3, 0));
    // A failed card is ejected too, and the next one is taken without replugging the reader.
    insert("reader-bad");
    wait(&batch, "помилка", |s| matches!(state(s, "reader-bad"), State::Failed(_)));
    assert_eq!(fs::metadata(ports.join("reader-bad.img")).unwrap().len(), 0);
    std::thread::sleep(Duration::from_secs(2));
    insert("reader-bad");
    wait(&batch, "друга помилка", |s| s.failed == 2);
    batch.stop();
    wait(&batch, "кінець", |s| s.phase == Phase::Idle);
}

#[test]
fn ports_are_bound_in_the_order_readers_are_plugged() {
    let work = dir("bind");
    let ports = work.join("ports");
    fs::create_dir_all(&ports).unwrap();
    let _one = SIM.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: SIM keeps two tests from changing this variable at the same time.
    unsafe { std::env::set_var("BARNACLE_SIM", &ports) };
    let plug = |name: &str| drop(File::create(ports.join(format!("{name}.img"))).unwrap());

    plug("reader-z"); // plugged in earlier: gets a number only when replugged
    let batch = Batch::new(vec![]);
    assert_eq!(batch.lock().slots.len(), 1);
    batch.learn_ports();
    std::thread::sleep(Duration::from_secs(2));
    let order = ["reader-c", "reader-a", "reader-f", "reader-b", "reader-e", "reader-d"];
    for (i, name) in order.iter().enumerate() {
        plug(name);
        wait(&batch, "прив'язано", |s| s.ports.len() == i + 1 && s.slots.len() == i + 2);
    }
    fs::remove_file(ports.join("reader-a.img")).unwrap(); // replugging does not change the number
    std::thread::sleep(Duration::from_secs(2));
    plug("reader-a");
    std::thread::sleep(Duration::from_secs(2));
    batch.stop();
    wait(&batch, "кінець", |s| s.phase == Phase::Idle);
    let s = batch.lock();
    assert_eq!(s.ports, order);
    assert_eq!(s.slots.len(), 6);
    drop(s);

    // Started binding again and changed our mind: nothing is lost.
    batch.learn_ports();
    batch.stop();
    wait(&batch, "кінець", |s| s.phase == Phase::Idle);
    assert_eq!(batch.lock().saved_ports(), order);

    // The hub was moved to another socket: the numbers stay, an unrelated socket does not get into the list.
    for file in fs::read_dir(&ports).unwrap() {
        fs::remove_file(file.unwrap().path()).unwrap();
    }
    let batch = Batch::new(["A#1#3", "A#1#1", "A#1#2"].map(String::from).to_vec());
    for name in ["reader#B#7#1", "reader#B#7#2", "reader#B#7#3", "reader#C"] {
        plug(name);
    }
    batch.follow_hub(&barnacle::platform::scan().unwrap());
    assert_eq!(batch.lock().saved_ports(), ["reader#B#7#3", "reader#B#7#1", "reader#B#7#2"]);
}

#[test]
fn sticks_are_graded_by_write_speed() {
    let work = dir("grade");
    let ports = work.join("ports");
    fs::create_dir_all(work.join("src")).unwrap();
    fs::create_dir_all(&ports).unwrap();
    fs::write(work.join("src/великий.bin"), bytes(45_000_000, 7)).unwrap();
    let _one = SIM.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: SIM keeps two tests from changing this variable at the same time.
    unsafe { std::env::set_var("BARNACLE_SIM", &ports) };
    let batch = Batch::new(vec![]);
    // A `slow` stick in the simulator writes no faster than 7 MB/s.
    batch.start(Settings {
        sound: false,
        slow_below: 8,
        fast_from: 9,
        sources: vec![work.join("src")],
        ..Settings::default()
    });
    wait(&batch, "старт", |s| s.phase == Phase::Running);
    for name in ["slow", "quick"] {
        disk(&work.join("plug"), GB);
        fs::rename(work.join("plug"), ports.join(format!("{name}.img"))).unwrap();
    }
    for (name, grade) in [("slow", Grade::Slow), ("quick", Grade::Fast)] {
        wait(&batch, name, |s| matches!(state(s, name), State::Done { speed: Some((g, _)), .. } if g == grade));
    }
    let slow = batch.lock().log.iter().any(|l| l.result == "Повільна" && !l.ok);
    assert!(slow, "повільну видно в журналі");
    batch.stop();
    wait(&batch, "кінець", |s| s.phase == Phase::Idle);
}

#[test]
fn stopping_port_binding_keeps_the_port_list_readable() {
    let work = dir("rebind");
    let _one = SIM.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: SIM keeps two tests from changing this variable at the same time.
    unsafe { std::env::set_var("BARNACLE_SIM", &work) };
    let batch = Batch::new(["A#1", "A#2", "A#3"].map(String::from).to_vec());
    batch.learn_ports();
    batch.stop();
    // The window reads the list at any moment, also before the binding thread finishes.
    while batch.lock().phase != Phase::Idle {
        let _ = batch.lock().saved_ports().len();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(batch.lock().saved_ports(), ["A#1", "A#2", "A#3"]);
}

#[test]
fn moved_hub_does_not_write_a_stick_twice() {
    let work = dir("moved");
    let ports = work.join("ports");
    fs::create_dir_all(&ports).unwrap();
    sample(&work.join("src"));
    let _one = SIM.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: SIM keeps two tests from changing this variable at the same time.
    unsafe { std::env::set_var("BARNACLE_SIM", &ports) };
    let batch = Batch::new(["slow#A#1", "slow#A#2"].map(String::from).to_vec());
    batch.start(Settings { sound: false, sources: vec![work.join("src")], ..Settings::default() });
    wait(&batch, "start", |s| s.phase == Phase::Running);
    // The second port appears while the first stick is already being written.
    for (n, name) in ["slow#B#1", "slow#B#2"].iter().enumerate() {
        disk(&work.join("plug"), GB);
        fs::rename(work.join("plug"), ports.join(format!("{name}.img"))).unwrap();
        wait(&batch, "writing", |s| s.working() + s.written as usize > n);
    }
    wait(&batch, "written", |s| s.written >= 2 && s.working() == 0);
    std::thread::sleep(Duration::from_secs(3));
    let s = batch.lock();
    assert_eq!((s.written, s.failed, s.working()), (2, 0, 0), "each stick is written once");
    assert_eq!(s.saved_ports(), ["slow#B#1", "slow#B#2"]);
    assert_eq!(s.slots.len(), 2);
    assert!(s.slots.iter().all(|x| matches!(x.state, State::Done { .. })), "results stay visible");
    drop(s);
    batch.stop();
    wait(&batch, "end", |s| s.phase == Phase::Idle);
}

#[test]
fn comparing_a_large_file_reports_progress() {
    let source = Source {
        files: vec![SourceFile { path: "big.bin".into(), data: Arc::new(bytes(8_000_000, 3)) }],
        ..Source::default()
    };
    let path = dir("progress").join("disk");
    let mut dev = disk(&path, GB);
    barnacle::disk::write(&mut dev, &fat::build(GB, "USB", &source).unwrap(), |_| {}).unwrap();
    let mut calls = 0;
    fat::compare(&mut dev, GB, &source, false, false, |_| calls += 1).unwrap();
    assert!(calls > 50, "only {calls} reports: a slow stick would look hung");
}

#[test]
fn names_fat32_cannot_store_are_rejected_before_writing() {
    let work = dir("names");
    fs::write(work.join("що?.txt"), b"x").unwrap();
    let error = barnacle::source::load(&[work], true).err().expect("must fail").to_string();
    assert!(error.contains("що?.txt") && error.contains('?'), "{error}");
}
