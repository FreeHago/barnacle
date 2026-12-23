//! macOS. Only an administrator may open /dev/rdiskN, so a small helper process
//! (the same file with `--helper`) asks for the password once per launch and passes
//! the open disks over a socket. Everything else runs with ordinary rights.
use super::{Drive, Scan, ioreg};
use crate::console;
use crate::disk::Device;
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, Once, OnceLock, mpsc};
use std::time::{Duration, Instant};
use std::{ptr, thread};

pub fn scan() -> io::Result<Scan> {
    let out = Command::new("/usr/sbin/ioreg").args(["-a", "-l", "-r", "-c", "IOUSBHostDevice"]).output()?;
    if !out.status.success() {
        return Err(io::Error::other(tr!("Не вдалося прочитати список USB-пристроїв", "Could not read the list of USB devices")));
    }
    let scan = ioreg::parse(&out.stdout, &system_disk()?)?;
    // Forget an ejected disk: its number will go to another stick.
    if let Some(known) = &mut *KNOWN.lock().unwrap_or_else(|e| e.into_inner()) {
        known.retain(|id| scan.drives.iter().any(|d| d.id == *id));
    }
    Ok(scan)
}

/// The disk the system runs from (disk3 for /dev/disk3s1s1). It must not be touched even if it is on USB.
fn system_disk() -> io::Result<String> {
    // SAFETY: the buffer has the right type; the kernel terminates the name with a zero.
    let from = unsafe {
        let mut info: libc::statfs = mem::zeroed();
        if libc::statfs(c"/".as_ptr(), &mut info) != 0 {
            return Err(io::Error::last_os_error());
        }
        CStr::from_ptr(info.f_mntfromname.as_ptr()).to_string_lossy().into_owned()
    };
    from.strip_prefix("/dev/disk")
        .map(|rest| rest.chars().take_while(char::is_ascii_digit).collect::<String>())
        .filter(|number| !number.is_empty())
        .map(|number| format!("disk{number}"))
        .ok_or_else(|| io::Error::other(tr!("Не вдалося визначити системний диск", "Could not find out which disk is the system one")))
}

/// Disks connected before the start: automounting them is not blocked.
static KNOWN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Connection to the helper process: the password is asked once per program launch.
static HELPER: OnceLock<Mutex<Option<UnixStream>>> = OnceLock::new();

pub struct Session;

impl Session {
    pub fn start() -> io::Result<Self> {
        let helper = HELPER.get_or_init(Mutex::default);
        {
            let mut helper = helper.lock().unwrap_or_else(|e| e.into_inner());
            if helper.is_none() {
                *helper = Some(launch_helper()?);
                console::good(tr!("macOS: доступ адміністратора отримано", "macOS: administrator access granted"));
            }
        }
        let known = scan()?.drives.into_iter().map(|d| d.id).collect();
        *KNOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(known);
        block_automount();
        Ok(Self)
    }

    pub fn open(&self, drive: &Drive) -> io::Result<Box<dyn Device>> {
        let started = Instant::now();
        loop {
            let e = match self.request(&describe(drive)) {
                Ok(Some(file)) => return Ok(Box::new(Raw(file))),
                Ok(None) => return Err(io::Error::other(tr!("Допоміжний процес не передав диск", "The helper process did not pass the disk"))),
                Err(e) => e,
            };
            match e.raw_os_error() {
                // The disk is mounted, or the system is still reading it after plugging in.
                // Unmount only here: the helper has just confirmed that this is the same stick.
                Some(libc::EBUSY) if started.elapsed() < Duration::from_secs(10) => {
                    console::info(trf!("macOS: {} зайнятий системою, відключаю його", "macOS: {} is in use by the system, unmounting it", drive.id));
                    diskutil(&["unmountDisk", "force", &drive.id]);
                    thread::sleep(Duration::from_millis(150));
                }
                Some(libc::EPERM) => {
                    return Err(io::Error::new(
                        e.kind(),
                        tr!(
                            "macOS заборонила доступ. Дозволь Barnacle знімні томи: \
                             Системні параметри → Приватність і безпека → Файли та папки",
                            "macOS denied access. Allow removable volumes for Barnacle: \
                             System Settings → Privacy & Security → Files & Folders"
                        ),
                    ));
                }
                Some(libc::ENODEV) => return Err(io::Error::new(e.kind(), tr!("Флешку вже витягнуто", "The stick is already removed"))),
                _ => return Err(io::Error::new(e.kind(), trf!("Немає доступу до флешки: {e}", "No access to the stick: {e}"))),
            }
        }
    }

