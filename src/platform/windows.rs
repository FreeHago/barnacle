//! Windows. The program runs as administrator (see build.rs).
use super::{Drive, Scan};
use crate::disk::Device;
use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use std::{io, mem, ptr, slice, thread};
use windows_sys::core::w;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_LocationPaths, DEVPKEY_Device_Service};
use windows_sys::Win32::Foundation::{
    DEVPROPKEY, ERROR_ACCESS_DENIED, ERROR_MORE_DATA, ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_MORE_ITEMS, ERROR_NOT_READY,
    ERROR_WRITE_PROTECT, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const BUFFER: usize = 1024 * 1024;
/// How long to wait for other programs to release the volume.
const PATIENCE: Duration = Duration::from_secs(8);
/// How long to wait for Windows to create the volumes of a stick just plugged in.
const ARRIVAL: Duration = Duration::from_secs(2);

/// Disks in use right now: path -> description. They are not polled, because a hung
/// stick would stop the watch over all ports.
static BUSY: Mutex<Option<HashMap<String, Drive>>> = Mutex::new(None);

fn busy() -> MutexGuard<'static, Option<HashMap<String, Drive>>> {
    BUSY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sends a command to the device; `T` must be a plain C structure.
fn control<T>(file: &File, code: u32, out: Option<&mut T>) -> io::Result<()> {
    let (to, size) = out.map_or((ptr::null_mut(), 0), |t| (ptr::from_mut(t).cast::<c_void>(), mem::size_of::<T>()));
    let mut got = 0;
    // SAFETY: the response buffer has exactly `size` bytes.
    let ok = unsafe {
        DeviceIoControl(file.as_raw_handle(), code, ptr::null(), 0, to, size as u32, &mut got, ptr::null_mut())
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn text(wide: &[u16]) -> String {
    String::from_utf16_lossy(&wide[..wide.iter().position(|c| *c == 0).unwrap_or(wide.len())])
}

fn instance_id(device: u32) -> String {
    let mut buf = [0u16; 400];
    // SAFETY: the buffer length is given in characters.
    unsafe { CM_Get_Device_IDW(device, buf.as_mut_ptr(), buf.len() as u32, 0) };
    text(&buf)
}

/// A string property of a node; the first item is taken from a list of strings.
fn property(node: u32, key: &DEVPROPKEY) -> Option<String> {
    let mut buf = [0u16; 1024];
    let (mut size, mut kind) = (mem::size_of_val(&buf) as u32, 0);
    // SAFETY: the buffer size is given in bytes.
    let r = unsafe { CM_Get_DevNode_PropertyW(node, key, &mut kind, buf.as_mut_ptr().cast(), &mut size, 0) };
    (r == CR_SUCCESS).then(|| text(&buf))
}

/// The physical USB port the disk is connected to. `None` if the disk is not on USB.
fn usb_port(mut device: u32) -> Option<String> {
    for _ in 0..4 {
        let mut parent = 0;
        // SAFETY: `parent` receives the node number.
        if unsafe { CM_Get_Parent(&mut parent, device, 0) } != CR_SUCCESS {
            return None;
        }
        device = parent;
        let id = instance_id(device);
        if id.to_ascii_uppercase().starts_with("USB\\") {
            return Some(property(device, &DEVPKEY_Device_LocationPaths).unwrap_or(id));
        }
    }
    None
}

/// The node's problem code as in Device Manager; 0 if all is well.
fn problem(node: u32) -> Option<u32> {
    let (mut status, mut code) = (0, 0);
    // SAFETY: both parameters receive numbers.
    let r = unsafe { CM_Get_DevNode_Status(&mut status, &mut code, node, 0) };
    (r == CR_SUCCESS).then_some(if status & DN_HAS_PROBLEM != 0 { code } else { 0 })
}

/// Whether the child nodes include anything but disks. This detects optical drives and phones with a driver disk.
fn has_other_children(node: u32) -> bool {
    let mut child = 0;
    // SAFETY: `child` receives the node number.
    let mut found = unsafe { CM_Get_Child(&mut child, node, 0) } == CR_SUCCESS;
    while found {
        let id = instance_id(child).to_ascii_uppercase();
        if !id.split('\\').nth(1).is_some_and(|model| model.starts_with("DISK")) {
            return true;
        }
        let current = child;
        // SAFETY: same as above.
        found = unsafe { CM_Get_Sibling(&mut child, current, 0) } == CR_SUCCESS;
    }
    false
}

/// USB storage devices and devices Windows could not recognize: port -> node.
fn usb_storage() -> io::Result<HashMap<String, u32>> {
    let mut found = HashMap::new();
    for node in usb_nodes()? {
        let id = instance_id(node).to_ascii_uppercase();
        let Some(problem) = problem(node) else { continue };
        // Devices disabled or safely removed by a person are left alone, as are parts of composite devices.
        if matches!(problem, CM_PROB_DISABLED | CM_PROB_HELD_FOR_EJECT) || id.contains("&MI_") {
            continue;
        }
        // Recognition failure: Windows gives a zero vendor and code 43.
        let unknown = id.starts_with("USB\\VID_0000&") && problem == CM_PROB_FAILED_POST_START;
        let storage = property(node, &DEVPKEY_Device_Service)
            .is_some_and(|s| s.eq_ignore_ascii_case("USBSTOR") || s.eq_ignore_ascii_case("UASPStor"));
        if (unknown || storage)
            && !has_other_children(node)
            && let Some(port) = property(node, &DEVPKEY_Device_LocationPaths)
        {
            found.insert(port, node);
        }
    }
    Ok(found)
}

/// All connected USB nodes.
fn usb_nodes() -> io::Result<Vec<u32>> {
    let mut nodes = Vec::new();
    // SAFETY: the device list is released at the end; the structure size is set as the API requires.
    unsafe {
        let set = SetupDiGetClassDevsW(ptr::null(), w!("USB"), ptr::null_mut(), DIGCF_PRESENT | DIGCF_ALLCLASSES);
        if set as isize == INVALID_HANDLE_VALUE as isize {
            return Err(io::Error::last_os_error());
        }
        let mut info: SP_DEVINFO_DATA = mem::zeroed();
        info.cbSize = mem::size_of_val(&info) as u32;
        while SetupDiEnumDeviceInfo(set, nodes.len() as u32, &mut info) != 0 {
            nodes.push(info.DevInst);
        }
        let end = io::Error::last_os_error();
        SetupDiDestroyDeviceInfoList(set);
        if end.raw_os_error() != Some(ERROR_NO_MORE_ITEMS as i32) {
            return Err(end);
        }
    }
    Ok(nodes)
}

pub fn scan() -> io::Result<Scan> {
    survey().map(|(scan, _)| scan)
}

/// A USB scan and the nodes of ports that have storage but no usable disk.
fn survey() -> io::Result<(Scan, HashMap<String, u32>)> {
    let system = system_disks()?;
    // Nodes are taken before disks: a disk appearing in between will not look missing.
    let mut silent = usb_storage()?;
    let mut scan = Scan::default();
    let mut keep = HashSet::new();
    for (path, port) in usb_disks()? {
        let known = busy().as_ref().and_then(|b| b.get(&path).cloned());
        if let Some(drive) = known {
            keep.insert(port.clone());
            scan.drives.push(drive);
        } else if let Ok(file) = OpenOptions::new().access_mode(0).share_mode(SHARE).open(&path) {
            let number = disk_number(&file).ok();
            if number.as_ref().is_none_or(|n| system.contains(n)) {
                keep.insert(port.clone()); // the system disk or an unknown one: neither offered nor woken
            } else {
                match describe(&file, &port) {
                    Ok(drive) => {
                        keep.insert(port.clone());
                        scan.drives.push(drive);
                    }
                    // The storage device reports that there is no medium: an empty card reader.
                    Err(e) if matches!(
                        e.raw_os_error().map(|c| c as u32),
                        None | Some(ERROR_NOT_READY | ERROR_NO_MEDIA_IN_DRIVE)
                    ) =>
                    {
                        scan.empty.insert(port.clone());
                    }
                    Err(_) => {}
                }
            }
        } else {
            keep.insert(port.clone());
        }
        scan.ports.insert(port);
    }
    scan.empty.retain(|port| !keep.contains(port));
    silent.retain(|port, _| !keep.contains(port) && !scan.empty.contains(port));
    scan.ports.extend(silent.keys().cloned());
    scan.silent.extend(silent.keys().cloned());
    Ok((scan, silent))
}

/// Path and port of every disk connected over USB.
fn usb_disks() -> io::Result<Vec<(String, String)>> {
    let mut disks = Vec::new();
    // SAFETY: the device list is released at the end; structure sizes are set as the API requires.
    unsafe {
        let set = SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_DISK, ptr::null(), ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if set as isize == INVALID_HANDLE_VALUE as isize {
            return Err(io::Error::last_os_error());
        }
        let mut item: SP_DEVICE_INTERFACE_DATA = mem::zeroed();
        item.cbSize = mem::size_of_val(&item) as u32;
        let mut index = 0;
        while SetupDiEnumDeviceInterfaces(set, ptr::null(), &GUID_DEVINTERFACE_DISK, index, &mut item) != 0 {
            index += 1;
            let mut info: SP_DEVINFO_DATA = mem::zeroed();
            info.cbSize = mem::size_of_val(&info) as u32;
            let mut buf = [0u32; 1024];
            let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let size = mem::size_of_val(&buf) as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &item, detail, size, ptr::null_mut(), &mut info) == 0 {
                continue;
            }
            let Some(port) = usb_port(info.DevInst) else { continue };
            let start = mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
            let path = slice::from_raw_parts(buf.as_ptr().cast::<u8>().add(start).cast::<u16>(), (size as usize - start) / 2);
            disks.push((text(path), port));
        }
        let end = io::Error::last_os_error();
        SetupDiDestroyDeviceInfoList(set);
        // An incomplete list would look as if sticks had been pulled out.
        if end.raw_os_error() != Some(ERROR_NO_MORE_ITEMS as i32) {
            return Err(end);
        }
    }
    Ok(disks)
}

/// Disks Windows itself runs from: it can run from USB too.
/// If they cannot be determined, that is an error and no disk is offered.
fn system_disks() -> io::Result<Vec<String>> {
    #[repr(C)]
    struct Extents {
        count: u32,
        items: [DISK_EXTENT; 32],
    }
    let mut dir = [0u16; 260];
    // SAFETY: the buffer length is given in characters.
    if unsafe { GetSystemWindowsDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let letter: String = text(&dir).chars().take(2).collect();
    let volume = OpenOptions::new().access_mode(0).share_mode(SHARE).open(format!(r"\\.\{letter}"))?;
    let mut extents = Extents { count: 0, items: [DISK_EXTENT::default(); 32] };
    match control(&volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, Some(&mut extents)) {
        Err(e) if e.raw_os_error() != Some(ERROR_MORE_DATA as i32) => return Err(e),
        _ => {}
    }
    let count = extents.count as usize;
    if count == 0 || count > extents.items.len() {
        return Err(io::Error::other(tr!("Не вдалося визначити системний диск", "Could not find out which disk is the system one")));
    }
    Ok(extents.items[..count].iter().map(|e| format!("PhysicalDrive{}", e.DiskNumber)).collect())
}

fn disk_number(file: &File) -> io::Result<String> {
    // SAFETY: a zero value is valid for a C structure.
    let mut number: STORAGE_DEVICE_NUMBER = unsafe { mem::zeroed() };
    control(file, IOCTL_STORAGE_GET_DEVICE_NUMBER, Some(&mut number))?;
    Ok(format!("PhysicalDrive{}", number.DeviceNumber))
}

fn describe(file: &File, port: &str) -> io::Result<Drive> {
    let id = disk_number(file)?;
    // SAFETY: a zero value is valid for a C structure.
    let mut geometry: DISK_GEOMETRY_EX = unsafe { mem::zeroed() };
    control(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, Some(&mut geometry))?;
    if geometry.DiskSize <= 0 {
        return Err(io::Error::other(tr!("немає носія", "no medium")));
    }
    Ok(Drive {
        id,
        port: port.into(),
        size: geometry.DiskSize as u64,
        sector: geometry.Geometry.BytesPerSector,
        writable: control::<u32>(file, IOCTL_DISK_IS_WRITABLE, None)
            .err()
            .is_none_or(|e| e.raw_os_error() != Some(ERROR_WRITE_PROTECT as i32)),
    })
}

/// Locked and dismounted volumes: the path and the handle that holds the lock.
type Volumes = Vec<(String, File)>;

/// Locks and dismounts the disk's volumes not locked yet, so that Windows allows raw writing.
fn lock_volumes(disk: u32, locked: &mut Volumes) -> io::Result<()> {
    let mut name = [0u16; 260];
    // SAFETY: the name buffer has the given length; the search is closed.
    unsafe {
        let find = FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32);
        if find == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let result = loop {
            if let Err(e) = lock_volume(text(&name).trim_end_matches('\\'), disk, locked) {
                break Err(e);
            }
            if FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) == 0 {
                break Ok(());
            }
        };
        FindVolumeClose(find);
        result
    }
}

fn lock_volume(path: &str, disk: u32, locked: &mut Volumes) -> io::Result<()> {
    if locked.iter().any(|(p, _)| p == path) {
        return Ok(());
    }
    let Ok(probe) = OpenOptions::new().access_mode(0).share_mode(SHARE).open(path) else { return Ok(()) };
    // SAFETY: a zero value is valid for a C structure.
    let mut number: STORAGE_DEVICE_NUMBER = unsafe { mem::zeroed() };
    let on_disk = control(&probe, IOCTL_STORAGE_GET_DEVICE_NUMBER, Some(&mut number)).is_ok();
    drop(probe);
    if !on_disk || number.DeviceType != FILE_DEVICE_DISK || number.DeviceNumber != disk {
        return Ok(());
    }
    let started = Instant::now();
    let volume = loop {
        let volume = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(SHARE)
            .open(path)
            .and_then(|v| control::<u32>(&v, FSCTL_LOCK_VOLUME, None).map(|()| v));
        match volume {
            Ok(v) => break v,
            Err(e) if started.elapsed() > PATIENCE => {
                return Err(io::Error::new(e.kind(), tr!("Флешку тримає інша програма", "Another program is using the stick")));
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    };
    control::<u32>(&volume, FSCTL_DISMOUNT_VOLUME, None)?;
    locked.push((path.into(), volume));
    Ok(())
}

/// Stops and restarts one device, like "devcon restart". It is not marked as disabled.
fn restart(node: u32) -> io::Result<()> {
    let id: Vec<u16> = instance_id(node).encode_utf16().chain([0]).collect();
    // SAFETY: the device list is released at the end; structure sizes are set as the API requires.
    let result = unsafe {
        let set = SetupDiCreateDeviceInfoList(ptr::null(), ptr::null_mut());
        if set as isize == INVALID_HANDLE_VALUE as isize {
            return Err(io::Error::last_os_error());
        }
        let mut info: SP_DEVINFO_DATA = mem::zeroed();
        info.cbSize = mem::size_of_val(&info) as u32;
        let mut change: SP_PROPCHANGE_PARAMS = mem::zeroed();
        change.ClassInstallHeader.cbSize = mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32;
        change.ClassInstallHeader.InstallFunction = DIF_PROPERTYCHANGE;
        change.StateChange = DICS_PROPCHANGE;
        change.Scope = DICS_FLAG_CONFIGSPECIFIC;
        let mut params: SP_DEVINSTALL_PARAMS_W = mem::zeroed();
        params.cbSize = mem::size_of_val(&params) as u32;
        let size = mem::size_of_val(&change) as u32;
        let done = SetupDiOpenDeviceInfoW(set, id.as_ptr(), ptr::null_mut(), 0, &mut info) != 0
            && SetupDiSetClassInstallParamsW(set, &info, ptr::from_ref(&change).cast(), size) != 0
            && SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set, &info) != 0
            && SetupDiGetDeviceInstallParamsW(set, &info, &mut params) != 0;
        let result = if !done {
            Err(io::Error::last_os_error())
        } else if params.Flags & (DI_NEEDREBOOT | DI_NEEDRESTART) != 0 {
            Err(io::Error::other(tr!("Пристрій зайнятий, Windows не дала його перезапустити", "The device is busy, Windows did not let it restart")))
        } else {
            Ok(())
        };
        SetupDiDestroyDeviceInfoList(set);
        result
    };
    // Safeguard: the device was enabled before the restart and must stay so.
    for _ in 0..10 {
        if problem(node) != Some(CM_PROB_DISABLED) {
            return result;
        }
        // SAFETY: the node was found just now.
        unsafe { CM_Enable_DevNode(node, 0) };
        thread::sleep(Duration::from_millis(200));
    }
    Err(io::Error::other(tr!("Пристрій лишився вимкненим. Увімкни його в Диспетчері пристроїв", "The device was left disabled. Enable it in Device Manager")))
}

pub struct Session;

impl Session {
    pub fn start() -> io::Result<Self> {
        Ok(Self)
    }

    pub fn open(&self, drive: &Drive) -> io::Result<Box<dyn Device>> {
        // The PhysicalDriveN number may already belong to another disk. So the disk is found by port,
        // opened by device path and checked through the same handle that will be used for writing.
        let mut found = None;
        for (path, port) in usb_disks()? {
            if port != drive.port {
                continue;
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(SHARE)
                .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH)
                .open(&path);
            if let Ok(file) = file
                && describe(&file, &port).is_ok_and(|now| now == *drive)
            {
                found = Some((path, file));
                break;
            }
        }
        let (path, file) = found.ok_or_else(|| io::Error::other(tr!("Флешку замінено або витягнуто", "The stick was replaced or removed")))?;
        if system_disks()?.contains(&drive.id) {
            return Err(io::Error::other(tr!("Це системний диск", "This is the system disk")));
        }
        let number = drive.id.trim_start_matches("PhysicalDrive").parse().map_err(io::Error::other)?;
        let mut volumes = Volumes::new();
        let started = Instant::now();
        loop {
            lock_volumes(number, &mut volumes)?;
            if !volumes.is_empty() || started.elapsed() > ARRIVAL {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        busy().get_or_insert_default().insert(path.clone(), drive.clone());
        Ok(Box::new(Raw { file, volumes, buffer: Aligned::new(), number, path }))
    }

    pub fn revive(&self, port: &str) -> io::Result<()> {
        let mut result = Ok(());
        for _ in 0..3 {
            // Check again every time: the disk may have appeared, or the port may hold another device.
            let Some(node) = survey()?.1.remove(port) else { return Ok(()) };
            result = restart(node);
            if result.is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(300));
        }
        // The restart failed: ask the hub to look at its ports again.
        let Some(node) = survey()?.1.remove(port) else { return Ok(()) };
        let mut hub = 0;
        // SAFETY: `hub` receives the node number.
        let asked = unsafe {
            CM_Get_Parent(&mut hub, node, 0) == CR_SUCCESS
                && CM_Reenumerate_DevNode(hub, CM_REENUMERATE_NORMAL) == CR_SUCCESS
        };
        if asked { Ok(()) } else { result }
    }

    pub fn eject(&self, drive: &Drive, dev: Option<Box<dyn Device>>) -> io::Result<()> {
        // Without `dev` the disk number may already belong to another disk.
        if dev.is_none() && !scan()?.drives.contains(drive) {
            return Ok(());
        }
        // Eject while the volumes are still locked so that Windows writes nothing more. The disk number
        // cannot go to another disk while `dev` is open. The command only stops the medium:
        // the device itself stays in the list until it is pulled out.
        let mut result = Ok(());
        for attempt in 0..4 {
            thread::sleep(Duration::from_millis(400 * attempt));
            result = OpenOptions::new()
                .read(true)
                .share_mode(SHARE)
                .open(format!(r"\\.\{}", drive.id))
                .and_then(|file| control::<u32>(&file, IOCTL_STORAGE_EJECT_MEDIA, None));
            // Without `dev` nothing holds the disk number, so there is no second try.
            if result.is_ok() || dev.is_none() {
                break;
            }
        }
        drop(dev);
        result
    }
}

/// Writing past the cache needs a sector-aligned buffer.
struct Aligned(*mut u8);

// SAFETY: the buffer belongs to this value only.
unsafe impl Send for Aligned {}

impl Aligned {
    fn layout() -> Layout {
        Layout::from_size_align(BUFFER, 4096).expect("constant size")
    }
    fn new() -> Self {
        // SAFETY: the size is not zero.
        let p = unsafe { alloc_zeroed(Self::layout()) };
        if p.is_null() {
            handle_alloc_error(Self::layout());
        }
        Self(p)
    }
    fn get(&mut self) -> &mut [u8] {
        // SAFETY: the memory is allocated for BUFFER bytes and filled with zeros.
        unsafe { slice::from_raw_parts_mut(self.0, BUFFER) }
    }
}

impl Drop for Aligned {
    fn drop(&mut self) {
        // SAFETY: the same layout as in the allocation.
        unsafe { dealloc(self.0, Self::layout()) }
    }
}

struct Raw {
    // The order matters: the disk is closed before the volumes are unlocked.
    file: File,
    volumes: Volumes,
    buffer: Aligned,
    number: u32,
    path: String,
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(b) = busy().as_mut() {
            b.remove(&self.path);
        }
    }
}

impl Device for Raw {
    fn read_at(&mut self, mut offset: u64, buf: &mut [u8]) -> io::Result<()> {
        for part in buf.chunks_mut(BUFFER) {
            let from = &mut self.buffer.get()[..part.len()];
            if self.file.seek_read(from, offset)? != part.len() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            part.copy_from_slice(from);
            offset += part.len() as u64;
        }
        Ok(())
    }
    fn write_at(&mut self, mut offset: u64, buf: &[u8]) -> io::Result<()> {
        for part in buf.chunks(BUFFER) {
            let to = &mut self.buffer.get()[..part.len()];
            to.copy_from_slice(part);
            let started = Instant::now();
            let written = loop {
                match self.file.seek_write(to, offset) {
                    // Windows mounted a volume after opening: lock it and try again.
                    Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) && started.elapsed() < PATIENCE => {
                        lock_volumes(self.number, &mut self.volumes)?;
                        thread::sleep(Duration::from_millis(100));
                    }
                    other => break other?,
                }
            };
            if written != part.len() {
                return Err(io::ErrorKind::WriteZero.into());
            }
            offset += part.len() as u64;
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}
