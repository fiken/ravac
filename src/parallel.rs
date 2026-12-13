//! Parallel compilation with `fork()`. Children compile disjoint sets of source files from a
//! copy-on-write snapshot. A file is clean if compilation left nothing to report or affect the
//! result. Children write clean files immediately and keep or remove them when the parent decides
//! the build outcome. The parent visits units in serial order, waits for each result and compiles
//! dirty files itself to preserve diagnostics and output.

use std::path::Path;

/// Serial write order (group, position, part number).
pub type Order = (u8, u64, u8);

/// Numeric encoding of `Order` preserving its ordering.
pub fn key((group, position, sub): Order) -> u64 {
    (u64::from(group) << 62) | (position.min((1 << 54) - 1) << 8) | u64::from(sub)
}

static IN_CHILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True in a forked child, where writes to inherited tables should be avoided.
pub fn in_child() -> bool {
    IN_CHILD.load(std::sync::atomic::Ordering::Relaxed)
}

static FORK_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called by the original main thread once it either will do nothing but join the compiler thread or
/// is about to run the compiler itself.
pub fn allow_fork() {
    FORK_ALLOWED.store(true, std::sync::atomic::Ordering::Release);
}

/// An `Rc` that a forked child clones and drops without touching its reference count on an
/// inherited page. The child never frees its contents.
pub struct Inherited<T>(std::mem::ManuallyDrop<std::rc::Rc<T>>);

impl<T> Inherited<T> {
    pub fn new(value: T) -> Self {
        Self(std::mem::ManuallyDrop::new(std::rc::Rc::new(value)))
    }
}

impl<T: Default> Default for Inherited<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> Clone for Inherited<T> {
    fn clone(&self) -> Self {
        if in_child() {
            // SAFETY: the child never increments or decrements the count. The contents live until
            // process exit.
            Self(unsafe { std::ptr::read(&self.0) })
        } else {
            Self(self.0.clone())
        }
    }
}

impl<T> Drop for Inherited<T> {
    fn drop(&mut self) {
        if !in_child() {
            // SAFETY: dropped exactly once, here.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.0) };
        }
    }
}

impl<T> std::ops::Deref for Inherited<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// Forking is uneconomical below this source file count.
const MIN_FILES: usize = 32;
/// Small builds use one child per this many files.
const FILES_PER_JOB: usize = 8;
/// Additional children offer little benefit beyond this limit.
const MAX_AUTO_JOBS: usize = 14;

/// Child count from `RAVAC_JOBS`. Unset or 0 selects automatically, 1 disables forking and N ≥ 2
/// forces N children.
pub fn jobs(files: usize) -> usize {
    if !cfg!(unix) {
        return 1;
    }
    match crate::options::env().jobs {
        Some(n) if n > 0 => n.min(64),
        _ if files < MIN_FILES => 1,
        _ => std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_AUTO_JOBS)
            .min(files / FILES_PER_JOB),
    }
}

/// Defer method bodies for builds likely to fork or large enough to save memory by parsing one file
/// at a time in serial mode.
pub fn defers(files: usize) -> bool {
    files >= MIN_FILES || jobs(files) > 1
}

pub enum Split {
    Serial,
    #[cfg(unix)]
    Child(Child),
    #[cfg(unix)]
    Parent(Parent),
}

impl Split {
    pub fn is_child(&self) -> bool {
        #[cfg(unix)]
        if let Split::Child(_) = self {
            return true;
        }
        false
    }

    pub fn is_parent(&self) -> bool {
        #[cfg(unix)]
        if let Split::Parent(_) = self {
            return true;
        }
        false
    }

    /// In the child, exit silently if compilation returns before completion.
    pub fn exit_guard(&self) -> Option<ExitGuard> {
        self.is_child().then(|| ExitGuard)
    }

