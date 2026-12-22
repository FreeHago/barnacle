//! Block access to a disk: writing, verifying and an in-memory overlay on top of the disk.
use crate::source::Source;
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::{Deref, Range};
use std::sync::Arc;

pub const CHUNK: usize = 64 * 1024;
const IO_SIZE: usize = 1024 * 1024;
const SECTOR: usize = 512;
/// How many chunks that were read but not changed to keep in memory (64 MB).
const CLEAN_LIMIT: usize = 1024;

/// A raw disk. Offsets and lengths are always multiples of the sector size.
pub trait Device: Send {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
}

/// Data to write: absolute offset on the disk -> content.
pub type Blocks = BTreeMap<u64, Data>;

/// Own bytes or a part of a source file. The latter is not copied: files may
/// take gigabytes, and several sticks are handled at once.
#[derive(Debug)]
pub enum Data {
    Own(Vec<u8>),
    Shared(Arc<Vec<u8>>, Range<usize>),
}

impl Deref for Data {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Data::Own(data) => data,
            Data::Shared(data, range) => &data[range.clone()],
        }
    }
}

pub fn total(blocks: &Blocks) -> u64 {
    blocks.values().map(|b| b.len() as u64).sum()
}

/// Joins adjacent blocks into large pieces: small operations slow sticks down.
/// Pieces end on whole megabytes of the disk.
fn for_each_run(
    blocks: &Blocks,
    mut f: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut buf: Vec<u8> = Vec::with_capacity(IO_SIZE);
    let mut start = 0;
    for (&offset, data) in blocks {
        let (mut offset, mut data) = (offset, &data[..]);
        if !buf.is_empty() && start + buf.len() as u64 != offset {
            f(start, &buf)?;
            buf.clear();
        }
        while !data.is_empty() {
            if buf.is_empty() {
                start = offset;
            }
            let n = data.len().min(IO_SIZE - offset as usize % IO_SIZE);
            buf.extend_from_slice(&data[..n]);
            offset += n as u64;
            data = &data[n..];
            if offset.is_multiple_of(IO_SIZE as u64) {
                f(start, &buf)?;
                buf.clear();
            }
        }
    }
    if !buf.is_empty() {
        f(start, &buf)?;
    }
    Ok(())
}

pub fn write(
    dev: &mut dyn Device,
    blocks: &Blocks,
    mut progress: impl FnMut(u64),
) -> io::Result<()> {
    let mut done = 0;
    for_each_run(blocks, |offset, data| {
        dev.write_at(offset, data)?;
        done += data.len() as u64;
        progress(done);
        Ok(())
    })?;
    dev.flush()
}

/// Reads the written data back from the stick itself. `false` if even one byte differs.
pub fn verify(
    dev: &mut dyn Device,
    blocks: &Blocks,
    mut progress: impl FnMut(u64),
) -> io::Result<bool> {
    let mut done = 0;
    let mut same = true;
    let mut back = vec![0; IO_SIZE];
    for_each_run(blocks, |offset, data| {
        if same {
            let back = &mut back[..data.len()];
            dev.read_at(offset, back)?;
            same = back == data;
            done += data.len() as u64;
            progress(done);
        }
        Ok(())
    })?;
    Ok(same)
}

/// 64 KB of the disk. One bit per sector: whether its content is known and whether it must be written.
struct Chunk {
    data: Vec<u8>,
    have: u128,
    dirty: u128,
}

/// Sector bits for bytes `at..at + n` of a chunk.
fn bits(at: usize, n: usize) -> u128 {
    let (first, end) = (at / SECTOR, (at + n).div_ceil(SECTOR));
    if first == end { 0 } else { (u128::MAX >> (128 - (end - first))) << first }
}

/// A disk partition whose changes stay in memory until written explicitly.
/// Without a disk (`base == None`) empty places read as zeros.
pub struct Overlay<'a> {
    base: Option<&'a mut dyn Device>,
    start: u64,
    len: u64,
    pos: u64,
    chunks: BTreeMap<u64, Chunk>,
    /// How many unchanged chunks were loaded since the last cleanup.
    loaded: usize,
    /// Source data by memory address: this is how writing a whole file is recognized.
    sources: Vec<Arc<Vec<u8>>>,
    /// Areas whose content comes from the source. They never overlap known sectors in `chunks`.
    shared: BTreeMap<u64, (Arc<Vec<u8>>, Range<usize>)>,
    /// Start of the data area and the cluster size.
    clusters: (u64, u64),
}

