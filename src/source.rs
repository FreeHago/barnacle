//! The correct files: read into memory once for the whole batch.
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

pub struct SourceFile {
    /// Path on the stick, separated by `/`.
    pub path: String,
    pub data: Arc<Vec<u8>>,
}

#[derive(Default)]
pub struct Source {
    pub dirs: Vec<String>,
    pub files: Vec<SourceFile>,
}

impl Source {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.data.len() as u64).sum()
    }
}

/// macOS service files: never written, and removed from sticks.
pub fn is_mac_junk(name: &str) -> bool {
    name.starts_with("._")
        || [
            ".DS_Store", ".Spotlight-V100", ".fseventsd", ".Trashes", ".TemporaryItems",
            ".DocumentRevisions-V100", ".VolumeIcon.icns", ".apdisk",
        ]
        .iter()
        .any(|j| j.eq_ignore_ascii_case(name))
}

/// Windows service folders: not written, but left alone on the stick.
pub fn is_windows_system(name: &str) -> bool {
    ["System Volume Information", "$RECYCLE.BIN"].iter().any(|j| j.eq_ignore_ascii_case(name))
}

/// Key for comparing names: FAT32 is case-insensitive.
pub fn key(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

fn explain(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => tr!("файл не знайдено", "file not found").into(),
        io::ErrorKind::PermissionDenied => tr!("немає доступу", "no access").into(),
        _ => e.to_string(),
    }
}

/// FAT32 cannot store some names. Without this check every stick would fail one by one.
fn check_name(path: &str) -> io::Result<()> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let reason = if name.len() > 255 {
        tr!("назва задовга", "the name is too long")
    } else if let Some(c) = name.chars().find(|c| c.is_control() || r#""*/:<>?\|"#.contains(*c) || *c > '\u{FFFF}') {
        return Err(io::Error::other(trf!("«{path}»: FAT32 не дозволяє символ «{c}» у назві", "“{path}”: FAT32 does not allow “{c}” in names")));
    } else {
        return Ok(());
    };
    Err(io::Error::other(trf!("«{path}»: {reason} для FAT32", "“{path}”: {reason} for FAT32")))
}

struct Entry {
    disk: PathBuf,
    path: String,
    dir: bool,
    size: u64,
}

fn walk(disk: &Path, path: String, out: &mut Vec<Entry>) -> io::Result<()> {
    let meta = fs::metadata(disk)?;
    if !meta.is_dir() {
        out.push(Entry { disk: disk.into(), path, dir: false, size: meta.len() });
        return Ok(());
    }
    if !path.is_empty() {
        out.push(Entry { disk: disk.into(), path: path.clone(), dir: true, size: 0 });
    }
    let mut children: Vec<_> = fs::read_dir(disk)?.collect::<Result<_, _>>()?;
    children.sort_by_key(|c| c.file_name());
    for child in children {
        let name = child.file_name();
        let name = name.to_str().ok_or_else(|| {
            io::Error::other(trf!("Незрозуміла назва файлу: {}", "Unreadable file name: {}", child.path().display()))
        })?;
        if is_mac_junk(name) || is_windows_system(name) {
            continue;
        }
        // macOS may store Cyrillic "й" and "ї" as two characters; Windows expects one.
        let name: String = name.nfc().collect();
        let sub = if path.is_empty() { name } else { format!("{path}/{name}") };
        walk(&child.path(), sub, out)?;
    }
    Ok(())
}

fn entries(roots: &[PathBuf], contents_to_root: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for root in roots {
        let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let path = if root.is_dir() && contents_to_root { String::new() } else { name.nfc().collect() };
        walk(root, path, &mut out)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {}", root.display(), explain(&e))))?;
    }
    Ok(out)
}

/// Number of files and their size, without reading the content.
pub fn measure(root: &Path) -> io::Result<(usize, u64)> {
    let list = entries(&[root.into()], true)?;
    Ok(list.iter().filter(|e| !e.dir).fold((0, 0), |(n, s), e| (n + 1, s + e.size)))
}

pub fn load(roots: &[PathBuf], contents_to_root: bool) -> io::Result<Source> {
    let mut source = Source::default();
    let mut seen: HashMap<String, bool> = HashMap::new();
    for e in entries(roots, contents_to_root)? {
        if let Some(&was_dir) = seen.get(&key(&e.path)) {
            if e.dir && was_dir {
                continue;
            }
            return Err(io::Error::other(trf!("Двічі додано «{}»", "“{}” was added twice", e.path)));
        }
        check_name(&e.path)?;
        seen.insert(key(&e.path), e.dir);
        if e.dir {
            source.dirs.push(e.path);
        } else if e.size > u32::MAX as u64 {
            return Err(io::Error::other(trf!("«{}» більший за 4 ГБ, FAT32 такого не вміє", "“{}” is larger than 4 GB, FAT32 cannot store it", e.path)));
        } else {
            let data = fs::read(&e.disk)
                .map_err(|err| io::Error::new(err.kind(), format!("{}: {}", e.disk.display(), explain(&err))))?;
            source.files.push(SourceFile { path: e.path, data: Arc::new(data) });
        }
    }
    if source.files.is_empty() {
        return Err(io::Error::other(tr!("Немає файлів для запису", "No files to write")));
    }
    Ok(source)
}
