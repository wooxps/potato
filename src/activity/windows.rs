use super::{Batch, Change, Source};
use crate::{job::Job, plan::Workload};
use std::{collections::BTreeSet, thread, time::Duration};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::PathBuf,
    ptr,
};
use windows_sys::Win32::{
    Foundation::ERROR_IO_INCOMPLETE,
    Storage::FileSystem::*,
    System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
};
#[path = "etw.rs"]
mod etw;

pub struct Monitor {
    watchers: Vec<Watch>,
    batch: Batch,
    trace: Option<etw::Session>,
    ambient: Option<BTreeSet<PathBuf>>,
}

fn volumes() -> Vec<PathBuf> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = b'A' + i as u8;
            let path = [letter as u16, b':' as u16, b'\\' as u16, 0];
            // Removable and fixed disks only. Don't wake mapped network shares.
            matches!(unsafe { GetDriveTypeW(path.as_ptr()) }, 2 | 3)
                .then(|| PathBuf::from(OsString::from_wide(&path[..3])))
        })
        .collect()
}

impl Monitor {
    pub fn start(job: &Job, _w: &Workload, discover: bool) -> Self {
        let drives = volumes();
        if let Some(trace) = etw::Session::start(job, &drives) {
            return Self {
                watchers: vec![],
                batch: Batch::new(Source::Etw),
                trace: Some(trace),
                ambient: None,
            };
        }
        let mut batch = Batch::new(Source::Notifications);
        let mut watchers = Vec::new();
        for path in drives {
            match Watch::start(path) {
                Ok(w) => watchers.push(w),
                Err(_) => batch.partial = true,
            }
        }
        if watchers.is_empty() {
            batch.source = Source::Unavailable;
        }
        let mut monitor = Self {
            watchers,
            batch,
            trace: None,
            ambient: None,
        };
        if discover {
            let idle = monitor.idle();
            monitor.ambient = Some(idle);
        }
        monitor
    }

    // Reject paths that are also being changed while the workload isn't running.
    fn idle(&mut self) -> BTreeSet<PathBuf> {
        let mut events = Batch::new(Source::Notifications);
        for _ in 0..4 {
            thread::sleep(Duration::from_millis(20));
            for w in &mut self.watchers {
                w.poll(&mut events);
            }
        }
        self.batch.partial |= events.partial;
        events.items.into_keys().collect()
    }

    pub fn poll(&mut self) {
        for w in &mut self.watchers {
            w.poll(&mut self.batch);
        }
    }

    pub fn finish(mut self, job: &Job, root: u32, streams: u64) -> Batch {
        if let Some(trace) = self.trace.take() {
            return trace.close(root);
        }
        self.poll();
        if let Some(mut idle) = self.ambient.take() {
            idle.extend(self.idle());
            self.batch.items.retain(|p, _| !idle.contains(p));
        }
        self.batch.written = job.write_bytes().map(|n| n.saturating_sub(streams));
        self.batch
    }
}

struct Watch {
    dir: File,
    path: PathBuf,
    buffer: Box<[u32]>,
    request: Box<OVERLAPPED>,
    pending: bool,
}

impl Watch {
    fn start(path: PathBuf) -> io::Result<Self> {
        let dir = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
            .open(&path)?;
        let mut w = Self {
            dir,
            path,
            buffer: vec![0; 16384].into_boxed_slice(),
            request: Box::default(),
            pending: false,
        };
        w.arm()?;
        Ok(w)
    }

    fn arm(&mut self) -> io::Result<()> {
        *self.request = OVERLAPPED::default();
        // Both allocations stay at fixed addresses until completion, including cancellation.
        self.pending = unsafe {
            ReadDirectoryChangesW(
                self.dir.as_raw_handle(),
                self.buffer.as_mut_ptr().cast(),
                (self.buffer.len() * 4) as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
                ptr::null_mut(),
                &mut *self.request,
                None,
            )
        } != 0;
        if !self.pending {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn poll(&mut self, batch: &mut Batch) {
        if !self.pending {
            return;
        }
        let mut bytes = 0;
        let done =
            unsafe { GetOverlappedResult(self.dir.as_raw_handle(), &*self.request, &mut bytes, 0) };
        if done == 0
            && io::Error::last_os_error().raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32)
        {
            return;
        }
        self.pending = false;
        if done == 0 || bytes == 0 || bytes as usize > self.buffer.len() * 4 {
            batch.partial = true;
        } else {
            let data = unsafe {
                std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), bytes as usize)
            };
            parse(data, &self.path, batch);
        }
        if self.arm().is_err() {
            batch.partial = true;
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.pending {
            unsafe {
                let mut ignored = 0;
                CancelIoEx(self.dir.as_raw_handle(), &*self.request);
                GetOverlappedResult(self.dir.as_raw_handle(), &*self.request, &mut ignored, 1);
            }
        }
    }
}

fn parse(mut data: &[u8], dir: &std::path::Path, batch: &mut Batch) {
    while data.len() >= 12 {
        let word = |i| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        let next = word(0) as usize;
        let size = word(8) as usize;
        if !size.is_multiple_of(2) || size > data.len() - 12 {
            batch.partial = true;
            break;
        }
        let wide: Vec<_> = data[12..12 + size]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        let path = dir.join(OsString::from_wide(&wide));
        match word(4) {
            FILE_ACTION_ADDED => batch.add(path, Change::Created, None),
            FILE_ACTION_MODIFIED => batch.add(path, Change::Modified, None),
            FILE_ACTION_RENAMED_NEW_NAME => batch.add(path, Change::Renamed, None),
            FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME => {
                batch.items.remove(&path);
            }
            _ => {}
        }
        if next == 0 {
            break;
        }
        if next < 12 + size || next > data.len() {
            batch.partial = true;
            break;
        }
        data = &data[next..];
    }
}
