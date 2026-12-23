//! The console in the window: what the program and the system are doing right now. A copy goes to a file.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const LIMIT: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Good,
    Error,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub time: String,
    pub level: Level,
    pub text: String,
}

struct Console {
    lines: VecDeque<Line>,
    file: Option<File>,
}

static CONSOLE: Mutex<Console> = Mutex::new(Console { lines: VecDeque::new(), file: None });

fn console() -> MutexGuard<'static, Console> {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts the log file. The previous one stays next to it as `.old`: if the program
/// crashed, the reason is in there. Returns the path to the file.
pub fn open_file(dir: &Path) -> Option<PathBuf> {
    fs::create_dir_all(dir).ok()?;
    let path = dir.join("barnacle.log");
    let _ = fs::rename(&path, dir.join("barnacle.log.old"));
    console().file = Some(File::create(&path).ok()?);
    // An internal error must leave a trace too, even if the window disappears at once.
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        error(trf!("Внутрішня помилка: {info}", "Internal error: {info}"));
        default(info);
    }));
    Some(path)
}

fn add(level: Level, text: String) {
    let time = chrono::Local::now().format("%H:%M:%S").to_string();
    let mut c = console();
    if let Some(file) = &mut c.file {
        let mark = if level == Level::Error { tr!("ПОМИЛКА ", "ERROR ") } else { "" };
        let _ = writeln!(file, "{time} {mark}{text}");
    }
    c.lines.push_back(Line { time, level, text });
    if c.lines.len() > LIMIT {
        c.lines.pop_front();
    }
}

pub fn info(text: impl Into<String>) {
    add(Level::Info, text.into());
}

pub fn good(text: impl Into<String>) {
    add(Level::Good, text.into());
}

pub fn error(text: impl Into<String>) {
    add(Level::Error, text.into());
}

pub fn lines() -> Vec<Line> {
    console().lines.iter().cloned().collect()
}