    /// Called first at each compilation position. The child reports completed files and returns
    /// those reported clean.
    pub fn advance(&mut self, position: usize) -> Vec<usize> {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            return child.advance(position);
        }
        let _ = position;
        Vec::new()
    }

    /// Child writes one clean file's class files (key, target, bytes) in the background.
    pub fn write_file(&mut self, file: usize, files: Vec<(u64, std::path::PathBuf, Vec<u8>)>) {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            return child.write_file(file, files);
        }
        let _ = (file, files);
    }

    /// The child skips files owned by others or already dirty. The parent waits for a child's
    /// result and skips files it compiled cleanly.
    pub fn skips(&mut self, file: usize) -> bool {
        match self {
            Split::Serial => {
                let _ = file;
                false
            }
            #[cfg(unix)]
            Split::Child(child) => child.dirty[file] || !child.owns(file),
            #[cfg(unix)]
            Split::Parent(parent) => parent.clean(file),
        }
    }

    /// Whether a child writes the file's classes.
    pub fn done(&self, file: usize) -> bool {
        #[cfg(unix)]
        if let Split::Parent(parent) = self {
            return parent.status[file] == CLEAN;
        }
        let _ = file;
        false
    }

    /// In the child, lint warnings for the parent to add without recompilation.
    pub fn carry(&mut self, file: usize, events: Vec<u8>) {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            child.carried.entry(file).or_default().extend(&events);
        }
        let _ = (file, events);
    }

    /// In the child, `this-escape` records for the parent, sent if the file stays clean.
    pub fn carry_escape(&mut self, file: usize, records: Vec<u8>) {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            child.escapes.entry(file).or_default().extend(&records);
        }
        let _ = (file, records);
    }

    /// In the parent, `this-escape` records sent by a child for a clean file.
    pub fn take_escape(&mut self, file: usize) -> Option<Vec<u8>> {
        #[cfg(unix)]
        if let Split::Parent(parent) = self {
            return parent.escapes.remove(&file);
        }
        let _ = file;
        None
    }

    /// In the parent, warnings sent by a child for a clean file the first time it is skipped.
    pub fn take_carried(&mut self, file: usize) -> Option<Vec<u8>> {
        #[cfg(unix)]
        if let Split::Parent(parent) = self {
            return parent.carried.remove(&file);
        }
        let _ = file;
        None
    }

    pub fn dirty(&mut self, file: usize) {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            child.dirty[file] = true;
        }
        let _ = file;
    }

    pub fn is_dirty(&self, file: usize) -> bool {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            return child.dirty[file];
        }
        let _ = file;
        false
    }

    /// Files owned by the child that it still considers clean.
    pub fn clean_files(&self) -> Vec<usize> {
        #[cfg(unix)]
        if let Split::Child(child) = self {
            return (0..child.dirty.len())
                .filter(|&file| !child.dirty[file] && child.owned(file))
                .collect();
        }
        Vec::new()
    }

    /// The parent waits for child writes and collects files they could not write. These are marked
    /// unfinished.
    pub fn lost(&mut self) -> Vec<usize> {
        #[cfg(unix)]
        if let Split::Parent(parent) = self {
            return parent.lost();
        }
        Vec::new()
    }

    /// Aborts the children, which remove their output.
    pub fn abort(&mut self) {
        *self = Split::Serial;
    }

    /// On build success, children keep their files and the parent writes sorted `files` (key,
    /// target, bytes). Report the lowest-key error as in serial writes.
    pub fn write(&mut self, files: &[(u64, &Path, &[u8])]) -> crate::syntax::Result<()> {
        #[cfg(unix)]
        if let Split::Parent(parent) = self {
            return parent.write(files);
        }
        crate::output::write_keyed(files, &std::sync::atomic::AtomicU64::new(u64::MAX))
            .map_err(|(_, message)| message)
    }

    /// Reports late errors to the parent and waits for its build decision. Never returns.
    pub fn finish_child(self) -> ! {
        match self {
            #[cfg(unix)]
            Split::Child(child) => child.finish(),
            _ => unreachable!(),
        }
    }
}

#[cfg(unix)]
const CLEAN: u8 = 1;

pub struct ExitGuard;

impl Drop for ExitGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            drop(unix::stop_writer());
            // SAFETY: the child removed its output and the parent treats the files as dirty.
            unsafe { libc::_exit(70) };
        }
    }
}

#[cfg(not(unix))]
pub fn start(_jobs: usize, _files: usize, _ends: Vec<usize>) -> Split {
    Split::Serial
}

#[cfg(unix)]
pub use unix::{Child, Parent, start};

