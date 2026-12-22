//! Simulation for tests: "sticks" are `<port>.img` files in the BARNACLE_SIM folder.
//! A file of zero size with `reader` in the name: an empty card reader.
//! A name with `bad` corrupts what is written, a name with `slow` works slowly.
use super::{Drive, Scan};
use crate::disk::Device;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::time::Duration;
use std::{fs, io, thread};

fn root() -> io::Result<PathBuf> {
    std::env::var_os("BARNACLE_SIM").map(Into::into).ok_or_else(|| io::Error::other("Немає BARNACLE_SIM"))
}

pub fn scan() -> io::Result<Scan> {
    let mut scan = Scan::default();
    for entry in fs::read_dir(root()?)? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if let Some(port) = id.strip_suffix(".img") {
            scan.ports.insert(port.into());
            if entry.metadata()?.len() == 0 && port.contains("reader") {
                scan.empty.insert(port.into());
                continue; // a card reader without a card
            }
            if entry.metadata()?.len() == 0 {
                scan.silent.insert(port.into());
                continue; // the port is occupied but the disk cannot be read
            }
            scan.drives.push(Drive {
                port: port.into(),
                size: entry.metadata()?.len(),
                sector: 512,
                writable: true,
                id,
            });
        }
    }
    Ok(scan)
}

pub fn passwordless() -> Option<bool> {
    Some(false)
}

pub fn set_passwordless(_: bool) -> io::Result<()> {
    Err(io::Error::other("імітація"))
}

pub struct Session;

impl Session {
    pub fn start() -> io::Result<Self> {
        Ok(Self)
    }
    pub fn open(&self, drive: &Drive) -> io::Result<Box<dyn Device>> {
        let file = OpenOptions::new().read(true).write(true).open(root()?.join(&drive.id))?;
        Ok(Box::new(Sim { file, bad: drive.id.contains("bad"), slow: drive.id.contains("slow") }))
    }
    /// A stick with `sleepy` in the name wakes up after a reset, others do not.
    pub fn revive(&self, port: &str) -> io::Result<()> {
        if port.contains("sleepy") {
            let file = OpenOptions::new().write(true).open(root()?.join(format!("{port}.img")))?;
            file.set_len(1 << 30)?;
        }
        Ok(())
    }
    /// The reader stays in the port empty, and the card becomes the file `<port>.card`.
    pub fn eject(&self, drive: &Drive, _: Option<Box<dyn Device>>) -> io::Result<()> {
        if let (true, Ok(root)) = (drive.port.contains("reader"), root()) {
            let (disk, card, none) =
                (root.join(&drive.id), root.join(format!("{}.card", drive.port)), root.join("none"));
            let _ = fs::remove_file(&card);
            let _ = fs::hard_link(&disk, card);
            File::create(&none).and_then(|_| fs::rename(none, disk))?;
        }
        Ok(())
    }
}

struct Sim {
    file: File,
    bad: bool,
    slow: bool,
}

impl Device for Sim {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.read_exact_at(buf, offset)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        if self.slow {
            thread::sleep(Duration::from_millis(150));
        }
        self.file.write_all_at(buf, offset)?;
        if self.bad {
            self.file.write_all_at(&[buf[0] ^ 1], offset)?;
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}
