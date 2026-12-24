use super::{Batch, Change, Source};
use crate::{job::Job, plan::Workload};
use std::{
    collections::BTreeMap,
    env,
    ffi::{CString, OsStr},
    fs::{self, File},
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub struct Monitor {
    events: Option<File>,
    directories: BTreeMap<i32, PathBuf>,
    members: PathBuf,
    batch: Batch,
    start: SystemTime,
    last: Option<Instant>,
}

impl Monitor {
    pub fn start(job: &Job, w: &Workload, _discover: bool) -> Self {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        let events = (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) });
        let mut m = Self {
            events,
            directories: BTreeMap::new(),
            members: job.members_file(),
            batch: Batch::new(Source::Proc),
            start: SystemTime::now(),
            last: None,
        };
        if m.events.is_none() {
            m.batch.partial = true;
        }
        if let Ok(cwd) = env::current_dir() {
            m.watch(&cwd)
        }
        m.watch(&env::temp_dir());
        if let Some(home) = env::var_os("HOME") {
            m.watch(Path::new(&home))
        }
        for arg in w.command.iter().skip(1).chain(w.env.values()).take(128) {
            let path = Path::new(arg);
            if path.is_dir() {
                m.watch(path)
            } else if let Some(parent) = path.parent() {
                m.watch(parent)
            }
        }
        // A short-lived writer can close its file between /proc samples.
        if m.events.is_some() {
            m.watch_children(env::temp_dir());
            if let Ok(cwd) = env::current_dir() {
                m.watch_children(cwd);
            }
        }
        m.start = SystemTime::now();
        m
    }

    fn watch_children(&mut self, root: PathBuf) {
        let uid = unsafe { libc::geteuid() };
        let mut queue = std::collections::VecDeque::from([(root, 0)]);
        let mut left = 1024;
        while let Some((parent, depth)) = queue.pop_front() {
            let Ok(children) = fs::read_dir(parent) else {
                continue;
            };
            for child in children.flatten() {
                if left == 0 || self.directories.len() >= 256 {
                    self.batch.partial = true;
                    return;
                }
                left -= 1;
                if !child.file_type().is_ok_and(|t| t.is_dir())
                    || !child.metadata().is_ok_and(|m| m.uid() == uid)
                {
                    continue;
                }
                self.watch(&child.path());
                if depth == 0 {
                    queue.push_back((child.path(), 1));
                }
            }
        }
    }

    fn watch(&mut self, dir: &Path) {
        if self.directories.len() >= 256 {
            self.batch.partial = true;
            return;
        }
        let Some(events) = &self.events else { return };
        let Ok(dir) = dir.canonicalize() else { return };
        let Ok(name) = CString::new(dir.as_os_str().as_bytes()) else {
            return;
        };
        // A writable file can be closed without ever receiving data.
        let mask = libc::IN_MODIFY
            | libc::IN_CREATE
            | libc::IN_MOVED_TO
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_ONLYDIR;
        let wd = unsafe { libc::inotify_add_watch(events.as_raw_fd(), name.as_ptr(), mask) };
        if wd >= 0 {
            self.directories.insert(wd, dir);
        } else {
            self.batch.partial = true;
        }
    }

    fn drain(&mut self) {
        let mut data = [0u8; 16384];
        for _ in 0..8 {
            let Some(events) = &mut self.events else {
                return;
            };
            let n = match events.read(&mut data) {
                Ok(0) => return,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(_) => {
                    self.batch.partial = true;
                    return;
                }
            };
            let mut buf = &data[..n];
            while buf.len() >= size_of::<libc::inotify_event>() {
                let e = unsafe { buf.as_ptr().cast::<libc::inotify_event>().read_unaligned() };
                buf = &buf[size_of::<libc::inotify_event>()..];
                if e.len as usize > buf.len() {
                    self.batch.partial = true;
                    return;
                }
                let (name, tail) = buf.split_at(e.len as usize);
                buf = tail;
                if e.mask & libc::IN_Q_OVERFLOW != 0 {
                    self.batch.partial = true;
                    continue;
                }
                let Some(dir) = self.directories.get(&e.wd) else {
                    continue;
                };
                let Some(end) = name.iter().position(|c| *c == 0) else {
                    continue;
                };
                let path = dir.join(OsStr::from_bytes(&name[..end]));
                if e.mask & libc::IN_ISDIR != 0 {
                    if e.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                        self.watch(&path)
                    }
                    continue;
                }
                if e.mask & (libc::IN_MOVED_FROM | libc::IN_DELETE) != 0 {
                    self.batch.items.remove(&path);
                    continue;
                }
                let op = if e.mask & libc::IN_MOVED_TO != 0 {
                    Change::Renamed
                } else if e.mask & libc::IN_CREATE != 0 {
                    Change::Created
                } else {
                    Change::Modified
                };
                self.batch.add(path, op, None);
            }
        }
        self.batch.partial = true;
    }

    pub fn poll(&mut self) {
        self.drain();
        if self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_millis(12))
        {
            return;
        }
        self.last = Some(Instant::now());
        let Ok(pids) = fs::read_to_string(&self.members) else {
            return;
        };
        for pid in pids.lines().filter_map(|s| s.parse::<u32>().ok()).take(96) {
            let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
                continue;
            };
            for entry in fds.flatten().take(128) {
                let Ok(path) = fs::read_link(entry.path()) else {
                    continue;
                };
                if !path.is_absolute() {
                    continue;
                }
                let info = PathBuf::from(format!("/proc/{pid}/fdinfo")).join(entry.file_name());
                let Ok(fields) = fs::read_to_string(info) else {
                    continue;
                };
                let flags = fields
                    .lines()
                    .find_map(|s| s.strip_prefix("flags:"))
                    .and_then(|s| i32::from_str_radix(s.trim(), 8).ok())
                    .unwrap_or(0);
                if flags & libc::O_ACCMODE == libc::O_RDONLY {
                    continue;
                }
                if let Some(parent) = path.parent()
                    && !self.directories.values().any(|p| p == parent)
                {
                    self.watch(parent);
                }
                if path
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= self.start)
                {
                    self.batch.add(path, Change::Modified, None);
                }
            }
        }
    }
    pub fn finish(mut self, _job: &Job, _root: u32, _streams: u64) -> Batch {
        self.drain();
        let mut observed = std::mem::replace(&mut self.batch, Batch::new(Source::Proc));
        if self.events.is_some() && !observed.items.is_empty() {
            // Inotify has no PID. Discard paths still changing after the job exits.
            std::thread::sleep(Duration::from_millis(24));
            self.drain();
            observed.partial |= self.batch.partial;
            observed
                .items
                .retain(|path, _| !self.batch.items.contains_key(path));
        }
        observed
    }
}