#[cfg(unix)]
mod unix {
    use super::{CLEAN, Split};
    use crate::output::{Created, Draft};
    use std::cell::Cell;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Mutex, mpsc};
    use std::time::{Duration, Instant};

    type Files = Vec<(u64, PathBuf, Vec<u8>)>;

    /// The child's writer thread writes clean files while compilation continues, returning the
    /// draft and files it could not write.
    struct Writer {
        sender: mpsc::Sender<(usize, Files)>,
        thread: std::thread::JoinHandle<(Draft, Vec<usize>)>,
    }

    static WRITER: Mutex<Option<Writer>> = Mutex::new(None);

    thread_local! {
        static WRITING: Cell<bool> = const { Cell::new(false) };
    }

    fn spawn_writer() -> Option<Writer> {
        let (sender, receiver) = mpsc::channel::<(usize, Files)>();
        let thread = std::thread::Builder::new()
            .spawn(move || {
                WRITING.set(true);
                let mut draft = Draft::default();
                draft.log = Some(log_path);
                let mut failed = Vec::new();
                for (file, files) in receiver {
                    if !draft.write(&files) {
                        failed.push(file);
                    }
                }
                (draft, failed)
            })
            .ok()?;
        Some(Writer { sender, thread })
    }

    /// Waits for the writer thread. Returns `None` if it never started or died.
    pub(super) fn stop_writer() -> Option<(Draft, Vec<usize>)> {
        let writer = WRITER.try_lock().ok()?.take()?;
        drop(writer.sender);
        writer.thread.join().ok()
    }

    const UNKNOWN: u8 = 0;
    const DIRTY: u8 = 2;
    /// Reported clean, but the child could not write its classes.
    const LOST: u8 = 3;
    /// `this-escape` records, sent before a file's clean report.
    const ESCAPE: u8 = 4;
    const END: u32 = u32::MAX;
    const MAGIC: u32 = 0x5241_5641;
    /// Commit response is empty or contains a key and error message.
    const WROTE: u32 = 0x5752_4f54;

    /// Shared board space for paths created by children. Pages are touched only on write.
    const PATH_LOG: usize = 1 << 24;

    /// Bytes before the path in a log entry.
    const ENTRY: usize = 9;

    /// Log in the child's board for its writer thread.
    static LOG: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());

    fn log_cursor(log: *mut u8) -> &'static AtomicU32 {
        // SAFETY: the page-aligned log starts with the counter and lives until process exit.
        unsafe { &*log.cast() }
    }

    /// Records a path for parent cleanup: files if the child dies, and directories if the build
    /// fails, since a child cannot remove one while siblings have files there.
    fn log_path(kind: Created, path: &Path) {
        let log = LOG.load(Ordering::Relaxed);
        let bytes = path.as_os_str().as_bytes();
        let size = bytes.len() + ENTRY;
        if log.is_null() || size > PATH_LOG {
            return;
        }
        let start = log_cursor(log).fetch_add(size as u32, Ordering::Relaxed) as usize + 4;
        if start + size > PATH_LOG {
            return;
        }
        // SAFETY: this entry has reserved space for the length, process, ready byte and path.
        unsafe {
            let entry = log.add(start);
            entry
                .cast::<[u8; 4]>()
                .write((bytes.len() as u32).to_le_bytes());
            entry
                .add(4)
                .cast::<[u8; 4]>()
                .write(std::process::id().to_le_bytes());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), entry.add(ENTRY), bytes.len());
            (*entry.add(8).cast::<AtomicU8>()).store(kind as u8, Ordering::Release);
        }
    }

    /// One owner byte per source file group, shared by all processes, and the lowest key that
    /// failed to write. The child directory log follows the owner bytes.
    struct Board {
        failed: *mut AtomicU64,
        bytes: *mut AtomicU8,
        len: usize,
        log: *mut u8,
    }

    impl Board {
        fn new(len: usize) -> io::Result<Self> {
            let len = len.max(1);
            // SAFETY: the anonymous shared mapping is checked for failure.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    Self::log_offset(len) + PATH_LOG,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let failed: *mut AtomicU64 = ptr.cast();
            // SAFETY: the mapping is page-aligned with space for the number before the owner bytes.
            unsafe { (*failed).store(u64::MAX, Ordering::Relaxed) };
            Ok(Self {
                failed,
                bytes: unsafe { ptr.cast::<AtomicU8>().add(8) },
                len,
                log: unsafe { ptr.cast::<u8>().add(Self::log_offset(len)) },
            })
        }

        fn log_offset(len: usize) -> usize {
            (len + 8).next_multiple_of(8)
        }

        /// Paths of one kind that children reported via `log_path`, with the child's process id.
        fn logged(&self, wanted: Created) -> Vec<(libc::pid_t, PathBuf)> {
            let end = (log_cursor(self.log).load(Ordering::Relaxed) as usize + 4).min(PATH_LOG);
            let mut paths = Vec::new();
            let mut at = 4;
            while at + ENTRY <= end {
                // SAFETY: within the log. Entries are read only after their ready byte is set.
                unsafe {
                    let entry = self.log.add(at);
                    let kind = (*entry.add(8).cast::<AtomicU8>()).load(Ordering::Acquire);
                    let len = u32::from_le_bytes(entry.cast::<[u8; 4]>().read()) as usize;
                    if kind == 0 || at + ENTRY + len > end {
                        break;
                    }
                    if kind == wanted as u8 {
                        let pid = i32::from_le_bytes(entry.add(4).cast::<[u8; 4]>().read());
                        let bytes = std::slice::from_raw_parts(entry.add(ENTRY), len);
                        paths.push((pid, std::ffi::OsString::from_vec(bytes.to_vec()).into()));
                    }
                    at += ENTRY + len;
                }
            }
            paths
        }

        fn remove_empty_dirs(&self) {
            let dirs: Vec<_> = self.logged(Created::Dir).into_iter().map(|d| d.1).collect();
            crate::output::remove_empty_dirs(&dirs);
        }

        fn failed(&self) -> &AtomicU64 {
            // SAFETY: lives as long as `self`.
            unsafe { &*self.failed }
        }

        fn slot(&self, batch: usize) -> &AtomicU8 {
            assert!(batch < self.len);
            // SAFETY: within the zero-initialized mapping that lives as long as `self`.
            unsafe { &*self.bytes.add(batch) }
        }

        fn claim(&self, batch: usize, id: u8) -> bool {
            match self
                .slot(batch)
                .compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => true,
                Err(owner) => owner == id,
            }
        }

        fn owner(&self, batch: usize) -> u8 {
            self.slot(batch).load(Ordering::Acquire)
        }
    }

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: the same mapping as in `new`.
            unsafe { libc::munmap(self.failed.cast(), Self::log_offset(self.len) + PATH_LOG) };
        }
    }

    fn pipe() -> io::Result<(RawFd, RawFd)> {
        let mut fds = [0; 2];
        // SAFETY: `fds` has space for two descriptors.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((fds[0], fds[1]))
    }

    fn close(fd: RawFd) {
        // SAFETY: the caller closing the descriptor owns it.
        unsafe { libc::close(fd) };
    }

    fn exit(code: i32) -> ! {
        // SAFETY: exits without flushing inherited buffers or running destructors.
        unsafe { libc::_exit(code) }
    }

    /// File, type and length of the payload.
    fn record(out: &mut Vec<u8>, file: u32, kind: u32, payload: &[u8]) {
        out.extend(file.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend((payload.len() as u32).to_le_bytes());
        out.extend(payload);
    }

    pub struct Child {
        id: u8,
        board: Board,
        batch: usize,
        claims: Vec<u8>,
        pub(super) dirty: Vec<bool>,
        /// Sorted (last position, file) pairs.
        ends: Vec<(usize, usize)>,
        next_end: usize,
        reported: Vec<usize>,
        draft: Option<Draft>,
        started: Instant,
        /// Measure this process's memory for statistics.
        private: Option<()>,
        pub(super) carried: crate::hash::HashMap<usize, Vec<u8>>,
        pub(super) escapes: crate::hash::HashMap<usize, Vec<u8>>,
        report: File,
        commit: UnixStream,
    }

    impl Child {
        pub(super) fn owns(&mut self, file: usize) -> bool {
            let batch = file / self.batch;
            if self.claims[batch] == 0 {
                self.claims[batch] = if self.board.claim(batch, self.id) {
                    1
                } else {
                    2
                };
            }
            self.claims[batch] == 1
        }

        pub(super) fn owned(&self, file: usize) -> bool {
            self.claims[file / self.batch] == 1
        }

        /// The parent is gone. Clean up and exit.
        fn send(&mut self, bytes: &[u8]) {
            if self.report.write_all(bytes).is_err() {
                drop(self.draft.take());
                drop(stop_writer());
                exit(1);
            }
        }

        pub(super) fn advance(&mut self, position: usize) -> Vec<usize> {
            let mut clean_files = Vec::new();
            while let Some(&(end, file)) = self.ends.get(self.next_end)
                && end < position
            {
                self.next_end += 1;
                if self.owned(file) {
                    let clean = !self.dirty[file];
                    let mut message = Vec::new();
                    let escapes = self.escapes.remove(&file);
                    if clean {
                        if let Some(records) = escapes {
                            record(&mut message, file as u32, ESCAPE.into(), &records);
                        }
                        clean_files.push(file);
                        self.reported.push(file);
                        let events = self.carried.remove(&file).unwrap_or_default();
                        record(&mut message, file as u32, CLEAN.into(), &events);
                    } else {
                        record(&mut message, file as u32, DIRTY.into(), &[]);
                    }
                    self.send(&message);
                }
            }
            clean_files
        }

        pub(super) fn write_file(&mut self, file: usize, files: Files) {
            let mut writer = WRITER.lock().unwrap();
            if writer.is_none() {
                *writer = spawn_writer();
            }
            let sent = writer
                .as_ref()
                .is_some_and(|w| w.sender.send((file, files)).is_ok());
            if !sent {
                self.dirty[file] = true;
            }
        }

        pub(super) fn finish(mut self) -> ! {
            let (draft, failed) = stop_writer().unwrap_or_default();
            for file in failed {
                self.dirty[file] = true;
            }
            self.draft = Some(draft);
            self.advance(usize::MAX);
            let mut message = Vec::new();
            for &file in &self.reported {
                if self.dirty[file] {
                    record(&mut message, file as u32, LOST.into(), &[]);
                }
            }
            let mut payload = (self.started.elapsed().as_micros() as u64)
                .to_le_bytes()
                .to_vec();
            payload.extend(self.private.map_or(0, |()| private_bytes()).to_le_bytes());
            record(&mut message, END, MAGIC, &payload);
            self.send(&message);
            // One byte signals build success. Otherwise the parent closes the pipe.
            let mut byte = [0];
            let committed = loop {
                match self.commit.read(&mut byte) {
                    Ok(n) => break n == 1,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break false,
                }
            };
            if !committed {
                drop(self.draft.take());
                exit(0);
            }
            let mut draft = self.draft.take().unwrap();
            let mut payload = Vec::new();
            if let Some((key, error)) = draft.commit(self.board.failed(), 1) {
                payload.extend(key.to_le_bytes());
                payload.extend(error.as_bytes());
            }
            let mut message = Vec::new();
            record(&mut message, END, WROTE, &payload);
            if self.report.write_all(&message).is_err() {
                draft.keep(u64::MAX);
                exit(1);
            }
            // On a write error, the child receives the lowest failed key and removes new files
            // after it to match serial output. Otherwise the parent closes the pipe.
            let mut limit = [0; 8];
            let limit = match self.commit.read_exact(&mut limit) {
                Ok(()) => u64::from_le_bytes(limit),
                Err(_) => u64::MAX,
            };
            draft.keep(limit);
            exit(0);
        }
    }

    /// Memory private to the process includes pages copied on write and pages in its own mappings.
    /// `phys_footprint` also counts inherited pages that were only read.
    #[cfg(target_os = "macos")]
    fn private_bytes() -> u64 {
        unsafe extern "C" {
            fn mach_vm_region_recurse(
                task: u32,
                address: *mut u64,
                size: *mut u64,
                depth: *mut u32,
                info: *mut i32,
                count: *mut u32,
            ) -> i32;
        }
        const COW: u8 = 1;
        const PRIVATE: u8 = 2;
        let mut pages = 0;
        let mut address = 0;
        loop {
            let mut size = 0;
            let mut depth = 64;
            // vm_region_submap_info_64
            let mut info = [0i32; 19];
            let mut count = info.len() as u32;
            // SAFETY: output parameters have the sizes the call expects.
            #[allow(deprecated)]
            let status = unsafe {
                mach_vm_region_recurse(
                    libc::mach_task_self(),
                    &mut address,
                    &mut size,
                    &mut depth,
                    info.as_mut_ptr(),
                    &mut count,
                )
            };
            if status != 0 {
                break;
            }
            let [protection, .., resident, copied] = info[..8] else {
                unreachable!()
            };
            let [.., external, share] = info[11].to_le_bytes();
            if protection & libc::PROT_WRITE != 0 && external == 0 {
                pages += match share {
                    COW => copied as u64,
                    PRIVATE => resident as u64,
                    _ => 0,
                };
            }
            address += size;
        }
        // SAFETY: no preconditions.
        pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64
    }

    #[cfg(not(target_os = "macos"))]
    fn private_bytes() -> u64 {
        0
    }

    /// How often the parent checks on a child it waits for.
    const CHECK: Duration = Duration::from_secs(5);
    /// Consecutive checks without CPU use that make a child stuck.
    const STUCK: u8 = 12;

    /// Kills a child that is stuck. Its channels then close as if it had died by itself.
    struct Watch {
        pid: libc::pid_t,
        cpu: Option<u64>,
        idle: u8,
    }

    impl Watch {
        fn new(pid: libc::pid_t) -> Self {
            Self {
                pid,
                cpu: None,
                idle: 0,
            }
        }

        /// Call after waiting `CHECK` in vain.
        fn check(&mut self) {
            let cpu = cpu_time(self.pid);
            if cpu.is_none() || cpu != self.cpu {
                self.cpu = cpu;
                self.idle = 0;
                return;
            }
            self.idle += 1;
            if self.idle >= STUCK {
                // SAFETY: the parent has not reaped this child, so the id is still its own.
                unsafe { libc::kill(self.pid, libc::SIGKILL) };
            }
        }
    }

    /// CPU time used by a process, in a unit that depends on the system.
    #[cfg(target_os = "macos")]
    fn cpu_time(pid: libc::pid_t) -> Option<u64> {
        // SAFETY: zero-initialized structure of the type required by `proc_pid_rusage`.
        let mut info: libc::rusage_info_v0 = unsafe { std::mem::zeroed() };
        let status =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, (&raw mut info).cast()) };
        (status == 0).then_some(info.ri_user_time + info.ri_system_time)
    }

    #[cfg(target_os = "linux")]
    fn cpu_time(pid: libc::pid_t) -> Option<u64> {
        let mut clock = 0;
        // SAFETY: zero-initialized output parameters.
        let mut time: libc::timespec = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            libc::clock_getcpuclockid(pid, &mut clock) == 0
                && libc::clock_gettime(clock, &mut time) == 0
        };
        ok.then_some(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn cpu_time(_: libc::pid_t) -> Option<u64> {
        None
    }

    struct Worker {
        id: u8,
        pid: libc::pid_t,
        watch: Watch,
        report: Option<File>,
        /// Build outcome for the child. It holds the other end open until it exits.
        commit: Option<UnixStream>,
        buffer: Vec<u8>,
        ended: bool,
    }

    pub struct Parent {
        workers: Vec<Worker>,
        board: Board,
        batch: usize,
        pub(super) status: Vec<u8>,
        answered: Vec<bool>,
        pub(super) carried: crate::hash::HashMap<usize, Vec<u8>>,
        pub(super) escapes: crate::hash::HashMap<usize, Vec<u8>>,
        committed: bool,
        /// A child died, so its files may need cleaning up.
        died: bool,
        stats: Option<Stats>,
    }

    fn parse_end(input: &[u8]) -> Option<(u64, u64)> {
        let (elapsed, private) = input.split_at_checked(8)?;
        Some((
            u64::from_le_bytes(elapsed.try_into().ok()?),
            u64::from_le_bytes(private.try_into().ok()?),
        ))
    }

    struct Stats {
        start: Instant,
        forked: f64,
        waited: f64,
        wrote: f64,
        children: Vec<f64>,
        /// Pages copied or allocated by each child, in MiB.
        private: Vec<u64>,
        footprints: Vec<u64>,
    }

    /// Whether no thread is alive except this one and the original main thread. The kernel may count
    /// a joined thread for a moment longer.
    fn others_gone() -> bool {
        let start = Instant::now();
        while threads() > 1 + usize::from(!on_main_thread()) {
            if start.elapsed().as_secs() >= 10 {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    #[cfg(target_os = "macos")]
    fn on_main_thread() -> bool {
        // SAFETY: no preconditions.
        unsafe { libc::pthread_main_np() == 1 }
    }

    #[cfg(target_os = "linux")]
    fn on_main_thread() -> bool {
        // SAFETY: no preconditions.
        unsafe { libc::gettid() == libc::getpid() }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn on_main_thread() -> bool {
        true
    }

    #[cfg(target_os = "macos")]
    fn threads() -> usize {
        // SAFETY: zero-initialized structure of the type and size `PROC_PIDTASKINFO` requires.
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = size_of_val(&info) as i32;
            let pid = libc::getpid();
            libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size);
            info.pti_threadnum as usize
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn threads() -> usize {
        std::fs::read_dir("/proc/self/task").map_or(1, Iterator::count)
    }

    /// Forks `jobs` children to share `files` source files. `ends` holds each file's final position
    /// in compilation order. Fall back to serial compilation if setup fails before any child
    /// exists.
    pub fn start(jobs: usize, files: usize, ends: Vec<usize>) -> Split {
        let start = Instant::now();
        let batch = (files / (jobs * 16)).clamp(1, 2);
        let batches = files.div_ceil(batch);
        let jobs = jobs.min(batches).clamp(1, 64);
        let Ok(board) = Board::new(batches) else {
            return Split::Serial;
        };

        let mut pipes = Vec::with_capacity(jobs);
        for _ in 0..jobs {
            match (pipe(), UnixStream::pair()) {
                (Ok(report), Ok((parent, child))) => {
                    pipes.push((report, (child.into_raw_fd(), parent.into_raw_fd())));
                }
                (report, _) => {
                    if let Ok((read, write)) = report {
                        close(read);
                        close(write);
                    }
                    break;
                }
            }
        }
        let mut ends: Vec<_> = ends
            .iter()
            .enumerate()
            .filter(|&(_, &end)| end != usize::MAX)
            .map(|(file, &end)| (end, file))
            .collect();
        ends.sort_unstable();
        let _ = io::stdout().flush();
        // A lock held by another thread at fork stays locked in the child forever. Threads also
        // take such locks in the standard library and the allocator while they start and exit, so
        // none may be at work here. The main thread may still be starting this one.
        while !super::FORK_ALLOWED.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let mappings = crate::syntax::stop_releaser();
        debug_assert!(
            crate::syntax::releaser_joined() && others_gone(),
            "fork with other threads alive"
        );
        let mut workers = Vec::with_capacity(pipes.len());
        for (k, &((report_read, report_write), (commit_read, commit_write))) in
            pipes.iter().enumerate()
        {
            // SAFETY: at most the main thread is alive besides this one. It waits in `join` and holds
            // no lock.
            let pid = unsafe { libc::fork() };
            if pid < 0 {
                break;
            }
            if pid == 0 {
                for (i, &((r, w), (cr, cw))) in pipes.iter().enumerate() {
                    if i != k {
                        close(r);
                        close(w);
                        close(cr);
                        close(cw);
                    }
                }
                close(report_read);
                close(commit_write);
                silence();
                crate::alloc::use_fresh_heap();
                super::IN_CHILD.store(true, Ordering::Relaxed);
                LOG.store(board.log, Ordering::Relaxed);
                // Freeing inherited lists would write to shared pages.
                std::mem::forget(workers);
                std::mem::forget(mappings);
                return Split::Child(Child {
                    id: (k + 1) as u8,
                    board,
                    batch,
                    claims: vec![0; batches],
                    dirty: vec![false; files],
                    ends,
                    next_end: 0,
                    reported: Vec::new(),
                    draft: None,
                    started: start,
                    private: crate::options::env().jobs_stats.then_some(()),
                    carried: Default::default(),
                    escapes: Default::default(),
                    // SAFETY: the child exclusively owns these ends.
                    report: unsafe { File::from_raw_fd(report_write) },
                    commit: unsafe { UnixStream::from_raw_fd(commit_read) },
                });
            }
            // SAFETY: the descriptor is valid and owned by the parent.
            unsafe { libc::fcntl(report_read, libc::F_SETFL, libc::O_NONBLOCK) };
            workers.push(Worker {
                id: (k + 1) as u8,
                pid,
                watch: Watch::new(pid),
                // SAFETY: the parent exclusively owns these ends.
                report: Some(unsafe { File::from_raw_fd(report_read) }),
                commit: Some(unsafe { UnixStream::from_raw_fd(commit_write) }),
                buffer: Vec::new(),
                ended: false,
            });
        }
        if !mappings.is_empty() {
            crate::syntax::release_mappings(mappings);
        }
        for (i, &((report_read, report_write), (commit_read, commit_write))) in
            pipes.iter().enumerate()
        {
            close(report_write);
            close(commit_read);
            if i >= workers.len() {
                close(report_read);
                close(commit_write);
            }
        }
        if workers.is_empty() {
            return Split::Serial;
        }
        let stats = crate::options::env().jobs_stats.then(|| Stats {
            start,
            forked: start.elapsed().as_secs_f64(),
            waited: 0.0,
            wrote: 0.0,
            children: Vec::new(),
            private: Vec::new(),
            footprints: Vec::new(),
        });
        Split::Parent(Parent {
            workers,
            board,
            batch,
            status: vec![UNKNOWN; files],
            answered: vec![false; files],
            carried: Default::default(),
            escapes: Default::default(),
            committed: false,
            died: false,
            stats,
        })
    }

    /// Count child output as noise (`console::printed`) instead of printing. Release the caller's
    /// standard streams in the child.
    fn silence() {
        std::panic::set_hook(Box::new(|_| {
            if !WRITING.get() {
                drop(stop_writer());
            }
            exit(101)
        }));
        // SAFETY: the path is NUL-terminated. Descriptors 0–2 are replaced.
        unsafe {
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
            if null >= 0 {
                libc::dup2(null, 0);
                libc::dup2(null, 1);
                libc::dup2(null, 2);
                libc::close(null);
            }
        }
    }

    impl Parent {
        /// A file's answer is fixed on the first query. If it is subsequently lost, recompile after
        /// the loop (`lost`).
        pub(super) fn clean(&mut self, file: usize) -> bool {
            if self.status[file] == UNKNOWN {
                let start = Instant::now();
                while self.status[file] == UNKNOWN {
                    if !self.pump() {
                        self.status[file] = DIRTY;
                    }
                }
                if let Some(stats) = &mut self.stats {
                    stats.waited += start.elapsed().as_secs_f64();
                }
            }
            if !self.answered[file] {
                self.answered[file] = true;
                if self.status[file] == LOST {
                    self.status[file] = DIRTY;
                }
            }
            matches!(self.status[file], CLEAN | LOST)
        }

        /// Waits for and reads messages. Returns false when no child has anything left to report.
        fn pump(&mut self) -> bool {
            let mut fds: Vec<_> = self
                .workers
                .iter()
                .filter(|w| !w.ended)
                .filter_map(|w| w.report.as_ref())
                .map(|f| libc::pollfd {
                    fd: f.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            if fds.is_empty() {
                return false;
            }
            // SAFETY: `fds` is a valid array of the specified length.
            let ready =
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, CHECK.as_millis() as _) };
            if ready < 0 {
                return io::Error::last_os_error().kind() == io::ErrorKind::Interrupted;
            }
            if ready == 0 {
                for worker in self.workers.iter_mut().filter(|w| !w.ended) {
                    worker.watch.check();
                }
                return true;
            }
            for k in 0..self.workers.len() {
                let worker = &mut self.workers[k];
                let Some(report) = &mut worker.report else {
                    continue;
                };
                if worker.ended
                    || !fds
                        .iter()
                        .any(|p| p.fd == report.as_raw_fd() && p.revents != 0)
                {
                    continue;
                }
                let mut chunk = [0; 4096];
                let closed = loop {
                    match report.read(&mut chunk) {
                        Ok(0) => break true,
                        Ok(n) => worker.buffer.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => break e.kind() != io::ErrorKind::WouldBlock,
                    }
                };
                let buffer = std::mem::take(&mut worker.buffer);
                let mut rest = buffer.as_slice();
                let word = |bytes: &[u8], i: usize| {
                    u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap())
                };
                while rest.len() >= 12 && rest.len() - 12 >= word(rest, 2) as usize {
                    let (file, kind, len) = (word(rest, 0), word(rest, 1), word(rest, 2) as usize);
                    let payload = &rest[12..12 + len];
                    rest = &rest[12 + len..];
                    if self.workers[k].ended {
                        break;
                    }
                    match (file, kind) {
                        (END, MAGIC) => {
                            let Some((elapsed, private)) = parse_end(payload) else {
                                self.fail(k);
                                break;
                            };
                            self.workers[k].ended = true;
                            if let Some(stats) = &mut self.stats {
                                stats.children.push(elapsed as f64 / 1e3);
                                stats.private.push(private >> 20);
                            }
                        }
                        (file, kind)
                            if kind == u32::from(ESCAPE) && (file as usize) < self.status.len() =>
                        {
                            self.escapes
                                .entry(file as usize)
                                .or_default()
                                .extend(payload);
                        }
                        (file, kind) if (file as usize) < self.status.len() => {
                            let file = file as usize;
                            self.status[file] = match (self.status[file], kind as u8) {
                                (CLEAN, LOST) => LOST,
                                (UNKNOWN, CLEAN | DIRTY) => kind as u8,
                                (old, _) => old,
                            };
                            if self.status[file] == CLEAN && !payload.is_empty() {
                                self.carried.insert(file, payload.to_vec());
                            }
                        }
                        _ => {
                            self.fail(k);
                            break;
                        }
                    }
                }
                let rest = rest.to_vec();
                self.workers[k].buffer = rest;
                if closed && !self.workers[k].ended {
                    self.fail(k);
                }
            }
            true
        }

        /// The child died. Unreported files are dirty and previously reported clean files are lost.
        fn fail(&mut self, k: usize) {
            let worker = &mut self.workers[k];
            self.died = true;
            worker.ended = true;
            worker.report = None;
            worker.commit = None;
            let id = worker.id;
            for batch in 0..self.board.len {
                if self.board.owner(batch) != id {
                    continue;
                }
                let files = batch * self.batch..((batch + 1) * self.batch).min(self.status.len());
                for status in &mut self.status[files] {
                    *status = match *status {
                        UNKNOWN => DIRTY,
                        CLEAN => LOST,
                        other => other,
                    };
                }
            }
        }

        pub(super) fn lost(&mut self) -> Vec<usize> {
            while self.pump() {}
            #[cfg(target_os = "macos")]
            if let Some(stats) = &mut self.stats {
                for pid in self
                    .workers
                    .iter()
                    .map(|w| w.pid)
                    .chain([std::process::id() as _])
                {
                    // SAFETY: zero-initialized structure of the type required by `proc_pid_rusage`.
                    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
                    let ok = unsafe {
                        libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast())
                    } == 0;
                    if ok {
                        stats
                            .footprints
                            .push(info.ri_lifetime_max_phys_footprint >> 20);
                    }
                }
            }
            let mut lost = Vec::new();
            for (file, status) in self.status.iter_mut().enumerate() {
                if *status == LOST {
                    *status = DIRTY;
                    lost.push(file);
                }
            }
            lost
        }

        pub(super) fn write(&mut self, files: &[(u64, &Path, &[u8])]) -> crate::syntax::Result<()> {
            let start = Instant::now();
            self.committed = true;
            let lost = || (u64::MAX, "class file writer exited unexpectedly".to_owned());
            let mut errors = Vec::new();
            let mut committed = Vec::new();
            for (k, worker) in self.workers.iter_mut().enumerate() {
                if let (Some(commit), Some(_)) = (&mut worker.commit, &worker.report) {
                    if commit.write_all(&[1]).is_ok() {
                        committed.push(k);
                    } else {
                        self.died = true;
                        errors.push(lost());
                    }
                }
            }
            errors.extend(crate::output::write_keyed(files, self.board.failed()).err());
            for k in committed {
                let worker = &mut self.workers[k];
                let report = worker.report.as_mut().unwrap();
                // A child that renames files is never killed, since nobody could finish its work.
                // SAFETY: the descriptor is valid and the response is read in blocking mode.
                unsafe { libc::fcntl(report.as_raw_fd(), libc::F_SETFL, 0) };
                let buffer = &mut worker.buffer;
                let result = loop {
                    if buffer.len() >= 12 {
                        let word = |i: usize| {
                            u32::from_le_bytes(buffer[4 * i..4 * i + 4].try_into().unwrap())
                        };
                        let len = word(2) as usize;
                        if word(0) != END || word(1) != WROTE {
                            break Some(lost());
                        }
                        if buffer.len() >= 12 + len {
                            let payload = &buffer[12..12 + len];
                            break payload.split_at_checked(8).map(|(key, message)| {
                                (
                                    u64::from_le_bytes(key.try_into().unwrap()),
                                    String::from_utf8_lossy(message).into_owned(),
                                )
                            });
                        }
                    }
                    let mut chunk = [0; 4096];
                    match report.read(&mut chunk) {
                        Ok(0) => break Some(lost()),
                        Ok(n) => buffer.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break Some(lost()),
                    }
                };
                self.died |= result.as_ref().is_some_and(|(key, _)| *key == u64::MAX);
                errors.extend(result);
            }
            let error = errors.into_iter().min_by_key(|(key, _)| *key);
            if let Some((limit, _)) = &error {
                for worker in &mut self.workers {
                    if let Some(commit) = &mut worker.commit {
                        let _ = commit.write_all(&limit.to_le_bytes());
                    }
                }
                for worker in &mut self.workers {
                    worker.commit = None;
                    if let Some(report) = &mut worker.report {
                        let _ = io::copy(report, &mut io::sink());
                    }
                }
                self.board.remove_empty_dirs();
            }
            if let Some(stats) = &mut self.stats {
                stats.wrote = start.elapsed().as_secs_f64();
            }
            error.map_or(Ok(()), |(_, message)| Err(message))
        }

        /// Tells the children that nothing more follows. Before commit, waits until each has closed
        /// its end by exiting.
        fn close(&mut self) {
            for worker in &mut self.workers {
                worker.report = None;
                if let Some(commit) = &worker.commit {
                    let _ = commit.shutdown(std::net::Shutdown::Write);
                }
            }
            while !self.committed {
                let mut open: Vec<_> = self
                    .workers
                    .iter_mut()
                    .filter(|w| w.commit.is_some())
                    .collect();
                if open.is_empty() {
                    return;
                }
                let mut fds: Vec<_> = open
                    .iter()
                    .filter_map(|w| w.commit.as_ref())
                    .map(|commit| libc::pollfd {
                        fd: commit.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                // SAFETY: `fds` is a valid array of the specified length.
                let ready =
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, CHECK.as_millis() as _) };
                for (worker, fd) in open.iter_mut().zip(&fds) {
                    match ready {
                        0 => worker.watch.check(),
                        1.. if fd.revents != 0 => worker.commit = None,
                        _ => {}
                    }
                }
            }
        }

        fn wait(&mut self) {
            let mut peak = 0;
            let mut total = 0;
            let mut faults = 0;
            let mut abnormal = 0;
            let mut dead = Vec::new();
            self.close();
            for worker in self.workers.drain(..) {
                let mut status = 0;
                // SAFETY: a zero-initialized rusage is valid.
                let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
                loop {
                    // SAFETY: waits for this process's own child.
                    let r = unsafe { libc::wait4(worker.pid, &mut status, 0, &mut usage) };
                    if r >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                        break;
                    }
                }
                let rss = usage.ru_maxrss as u64;
                let rss = if cfg!(target_os = "macos") {
                    rss
                } else {
                    rss * 1024
                };
                peak = peak.max(rss);
                total += rss;
                faults += usage.ru_minflt as u64;
                abnormal += usize::from(status != 0);
                // Other children remove their files themselves.
                if libc::WIFSIGNALED(status) || libc::WEXITSTATUS(status) == 101 {
                    dead.push(worker.pid);
                }
            }
            if !dead.is_empty() {
                // The parent has compiled the files again. Without commit nothing is kept.
                let mut files = self.board.logged(Created::Temp);
                if !self.committed {
                    files.extend(self.board.logged(Created::File));
                }
                for (_, path) in files.iter().filter(|(pid, _)| dead.contains(pid)) {
                    let _ = std::fs::remove_file(path);
                }
            }
            if let Some(stats) = &self.stats {
                let clean = self.status.iter().filter(|&&s| s == CLEAN).count();
                eprintln!(
                    "ravac-jobs: fork {:.0} ms, children {:.0?} ms, parent waited {:.0} ms, commit {:.0} ms, done {:.0} ms, clean {clean}/{} files, child rss max {} MiB, sum {} MiB, faults {faults}, peak footprint MiB (children…, parent) {:?}, child private MiB {:?} sum {}, abnormal exits {abnormal}",
                    stats.forked * 1e3,
                    stats.children,
                    stats.waited * 1e3,
                    stats.wrote * 1e3,
                    stats.start.elapsed().as_secs_f64() * 1e3,
                    self.status.len(),
                    peak >> 20,
                    total >> 20,
                    stats.footprints,
                    stats.private,
                    stats.private.iter().sum::<u64>(),
                );
            }
        }
    }

    impl Drop for Parent {
        fn drop(&mut self) {
            if self.committed && !self.died && self.stats.is_none() {
                // The children have responded and are exiting. Waiting for memory teardown takes
                // time.
                for worker in self.workers.drain(..) {
                    drop(worker.commit);
                    drop(worker.report);
                    // SAFETY: reaps this process's child if it has already exited.
                    unsafe { libc::waitpid(worker.pid, std::ptr::null_mut(), libc::WNOHANG) };
                }
                return;
            }
            self.wait();
            if !self.committed {
                self.board.remove_empty_dirs();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::process::ExitStatusExt;
        use std::process::Command;

        #[test]
        fn kills_only_a_child_that_uses_no_cpu() {
            let mut child = Command::new("sleep").arg("600").spawn().unwrap();
            let mut watch = Watch::new(child.id() as _);
            for _ in 0..1000 {
                watch.check();
                if watch.idle >= STUCK {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));

            let mut own = Watch::new(std::process::id() as _);
            for _ in 0..2 * STUCK {
                own.check();
                assert_eq!(own.idle, 0);
                let before = own.cpu;
                while cpu_time(own.pid) == before {}
            }
        }
    }
}