impl<'a> Overlay<'a> {
    pub fn new(base: Option<&'a mut dyn Device>, start: u64, len: u64, source: &Source) -> Self {
        let mut sources: Vec<_> =
            source.files.iter().filter(|f| !f.data.is_empty()).map(|f| f.data.clone()).collect();
        sources.sort_by_key(|d| d.as_ptr() as usize);
        Self {
            base,
            start,
            len,
            pos: 0,
            chunks: BTreeMap::new(),
            loaded: 0,
            sources,
            shared: BTreeMap::new(),
            clusters: (0, SECTOR as u64),
        }
    }

    /// Learns the FAT32 layout. From then on the end of a file is padded with zeros to the end
    /// of the cluster, so writing stays continuous.
    pub fn read_layout(&mut self) -> io::Result<()> {
        let mut boot = [0; SECTOR];
        self.seek(SeekFrom::Start(0))?;
        self.read_exact(&mut boot)?;
        self.seek(SeekFrom::Start(0))?;
        let u16_at = |at: usize| u16::from_le_bytes([boot[at], boot[at + 1]]) as u64;
        let sector = u16_at(11);
        let tables = boot[16] as u64 * u32::from_le_bytes([boot[36], boot[37], boot[38], boot[39]]) as u64;
        let cluster = boot[13] as u64 * sector;
        if cluster > 0 && cluster.is_multiple_of(SECTOR as u64) {
            self.clusters = ((u16_at(14) + tables) * sector, cluster);
        }
        Ok(())
    }

    pub fn into_dirty(self) -> Blocks {
        let mut blocks = Blocks::new();
        for (index, chunk) in self.chunks {
            let from = self.start + index * CHUNK as u64;
            if chunk.dirty == u128::MAX && chunk.data.len() == CHUNK {
                blocks.insert(from, Data::Own(chunk.data));
                continue;
            }
            // Continuous known areas with at least one change.
            let mut first = 0;
            while first < 128 {
                let run = (chunk.have >> first).trailing_ones() as usize;
                if run == 0 {
                    first += 1;
                    continue;
                }
                let range = first * SECTOR..((first + run) * SECTOR).min(chunk.data.len());
                if chunk.dirty & bits(range.start, range.len()) != 0 {
                    blocks.insert(from + range.start as u64, Data::Own(chunk.data[range].to_vec()));
                }
                first += run;
            }
        }
        for (offset, (data, range)) in self.shared {
            blocks.insert(self.start + offset, Data::Shared(data, range));
        }
        blocks
    }

    fn chunk_len(&self, index: u64) -> usize {
        (self.len - index * CHUNK as u64).min(CHUNK as u64) as usize
    }

    /// Makes the whole content of a chunk known.
    fn load(&mut self, index: u64) -> io::Result<()> {
        let (from, len) = (index * CHUNK as u64, self.chunk_len(index));
        self.unshare(from..from + len as u64);
        let all = bits(0, len);
        if let Some(chunk) = self.chunks.get_mut(&index) {
            if chunk.have != all {
                let mut old = vec![0; len];
                if let Some(base) = self.base.as_deref_mut() {
                    base.read_at(self.start + from, &mut old)?;
                }
                for (i, sector) in old.chunks(SECTOR).enumerate().filter(|(i, _)| chunk.have >> i & 1 == 0) {
                    chunk.data[i * SECTOR..][..sector.len()].copy_from_slice(sector);
                }
                chunk.have = all;
            }
            return Ok(());
        }
        if self.loaded >= CLEAN_LIMIT {
            self.chunks.retain(|_, c| c.dirty != 0);
            self.loaded = 0;
        }
        // Sequential reading: after four chunks in a row, read up to 1 MB ahead.
        // Fewer is not enough: in a quick compare the end of one file and the start of the next are adjacent too.
        let mut count = 1;
        let follows = index >= 4 && self.chunks.range(index - 4..index).count() == 4;
        if self.base.is_some() && follows {
            let end = (index + (IO_SIZE / CHUNK) as u64).min(self.len.div_ceil(CHUNK as u64));
            let free = self.chunks.range(index..end).next().map_or(end, |(&i, _)| i);
            count = free - index;
            // Areas from the source are already newer than the disk, leave them alone.
            if let Some((&at, _)) = self.shared.range(from..from + count * CHUNK as u64).next() {
                count = (at - from) / CHUNK as u64;
            }
        }
        let mut buf = vec![0; (self.len - from).min(count * CHUNK as u64) as usize];
        if let Some(base) = self.base.as_deref_mut() {
            base.read_at(self.start + from, &mut buf)?;
        }
        for (i, data) in buf.chunks(CHUNK).enumerate() {
            let chunk = Chunk { data: data.to_vec(), have: bits(0, data.len()), dirty: 0 };
            self.chunks.insert(index + i as u64, chunk);
            self.loaded += 1;
        }
        Ok(())
    }

