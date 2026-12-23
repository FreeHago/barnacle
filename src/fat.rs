//! FAT32: building the image of a new stick in memory and fixing an existing one.
use crate::disk::{Blocks, CHUNK, Data, Device, Overlay};
use crate::source::{Source, is_mac_junk, is_windows_system, key};
use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom, Write};

const MIB: u64 = 1024 * 1024;
const SECTOR: u64 = 512;

/// The cluster size that needs the least data written to the stick.
/// Large clusters shrink the FAT tables, small ones shrink the file tails.
fn cluster_size(partition: u64, source: &Source) -> Option<u32> {
    [4u64, 8, 16, 32]
        .into_iter()
        .map(|k| k * 1024)
        .filter(|c| partition / c > 70_000) // FAT32 does not allow fewer
        .min_by_key(|c| {
            let tables = partition / c * 4 * 2;
            let files: u64 = source.files.iter().map(|f| (f.data.len() as u64).next_multiple_of(*c)).sum();
            tables + files + source.dirs.len() as u64 * c
        })
        .map(|c| c as u32)
}

pub fn volume_label(text: &str) -> [u8; 11] {
    let mut label = [b' '; 11];
    let clean: String =
        text.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-')).collect();
    for (slot, c) in label.iter_mut().zip(clean.trim().chars()) {
        *slot = c.to_ascii_uppercase() as u8;
    }
    if label == [b' '; 11] { *b"NO NAME    " } else { label }
}

