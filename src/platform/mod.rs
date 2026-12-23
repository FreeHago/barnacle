//! Finding USB sticks, opening them for raw writing, and ejecting.
use crate::console;
use crate::disk::Device;
use std::collections::HashSet;
use std::io;
use std::sync::Mutex;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(target_os = "linux")]
mod sim;
#[cfg(target_os = "linux")]
use sim as imp;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(any(target_os = "macos", test))]
mod ioreg;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// System name of the disk: disk4, PhysicalDrive2.
    pub id: String,
    /// Physical USB port, stable between insertions.
    pub port: String,
    pub size: u64,
    pub sector: u32,
    pub writable: bool,
}

#[derive(Default, Debug)]
pub struct Scan {
    pub drives: Vec<Drive>,
    /// Ports with something physically plugged in, even if the disk was already ejected in software.
    pub ports: HashSet<String>,
    /// Ports with a USB storage device that has no usable disk.
    pub silent: HashSet<String>,
    /// Ports where the storage device works but has no medium: an empty card reader
    /// or a stick already ejected in software.
    pub empty: HashSet<String>,
}

impl Scan {
    /// Ports with storage devices, including empty card readers.
    pub fn storage(&self) -> HashSet<String> {
        self.drives.iter().map(|d| &d.port).chain(&self.empty).chain(&self.silent).cloned().collect()
    }
}

/// Prepares the system for work: administrator rights, blocking automount.
/// While the value lives, new sticks are not mounted.
pub struct Session(#[allow(dead_code)] imp::Session);

impl Session {
    pub fn start() -> io::Result<Self> {
        imp::Session::start().map(Self)
    }
    pub fn open(&self, drive: &Drive) -> io::Result<Box<dyn Device>> {
        self.0.open(drive)
    }
    /// "Replugs" in software the device in a port whose disk did not appear.
    pub fn revive(&self, port: &str) -> io::Result<()> {
        self.0.revive(port)
    }
    /// Ejects the disk from the system. `dev` is present if it is not closed yet.
    pub fn eject(&self, drive: &Drive, dev: Option<Box<dyn Device>>) -> io::Result<()> {
        self.0.eject(drive, dev)
    }
}

/// What is connected now. Changes since the previous call go to the console.
pub fn scan() -> io::Result<Scan> {
    static LAST: Mutex<(Vec<Drive>, Option<String>)> = Mutex::new((Vec::new(), None));
    // The lock is held all the time so that an older result does not replace a newer one.
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let result = imp::scan();
    match &result {
        Ok(scan) => {
            for old in last.0.iter().filter(|d| !scan.drives.contains(d)) {
                let still = if scan.ports.contains(&old.port) { tr!("вийнято, пристрій лишився в порту", "removed, the device stays in the port") } else { tr!("витягнуто", "removed") };
                console::info(format!("USB: {} {still}", old.id));
            }
            for new in scan.drives.iter().filter(|d| !last.0.contains(d)) {
                let locked = if new.writable { "" } else { tr!(", захищено від запису", ", write-protected") };
                let gb = new.size as f64 / 1e9;
                console::info(trf!("USB: під'єднано {}, {gb:.1} ГБ, порт {}{locked}", "USB: connected {}, {gb:.1} GB, port {}{locked}", new.id, new.port));
            }
            *last = (scan.drives.clone(), None);
        }
        Err(e) => {
            let text = e.to_string();
            if last.1.as_ref() != Some(&text) {
                console::error(trf!("Не вдалося переглянути USB: {text}", "Could not look through USB: {text}"));
                last.1 = Some(text);
            }
        }
    }
    result
}

/// Whether working without the administrator password is allowed; `None` if the system has no such option.
pub fn passwordless() -> Option<bool> {
    #[cfg(windows)]
    return None;
    #[cfg(not(windows))]
    imp::passwordless()
}

/// Changes this in the background: the system asks for the password and may wait for long.
pub fn set_passwordless(on: bool) {
    #[cfg(not(windows))]
    std::thread::spawn(move || {
        static BUSY: Mutex<()> = Mutex::new(());
        let Ok(_one) = BUSY.try_lock() else { return };
        match imp::set_passwordless(on) {
            Ok(()) if on => console::good(tr!("Пароль перед записом більше не потрібен", "The password is no longer needed before writing")),
            Ok(()) => console::good(tr!("Пароль знову потрібен перед записом", "The password is needed before writing again")),
            Err(e) => console::error(trf!("Не вдалося змінити запит пароля: {e}", "Could not change the password setting: {e}")),
        }
    });
    #[cfg(windows)]
    let _ = on;
}

/// The helper process with administrator rights (macOS only).
pub fn helper_main() -> bool {
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).is_some_and(|a| a == "--helper") {
            // With other arguments just exit: a window with administrator rights is never opened.
            if let [_, _, socket] = &args[..]
                && let Err(e) = macos::helper(socket)
            {
                eprintln!("{e}");
            }
            return true;
        }
    }
    false
}