    fn request(&self, line: &str) -> io::Result<Option<File>> {
        let mut guard = HELPER.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
        let stream = guard.as_mut().ok_or_else(|| io::Error::other(tr!("немає прав адміністратора", "no administrator rights")))?;
        let result = writeln!(stream, "{line}").and_then(|()| receive(stream));
        match result {
            Ok(Ok(file)) => Ok(file),
            Ok(Err(code)) => Err(io::Error::from_raw_os_error(code)),
            Err(e) => {
                *guard = None; // the helper is gone, the next start will launch a new one
                Err(e)
            }
        }
    }

    pub fn revive(&self, port: &str) -> io::Result<()> {
        match self.request(&format!("{REVIVE}{port}")) {
            Ok(_) => Ok(()),
            Err(e) => Err(match e.raw_os_error() {
                Some(libc::ENODEV) => io::Error::new(e.kind(), tr!("флешка вже прокинулась або витягнута", "the stick has already woken up or was removed")),
                Some(libc::EBUSY) => io::Error::new(e.kind(), tr!("попередня спроба ще триває", "the previous attempt is still running")),
                // IOKit codes are negative, unlike the usual ones.
                Some(code) if code < 0 => io::Error::other(trf!("macOS відмовила, код {code:#x}", "macOS refused, code {code:#x}")),
                _ => e,
            }),
        }
    }