fn mbr(first: u32, count: u32) -> Vec<u8> {
    let mut data = vec![0; CHUNK];
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_micros() as u32);
    data[440..444].copy_from_slice(&id.to_le_bytes());
    let entry = &mut data[446..462];
    entry[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    entry[4] = 0x0C; // FAT32 LBA
    entry[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    entry[8..12].copy_from_slice(&first.to_le_bytes());
    entry[12..16].copy_from_slice(&count.to_le_bytes());
    data[510..512].copy_from_slice(&[0x55, 0xAA]);
    data
}

/// Everything to write to an empty stick of the given `size`.
pub fn build(size: u64, label: &str, source: &Source) -> io::Result<Blocks> {
    let sectors = size.saturating_sub(2 * MIB) / SECTOR;
    let sectors = u32::try_from(sectors).map_err(|_| told(tr!("Флешка завелика", "The stick is too large")))?;
    let len = sectors as u64 * SECTOR;
    let cluster = cluster_size(len, source).ok_or_else(|| told(tr!("Флешка замала", "The stick is too small")))?;

    let mut image = Overlay::new(None, MIB, len, source);
    fatfs::format_volume(
        &mut image,
        FormatVolumeOptions::new()
            .fat_type(FatType::Fat32)
            .bytes_per_cluster(cluster)
            .total_sectors(sectors)
            .volume_label(volume_label(label)),
    )?;
    // Partition offset in the main and backup boot sectors: Windows expects it.
    for sector in [0, 6] {
        image.seek(SeekFrom::Start(sector * SECTOR + 28))?;
        image.write_all(&((MIB / SECTOR) as u32).to_le_bytes())?;
    }
    image.read_layout()?;
    {
        let fs = FileSystem::new(&mut image, FsOptions::new())?;
        {
            let root = fs.root_dir();
            for dir in &source.dirs {
                root.create_dir(dir)?;
            }
            for file in &source.files {
                put(&root, &file.path, &file.data)?;
            }
        }
        fs.stats()?; // stores the free space counter so the system does not have to count it
        fs.unmount()?;
    }

    let mut blocks = image.into_dirty();
    blocks.insert(0, Data::Own(mbr((MIB / SECTOR) as u32, sectors)));
    // The old layout may have left traces before the partition and at the very end of the disk.
    for offset in (CHUNK as u64..MIB).step_by(CHUNK) {
        blocks.insert(offset, Data::Own(vec![0; CHUNK]));
    }
    blocks.insert(size - CHUNK as u64, Data::Own(vec![0; CHUNK]));
    Ok(blocks)
}

fn put<T: Read + Write + Seek>(root: &fatfs::Dir<'_, T>, path: &str, data: &[u8]) -> io::Result<()> {
    let mut file = root.create_file(path).map_err(|e| no_space(path, e))?;
    file.truncate()?;
    file.write_all(data).map_err(|e| no_space(path, e))?;
    file.flush()
}

/// An error already explained to the user, unlike the ones from the fatfs library.
#[derive(Debug)]
struct Told(String);

impl std::fmt::Display for Told {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Told {}

fn told(text: impl Into<String>) -> io::Error {
    io::Error::other(Told(text.into()))
}

/// Whether the error is about the file system itself: neither the device nor our own checks.
pub fn is_damage(e: &io::Error) -> bool {
    e.raw_os_error().is_none() && !e.get_ref().is_some_and(|inner| inner.is::<Told>())
}

fn no_space(path: &str, e: io::Error) -> io::Error {
    if e.to_string().contains("No space") || e.kind() == io::ErrorKind::WriteZero {
        told(tr!("Не вистачає місця", "Not enough space"))
    } else if e.raw_os_error().is_some() {
        e // the device failed, keep its code
    } else {
        io::Error::new(e.kind(), format!("{path}: {e}"))
    }
}

/// Finds a FAT32 partition on the disk: unpartitioned, in an MBR or in a GPT.
fn find_partition(dev: &mut dyn Device, size: u64) -> io::Result<(u64, u64)> {
    let mut head = vec![0; CHUNK];
    dev.read_at(0, &mut head)?;
    let u32_at = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap()) as u64;
    let u64_at = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap());

    let mut found = vec![(0, size)];
    if head[510..512] == [0x55, 0xAA] {
        for at in (446..510).step_by(16) {
            found.push((u32_at(at + 8) * SECTOR, u32_at(at + 12) * SECTOR));
        }
    }
    if &head[512..520] == b"EFI PART" {
        for at in (1024..1024 + 128 * 128).step_by(128) {
            let (first, last) = (u64_at(at + 32), u64_at(at + 40));
            if first > 0 && last >= first && last < size / SECTOR {
                found.push((first * SECTOR, (last - first + 1) * SECTOR));
            }
        }
    }
    found.sort_by_key(|&(_, len)| std::cmp::Reverse(len));
    for (start, len) in found {
        if len < MIB || start.checked_add(len).is_none_or(|end| end > size) {
            continue;
        }
        let mut boot = vec![0; 4096];
        dev.read_at(start, &mut boot)?;
        if boot[510..512] == [0x55, 0xAA] && &boot[82..87] == b"FAT32" {
            return Ok((start, len));
        }
    }
    Err(told(tr!("Флешка не у FAT32. Обери «Стерти й записати»", "The stick is not FAT32. Choose “Erase and write”")))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub replaced: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// How many files were already correct.
    pub same: usize,
}

impl Changes {
    pub fn count(&self) -> usize {
        self.replaced.len() + self.added.len() + self.removed.len()
    }
}

/// Compares the stick with the correct files. Writes nothing: returns the list of
/// differences and the blocks to write in order to fix them.
pub fn compare(
    dev: &mut dyn Device,
    size: u64,
    source: &Source,
    delete_extra: bool,
    quick: bool,
    progress: impl FnMut(u64),
) -> io::Result<(Changes, Blocks)> {
    update(dev, size, source, if delete_extra { Extra::Delete } else { Extra::Keep }, quick, progress)
}

/// Adds the files to what is already on the stick. Identical files are skipped, a different
/// file with the same name is overwritten, everything else stays. Writes nothing by itself, like `compare`.
pub fn add(
    dev: &mut dyn Device,
    size: u64,
    source: &Source,
    quick: bool,
    progress: impl FnMut(u64),
) -> io::Result<(Changes, Blocks)> {
    update(dev, size, source, Extra::Protect, quick, progress)
}