    /// Removes everything overlapping `range` from `shared`, keeping the content in `chunks`.
    fn unshare(&mut self, range: Range<u64>) {
        while let Some((&at, (_, part))) = self.shared.range(..range.end).next_back() {
            if at + part.len() as u64 <= range.start {
                break;
            }
            let (data, part) = self.shared.remove(&at).expect("щойно знайдено");
            self.put_sectors(at, &data[part]);
        }
    }

    /// Writes whole sectors without reading from the disk what they replace.
    fn put_sectors(&mut self, mut pos: u64, mut data: &[u8]) {
        let known = self.base.is_some();
        while !data.is_empty() {
            let (index, at) = (pos / CHUNK as u64, (pos % CHUNK as u64) as usize);
            let len = self.chunk_len(index);
            let n = data.len().min(len - at);
            let chunk =
                self.chunks.entry(index).or_insert_with(|| Chunk { data: vec![0; len], have: 0, dirty: 0 });
            let (mask, target) = (bits(at, n), &mut chunk.data[at..at + n]);
            // Zeros over zeros in a new image must reach the stick too.
            if !known || chunk.have & mask != mask || target != &data[..n] {
                target.copy_from_slice(&data[..n]);
                chunk.have |= mask;
                chunk.dirty |= mask;
            }
            pos += n as u64;
            data = &data[n..];
        }
    }

    /// If `buf` is a part of a source file: the file itself and the position in it.
    fn find_source(&self, buf: &[u8]) -> Option<(Arc<Vec<u8>>, usize)> {
        let at = buf.as_ptr() as usize;
        let i = self.sources.partition_point(|d| d.as_ptr() as usize <= at).checked_sub(1)?;
        let data = &self.sources[i];
        let from = at - data.as_ptr() as usize;
        (from + buf.len() <= data.len()).then(|| (data.clone(), from))
    }

    fn put_source(&mut self, data: Arc<Vec<u8>>, from: usize, n: usize) {
        let pos = self.pos;
        let whole = n / SECTOR * SECTOR;
        let end = pos + whole as u64;
        if whole > 0 {
            self.unshare(pos..end);
            for index in pos / CHUNK as u64..end.div_ceil(CHUNK as u64) {
                if let Some(chunk) = self.chunks.get_mut(&index) {
                    let base = index * CHUNK as u64;
                    let a = pos.max(base) - base;
                    let b = end.min(base + CHUNK as u64) - base;
                    let mask = !bits(a as usize, (b - a) as usize);
                    chunk.have &= mask;
                    chunk.dirty &= mask;
                }
            }
            let joined = match self.shared.range_mut(..pos).next_back() {
                Some((&at, (last, part)))
                    if at + part.len() as u64 == pos
                        && part.end == from
                        && part.len() < IO_SIZE
                        && Arc::ptr_eq(last, &data) =>
                {
                    part.end += whole;
                    true
                }
                _ => false,
            };
            if !joined {
                self.shared.insert(pos, (data.clone(), from..from + whole));
            }
        }
        if from + n == data.len() {
            // End of file: the rest of the cluster belongs to nobody, no need to read it.
            let (first, size) = self.clusters;
            let file_end = pos + n as u64;
            let stop = (first + (file_end - first).next_multiple_of(size)).min(self.len);
            let mut tail = data[from + whole..].to_vec();
            tail.resize((stop - end) as usize, 0);
            self.unshare(end..stop);
            self.put_sectors(end, &tail);
        }
    }
}

impl Read for Overlay<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let (index, at) = (self.pos / CHUNK as u64, (self.pos % CHUNK as u64) as usize);
        self.load(index)?;
        let data = &self.chunks[&index].data[at..];
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for Overlay<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let aligned = self.pos.is_multiple_of(SECTOR as u64);
        if aligned
            && self.pos >= self.clusters.0
            && self.pos + buf.len() as u64 <= self.len
            && let Some((data, from)) = self.find_source(buf)
            && (buf.len().is_multiple_of(SECTOR) || from + buf.len() == data.len())
        {
            self.put_source(data, from, buf.len());
            self.pos += buf.len() as u64;
            return Ok(buf.len());
        }
        let (index, at) = (self.pos / CHUNK as u64, (self.pos % CHUNK as u64) as usize);
        let n = (self.chunk_len(index) - at).min(buf.len());
        if aligned && n.is_multiple_of(SECTOR) {
            self.unshare(self.pos..self.pos + n as u64);
            self.put_sectors(self.pos, &buf[..n]);
        } else {
            self.load(index)?;
            let known = self.base.is_some();
            let chunk = self.chunks.get_mut(&index).expect("щойно завантажено");
            let target = &mut chunk.data[at..at + n];
            if !known || target != &buf[..n] {
                target.copy_from_slice(&buf[..n]);
                chunk.dirty |= bits(at, n);
            }
        }
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Overlay<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        };
        self.pos = pos.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}