    pub fn eject(&self, drive: &Drive, dev: Option<Box<dyn Device>>) -> io::Result<()> {
        drop(dev);
        for attempt in 0..5 {
            // Look again every time: if the stick is already pulled out, another disk may have this number.
            match scan() {
                Ok(s) if !s.drives.contains(drive) => return Ok(()),
                Ok(_) if attempt < 4 => diskutil(&["eject", &drive.id]),
                _ => {}
            }
            // The system may still be reading the disk after writing, then it takes more than one try.
            thread::sleep(Duration::from_millis(300 * attempt));
        }
        Err(io::Error::other(tr!("macOS не відпускає диск", "macOS does not release the disk")))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        *KNOWN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn diskutil(args: &[&str]) {
    let _ = Command::new("/usr/sbin/diskutil").args(args).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Whether a partition (disk4s1) belongs to a disk (disk4).
fn belongs(part: &str, disk: &str) -> bool {
    part.strip_prefix(disk).is_some_and(|rest| rest.is_empty() || rest.starts_with('s'))
}

struct Raw(File);

impl Device for Raw {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(buf, offset)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.0.write_all_at(buf, offset)
    }
    fn flush(&mut self) -> io::Result<()> {
        const DKIOCSYNCHRONIZECACHE: libc::c_ulong = 0x2000_6416;
        // SAFETY: a call without arguments on an open disk.
        if unsafe { libc::ioctl(self.0.as_raw_fd(), DKIOCSYNCHRONIZECACHE) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            // Many sticks have no cache of their own and do not know this command.
            Some(libc::ENOTTY | libc::ENOTSUP | libc::EINVAL) => Ok(()),
            _ => Err(e),
        }
    }
}

// ---- Helper process ----

fn launch_helper() -> io::Result<UnixStream> {
    let dir = std::env::temp_dir().join(format!("barnacle-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::DirBuilder::new().mode(0o700).create(&dir)?; // other users' processes cannot get in here
    let path = dir.join("s");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let mut result = Err(io::Error::other(tr!("ще не запущено", "not started yet")));
    if passwordless() == Some(true) {
        let child = Command::new("/usr/bin/sudo")
            .args(["-n", HELPER_FILE, "--helper"])
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        result = wait_for_helper(&listener, child);
        if result.is_err() {
            console::error(tr!("macOS: запуск без пароля не вдався, питаю пароль", "macOS: starting without a password failed, asking for it"));
        }
    }
    if result.is_err() {
        console::info(tr!("macOS: чекаю на пароль адміністратора", "macOS: waiting for the administrator password"));
        let exe = std::env::current_exe()?;
        let child = as_admin(&[exe.as_os_str(), "--helper".as_ref(), path.as_os_str()], tr!("Barnacle потрібен доступ до запису на флешки.", "Barnacle needs access to write to USB sticks."))
            .spawn()?;
        result = wait_for_helper(&listener, child);
    }
    let _ = fs::remove_dir_all(&dir);
    result
}

/// Waits until the helper connects, or until it exits with nothing.
fn wait_for_helper(listener: &UnixListener, mut child: Child) -> io::Result<UnixStream> {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                thread::spawn(move || child.wait());
                return Ok(stream);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if child.try_wait()?.is_some() {
                    return Err(io::Error::other(tr!("Без пароля адміністратора писати на флешки не можна", "Writing to sticks is not possible without the administrator password")));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// A command macOS runs after the administrator password is entered.
fn as_admin(command: &[&OsStr], prompt: &str) -> Command {
    let mut osascript = Command::new("/usr/bin/osascript");
    osascript
        .args([
            "-e", "on run argv",
            "-e", "set theCommand to \"\"",
            "-e", "repeat with i from 2 to count of argv",
            "-e", "set theCommand to theCommand & quoted form of (item i of argv) & \" \"",
            "-e", "end repeat",
            "-e", "do shell script theCommand with prompt (item 1 of argv) with administrator privileges",
            "-e", "end run",
        ])
        .arg(prompt)
        .args(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    osascript
}

/// A copy of the program that may run without a password. The number in the name must be increased
/// when the helper protocol changes: then the old copy is not used.
const HELPER_FILE: &str = "/Library/PrivilegedHelperTools/barnacle-helper-1";
const RULE_FILE: &str = "/etc/sudoers.d/barnacle";

/// Whether working without a password is allowed.
pub fn passwordless() -> Option<bool> {
    let by_root = |path| fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.uid() == 0);
    Some(by_root(HELPER_FILE) && by_root(RULE_FILE))
}

/// Turns working without a password on or off. This itself asks for the password one last time.
pub fn set_passwordless(on: bool) -> io::Result<()> {
    let script = include_str!("../../packaging/macos/passwordless.sh");
    let exe = std::env::current_exe()?;
    // SAFETY: a call without arguments that cannot fail.
    let uid = unsafe { libc::getuid() }.to_string();
    let mut command: Vec<&OsStr> = vec!["/bin/sh".as_ref(), "-c".as_ref(), script.as_ref(), "sh".as_ref()];
    if on {
        command.extend::<[&OsStr; 4]>(["on".as_ref(), exe.as_os_str(), uid.as_ref(), HELPER_FILE.as_ref()]);
    } else {
        command.push("off".as_ref());
    }
    let prompt = if on {
        tr!("Barnacle більше не питатиме пароль перед записом флешок.", "Barnacle will no longer ask for a password before writing sticks.")
    } else {
        tr!("Barnacle знову питатиме пароль перед записом флешок.", "Barnacle will ask for a password before writing sticks again.")
    };
    let done = as_admin(&command, prompt).status()?.success();
    if done && passwordless() == Some(on) { Ok(()) } else { Err(io::Error::other(tr!("скасовано або macOS відмовила", "cancelled, or macOS refused"))) }
}

/// Start of a reconnect request; the port follows.
const REVIVE: &str = "revive ";
/// Ports being reconnected right now (in the helper process).
static REVIVING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Runs as administrator. Opens only whole USB disks, reconnects only
/// storage devices without a disk, and exits together with the program.
pub fn helper(socket: &str) -> io::Result<()> {
    let stream = UnixStream::connect(socket)?;
    for line in BufReader::new(stream.try_clone()?).lines() {
        let line = line?;
        let file = match line.strip_prefix(REVIVE) {
            Some(port) => revive_port(port).map(|()| None),
            None => open_usb(&line).map(Some),
        };
        let reply = file.as_ref().map(|f| f.as_ref().map(File::as_raw_fd));
        send(&stream, reply.map_err(|e| e.raw_os_error().unwrap_or(libc::EIO)))?;
    }
    Ok(())
}

/// Request line: name, port and size. The name alone is not enough because disk numbers are reused.
fn describe(drive: &Drive) -> String {
    format!("{} {} {}", drive.id, drive.port, drive.size)
}

fn open_usb(request: &str) -> io::Result<File> {
    let find = || -> io::Result<Drive> {
        let drives = scan()?.drives;
        drives.into_iter().find(|d| describe(d) == request).ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))
    };
    let drive = find()?;
    if reviving(|ports| ports.contains(&drive.port)) {
        return Err(io::Error::from_raw_os_error(libc::EBUSY)); // the program will try again
    }
    let file = File::options().read(true).write(true).open(format!("/dev/r{}", drive.id))?;
    // While the file is open, the kernel does not give this number to another disk. So the second check
    // guarantees that the disk was not swapped between finding and opening it.
    find()?;
    Ok(file)
}

fn reviving<T>(f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    f(REVIVING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
}

fn revive_port(port: &str) -> io::Result<()> {
    if !scan()?.silent.contains(port) {
        return Err(io::Error::from_raw_os_error(libc::ENODEV));
    }
    let location = u32::from_str_radix(port, 16).map_err(io::Error::other)?;
    if !reviving(|ports| ports.insert(port.into())) {
        return Err(io::Error::from_raw_os_error(libc::EBUSY));
    }
    let (done, result) = mpsc::channel();
    let port = port.to_string();
    thread::spawn(move || {
        let code = reenumerate(location);
        reviving(|ports| ports.remove(&port));
        let _ = done.send(code);
    });
    // A hung stick must not delay the others: the reset continues in the background.
    match result.recv_timeout(Duration::from_secs(2)) {
        Ok(code) if code != 0 => Err(io::Error::from_raw_os_error(code)),
        _ => Ok(()),
    }
}

const FD_SIZE: u32 = mem::size_of::<RawFd>() as u32;

/// Message: 4 bytes of the error code (0 = success) and, if requested, the open file.
fn send(stream: &UnixStream, file: Result<Option<RawFd>, i32>) -> io::Result<()> {
    let mut code = file.err().unwrap_or(0).to_ne_bytes();
    let mut control = [0u64; 4];
    // SAFETY: all pointers refer to local buffers that live until the end of the call.
    let sent = unsafe {
        let mut iov = libc::iovec { iov_base: code.as_mut_ptr().cast(), iov_len: code.len() };
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if let Ok(Some(fd)) = file {
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(FD_SIZE);
            let head = libc::CMSG_FIRSTHDR(&msg);
            (*head).cmsg_level = libc::SOL_SOCKET;
            (*head).cmsg_type = libc::SCM_RIGHTS;
            (*head).cmsg_len = libc::CMSG_LEN(FD_SIZE);
            ptr::write_unaligned(libc::CMSG_DATA(head).cast::<RawFd>(), fd);
        }
        libc::sendmsg(stream.as_raw_fd(), &msg, 0)
    };
    if sent < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn receive(stream: &UnixStream) -> io::Result<Result<Option<File>, i32>> {
    let mut code = [0u8; 4];
    let mut control = [0u64; 4];
    // SAFETY: as in `send`; the received descriptor is owned by `File` right away.
    unsafe {
        let mut iov = libc::iovec { iov_base: code.as_mut_ptr().cast(), iov_len: code.len() };
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = mem::size_of_val(&control) as u32;
        let n = libc::recvmsg(stream.as_raw_fd(), &mut msg, 0);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n != 4 {
            return Err(io::Error::other(tr!("допоміжний процес завершився", "the helper process has exited")));
        }
        let code = i32::from_ne_bytes(code);
        if code != 0 {
            return Ok(Err(code));
        }
        let head = libc::CMSG_FIRSTHDR(&msg);
        if head.is_null() || (*head).cmsg_type != libc::SCM_RIGHTS {
            return Ok(Ok(None));
        }
        let fd = ptr::read_unaligned(libc::CMSG_DATA(head).cast::<RawFd>());
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        Ok(Ok(Some(File::from_raw_fd(fd))))
    }
}

type Ref = *const c_void;
const UTF8: u32 = 0x0800_0100;

// ---- Reconnecting a stick whose disk did not appear ----

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> Ref;
    fn IOServiceGetMatchingServices(port: u32, matching: Ref, found: *mut u32) -> i32;
    fn IOIteratorNext(iterator: u32) -> u32;
    fn IOObjectRelease(object: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: Ref, allocator: Ref, options: u32) -> Ref;
}

#[link(name = "IOUSBHost", kind = "framework")]
unsafe extern "C" {
    #[link_name = "OBJC_CLASS_$_IOUSBHostDevice"]
    static USB_DEVICE_CLASS: c_void;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> Ref;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// The device in the port with this locationID, or 0.
fn find_device(location: u32) -> u32 {
    // SAFETY: IOServiceGetMatchingServices consumes the dictionary, the rest is released here.
    unsafe {
        let mut found = 0;
        if IOServiceGetMatchingServices(0, IOServiceMatching(c"IOUSBHostDevice".as_ptr()), &mut found) != 0 {
            return 0;
        }
        let key = CFStringCreateWithCString(ptr::null(), c"locationID".as_ptr(), UTF8);
        let mut result = 0;
        loop {
            let device = IOIteratorNext(found);
            if device == 0 {
                break;
            }
            let value = IORegistryEntryCreateCFProperty(device, key, ptr::null(), 0);
            let mut number = 0i64;
            if !value.is_null() {
                const SINT64: isize = 4;
                CFNumberGetValue(value, SINT64, (&raw mut number).cast());
                CFRelease(value);
            }
            if number as u32 == location {
                result = device;
                break;
            }
            IOObjectRelease(device);
        }
        CFRelease(key);
        IOObjectRelease(found);
        result
    }
}

/// The same as pulling out and plugging in: drivers stop and the device is recognized anew.
/// Returns 0 or an IOKit error code. Only an administrator may capture a device.
fn reenumerate(location: u32) -> i32 {
    type Init = unsafe extern "C" fn(Ref, Ref, u32, usize, Ref, *mut Ref, Ref) -> Ref;
    type Reset = unsafe extern "C" fn(Ref, Ref, *mut Ref) -> i8;
    type Plain = unsafe extern "C" fn(Ref, Ref) -> Ref;
    type Code = unsafe extern "C" fn(Ref, Ref) -> isize;
    const CAPTURE: usize = 1; // IOUSBHostObjectInitOptionsDeviceCapture
    const NO_DEVICE: i32 = 0xE000_02C0_u32 as i32; // kIOReturnNoDevice
    const ERROR: i32 = 0xE000_02BC_u32 as i32; // kIOReturnError

    let device = find_device(location);
    if device == 0 {
        return NO_DEVICE;
    }
    // SAFETY: the call types match IOUSBHostObject.h and IOUSBHostDevice.h.
    // `device` is not released: according to the documentation the object holds and releases it.
    unsafe {
        let send = objc_msgSend as unsafe extern "C" fn();
        let plain: Plain = mem::transmute(send);
        let pool = objc_autoreleasePoolPush();
        let code = |error: Ref| {
            if error.is_null() {
                return ERROR;
            }
            let code: Code = mem::transmute(send);
            match code(error, sel_registerName(c"code".as_ptr())) as i32 {
                0 => ERROR,
                code => code,
            }
        };
        let mut error: Ref = ptr::null();
        let init: Init = mem::transmute(send);
        let object = init(
            plain(&raw const USB_DEVICE_CLASS, sel_registerName(c"alloc".as_ptr())),
            sel_registerName(c"initWithIOService:options:queue:error:interestHandler:".as_ptr()),
            device,
            CAPTURE,
            ptr::null(),
            &mut error,
            ptr::null(),
        );
        let result = if object.is_null() {
            code(error)
        } else {
            let reset: Reset = mem::transmute(send);
            let ok = reset(object, sel_registerName(c"resetWithError:".as_ptr()), &mut error) != 0;
            let result = if ok { 0 } else { code(error) };
            // Returns the device to the system even if the reset failed.
            plain(object, sel_registerName(c"destroy".as_ptr()));
            plain(object, sel_registerName(c"release".as_ptr()));
            result
        };
        objc_autoreleasePoolPop(pool);
        result
    }
}

// ---- Blocking automount of new sticks ----
// An unmounted stick is ready for writing sooner, and macOS does not create service files on it.

#[link(name = "DiskArbitration", kind = "framework")]
unsafe extern "C" {
    fn DASessionCreate(allocator: Ref) -> Ref;
    fn DASessionScheduleWithRunLoop(session: Ref, run_loop: Ref, mode: Ref);
    fn DARegisterDiskMountApprovalCallback(
        session: Ref,
        matching: Ref,
        callback: extern "C" fn(Ref, *mut c_void) -> Ref,
        context: *mut c_void,
    );
    fn DADiskGetBSDName(disk: Ref) -> *const c_char;
    fn DADiskCopyDescription(disk: Ref) -> Ref;
    fn DADissenterCreate(allocator: Ref, status: i32, reason: Ref) -> Ref;
    static kDADiskDescriptionDeviceProtocolKey: Ref;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopRun();
    fn CFRelease(object: Ref);
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> u8;
    fn CFEqual(a: Ref, b: Ref) -> u8;
    static kCFRunLoopDefaultMode: Ref;
}

extern "C" fn approve_mount(disk: Ref, _: *mut c_void) -> Ref {
    const NOT_PERMITTED: i32 = 0xF8DA_0008_u32 as i32;
    // SAFETY: `disk` is valid during the call; created objects are released right here.
    unsafe {
        let name = DADiskGetBSDName(disk);
        if name.is_null() {
            return ptr::null();
        }
        let name = CStr::from_ptr(name).to_string_lossy();
        let known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        match &*known {
            Some(known) if !known.iter().any(|d| belongs(&name, d)) => {}
            _ => return ptr::null(),
        }
        let info = DADiskCopyDescription(disk);
        if info.is_null() {
            return ptr::null();
        }
        let usb = CString::new("USB").expect("no zeros");
        let usb = CFStringCreateWithCString(ptr::null(), usb.as_ptr(), UTF8);
        let protocol = CFDictionaryGetValue(info, kDADiskDescriptionDeviceProtocolKey);
        let is_usb = !protocol.is_null() && CFEqual(protocol, usb) != 0;
        CFRelease(usb);
        CFRelease(info);
        if is_usb { DADissenterCreate(ptr::null(), NOT_PERMITTED, ptr::null()) } else { ptr::null() }
    }
}

fn block_automount() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        thread::spawn(|| {
            // SAFETY: the session lives as long as this thread, that is, until the program ends.
            unsafe {
                let session = DASessionCreate(ptr::null());
                if session.is_null() {
                    return;
                }
                DARegisterDiskMountApprovalCallback(session, ptr::null(), approve_mount, ptr::null_mut());
                DASessionScheduleWithRunLoop(session, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode);
                CFRunLoopRun();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_names() {
        assert!(belongs("disk4s1", "disk4") && belongs("disk4", "disk4"));
        assert!(!belongs("disk40s1", "disk4") && !belongs("disk5s1", "disk4"));
    }
}