/// What to do with things on the stick that are not in the source.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Extra {
    Delete,
    /// Keep, unless they take the place of a correct file or folder.
    Keep,
    /// Keep always; if they are in the way, it is an error.
    Protect,
}

fn update(
    dev: &mut dyn Device,
    size: u64,
    source: &Source,
    extra: Extra,
    quick: bool,
    mut progress: impl FnMut(u64),
) -> io::Result<(Changes, Blocks)> {
    let (start, len) = find_partition(dev, size)?;
    let mut overlay = Overlay::new(Some(dev), start, len, source);
    overlay.read_layout()?;
    let mut changes = Changes::default();
    {
        let fs = FileSystem::new(&mut overlay, FsOptions::new())?;
        {
            let root = fs.root_dir();
            clean_junk(&root)?;
            if extra == Extra::Delete {
                let known: HashSet<String> = source
                    .dirs
                    .iter()
                    .chain(source.files.iter().map(|f| &f.path))
                    .map(|p| key(p))
                    .collect();
                remove_extra(&root, "", &known, &mut changes.removed)?;
            }
            let mut present = HashMap::new();
            index(&root, "", &mut present)?;
            for dir in &source.dirs {
                match present.get(&key(dir)) {
                    Some(entry) if entry.is_dir() => {}
                    Some(_) if extra == Extra::Protect => {
                        return Err(told(trf!("На флешці вже є файл «{dir}», а треба папку", "The stick already has a file named “{dir}”, a folder is needed")));
                    }
                    Some(_) => {
                        root.remove(dir)?;
                        root.create_dir(dir)?;
                        changes.replaced.push(dir.clone());
                    }
                    None => {
                        root.create_dir(dir)?;
                        // An empty folder is a difference too; a non-empty one shows through its files.
                        let prefix = format!("{dir}/");
                        if !source.files.iter().any(|f| f.path.starts_with(&prefix)) {
                            changes.added.push(dir.clone());
                        }
                    }
                }
            }
            let mut done = 0;
            for file in &source.files {
                // Reported inside large files too: long silence looks like a hung stick.
                let read = |n: usize| progress(done + n as u64);
                match present.get(&key(&file.path)) {
                    Some(entry)
                        if entry.is_file()
                            && entry.len() == file.data.len() as u64
                            && if quick { alike(entry.to_file(), &file.data)? } else { same(entry.to_file(), &file.data, read)? } =>
                    {
                        changes.same += 1;
                    }
                    // Clearing the folder would delete files that were promised to stay.
                    Some(entry) if entry.is_dir() && extra == Extra::Protect => {
                        return Err(told(trf!("На флешці вже є папка «{}», а треба файл", "The stick already has a folder named “{}”, a file is needed", file.path)));
                    }
                    Some(entry) => {
                        if entry.is_dir() {
                            clear_dir(&root.open_dir(&file.path)?)?;
                        }
                        root.remove(&file.path)?;
                        put(&root, &file.path, &file.data)?;
                        changes.replaced.push(file.path.clone());
                    }
                    None => {
                        put(&root, &file.path, &file.data)?;
                        changes.added.push(file.path.clone());
                    }
                }
                done += file.data.len() as u64;
                progress(done);
            }
        }
        fs.unmount()?;
    }
    Ok((changes, overlay.into_dirty()))
}

/// Everything on the stick by path, to avoid searching for each file from the start of its folder.
fn index<'a, T: Read + Write + Seek>(
    dir: &fatfs::Dir<'a, T>,
    prefix: &str,
    out: &mut HashMap<String, fatfs::DirEntry<'a, T>>,
) -> io::Result<()> {
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if name == "." || name == ".." || is_windows_system(&name) {
            continue;
        }
        let path = format!("{prefix}{}", key(&name));
        if entry.is_dir() {
            index(&entry.to_dir(), &format!("{path}/"), out)?;
        }
        out.insert(path, entry);
    }
    Ok(())
}

/// Quick compare: only the start, middle and end of the file. The length is already checked.
fn alike<T: Read + Write + Seek>(mut file: fatfs::File<'_, T>, data: &[u8]) -> io::Result<bool> {
    if data.len() <= 4 * CHUNK {
        return same(file, data, |_| {});
    }
    let mut buf = vec![0; CHUNK];
    for at in [0, (data.len() - CHUNK) / 2, data.len() - CHUNK] {
        file.seek(SeekFrom::Start(at as u64))?;
        file.read_exact(&mut buf)?;
        if buf != data[at..at + CHUNK] {
            return Ok(false);
        }
    }
    Ok(true)
}

fn same<T: Read + Write + Seek>(
    mut file: fatfs::File<'_, T>,
    data: &[u8],
    mut progress: impl FnMut(usize),
) -> io::Result<bool> {
    let mut buf = vec![0; CHUNK];
    let mut rest = data;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(rest.is_empty());
        }
        if n > rest.len() || buf[..n] != rest[..n] {
            return Ok(false);
        }
        rest = &rest[n..];
        progress(data.len() - rest.len());
    }
}

fn children<T: Read + Write + Seek>(dir: &fatfs::Dir<'_, T>) -> io::Result<Vec<(String, bool)>> {
    let mut out = Vec::new();
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if name != "." && name != ".." {
            out.push((name, entry.is_dir()));
        }
    }
    Ok(out)
}

fn clear_dir<T: Read + Write + Seek>(dir: &fatfs::Dir<'_, T>) -> io::Result<()> {
    for (name, is_dir) in children(dir)? {
        if is_dir {
            clear_dir(&dir.open_dir(&name)?)?;
        }
        dir.remove(&name)?;
    }
    Ok(())
}

fn clean_junk<T: Read + Write + Seek>(dir: &fatfs::Dir<'_, T>) -> io::Result<()> {
    for (name, is_dir) in children(dir)? {
        if is_mac_junk(&name) {
            if is_dir {
                clear_dir(&dir.open_dir(&name)?)?;
            }
            dir.remove(&name)?;
        } else if is_dir && !is_windows_system(&name) {
            clean_junk(&dir.open_dir(&name)?)?;
        }
    }
    Ok(())
}

fn remove_extra<T: Read + Write + Seek>(
    dir: &fatfs::Dir<'_, T>,
    prefix: &str,
    known: &HashSet<String>,
    removed: &mut Vec<String>,
) -> io::Result<()> {
    for (name, is_dir) in children(dir)? {
        if is_windows_system(&name) {
            continue;
        }
        let path = format!("{prefix}{name}");
        if !known.contains(&key(&path)) {
            if is_dir {
                clear_dir(&dir.open_dir(&name)?)?;
            }
            dir.remove(&name)?;
            removed.push(path);
        } else if is_dir {
            remove_extra(&dir.open_dir(&name)?, &format!("{path}/"), known, removed)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_errors_are_not_taken_for_damage() {
        assert!(!is_damage(&no_space("a.txt", io::Error::other("No space left"))));
        assert!(!is_damage(&no_space("a.txt", io::Error::from_raw_os_error(5))));
        assert!(!is_damage(&build(1 << 20, "X", &Source::default()).unwrap_err()));
        assert!(is_damage(&no_space("a.txt", io::Error::other("Invalid cluster"))));
        assert!(is_damage(&io::Error::new(io::ErrorKind::UnexpectedEof, "failed to fill whole buffer")));
    }

    #[test]
    fn labels() {
        assert_eq!(&volume_label("Мій katalog"), b"KATALOG    ");
        assert_eq!(&volume_label("a very long label"), b"A VERY LONG");
        assert_eq!(&volume_label("Каталог"), b"NO NAME    ");
    }
}
