use super::super::{Batch, Change, Source};
use crate::job::Job;
use std::{
    collections::{HashMap, HashSet},
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    ptr,
    sync::mpsc,
    thread,
};
use windows_sys::{
    Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::QueryDosDeviceW,
        System::{
            Diagnostics::Etw::*, IO::*, JobObjects::*, SystemServices::JOB_OBJECT_MSG_NEW_PROCESS,
        },
    },
    core::GUID,
};

const FILE: GUID = GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289);

#[repr(C)]
#[derive(Default)]
struct Properties {
    props: EVENT_TRACE_PROPERTIES,
    name: [u16; 32],
    file: [u16; 32],
}

pub struct Session {
    handle: CONTROLTRACE_HANDLE,
    props: Box<Properties>,
    reader: Option<thread::JoinHandle<Consumer>>,
    consumer: Option<PROCESSTRACE_HANDLE>,
}

impl Session {
    pub fn start(job: &Job, drives: &[PathBuf]) -> Option<Self> {
        let mut props = Box::<Properties>::default();
        props.props.Wnode.BufferSize = size_of::<Properties>() as u32;
        props.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        props.props.Wnode.ClientContext = 1;
        props.props.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        props.props.LogFileMode =
            EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;
        props.props.BufferSize = 64;
        props.props.MinimumBuffers = 4;
        props.props.MaximumBuffers = 24;
        let name: Vec<_> = format!("Potato-{}\0", std::process::id())
            .encode_utf16()
            .collect();
        let mut handle = CONTROLTRACE_HANDLE::default();
        if unsafe { StartTraceW(&mut handle, name.as_ptr(), &mut props.props) } != 0 {
            return None;
        }
        let mut session = Self {
            handle,
            props,
            reader: None,
            consumer: None,
        };
        let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1) };
        if port.is_null() {
            return None;
        }
        let port = unsafe { OwnedHandle::from_raw_handle(port) };
        let info = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: ptr::null_mut(),
            CompletionPort: port.as_raw_handle(),
        };
        if unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectAssociateCompletionPortInformation,
                ptr::from_ref(&info).cast(),
                size_of_val(&info) as u32,
            )
        } == 0
        {
            return None;
        }
        let mut state = Consumer::new(port, drives);
        let (ready, rx) = mpsc::sync_channel(1);
        session.reader = Some(
            thread::Builder::new()
                .spawn(move || {
                    let mut log = EVENT_TRACE_LOGFILEW::default();
                    let mut name = name;
                    log.LoggerName = name.as_mut_ptr();
                    log.Anonymous1.ProcessTraceMode =
                        PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_REAL_TIME;
                    log.Anonymous2.EventRecordCallback = Some(on_file);
                    log.Context = ptr::from_mut(&mut state).cast();
                    // ProcessTrace calls on_file on this thread and returns before state is moved.
                    unsafe {
                        let reader = OpenTraceW(&mut log);
                        if reader.Value != usize::MAX as u64 {
                            let _ = ready.send(reader);
                            if ProcessTrace(&reader, 1, ptr::null(), ptr::null()) != 0 {
                                state.batch.partial = true
                            }
                        }
                    }
                    state
                })
                .ok()?,
        );
        session.consumer = Some(rx.recv().ok()?);
        // Create, close, write, set information, rename and new-file events. No payload bytes.
        if unsafe {
            EnableTraceEx2(
                handle,
                &FILE,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                4,
                0x1eb0,
                0,
                1000,
                ptr::null(),
            )
        } != 0
        {
            return None;
        }
        Some(session)
    }

    fn stop(&mut self) -> bool {
        if self.handle.Value == 0 {
            return true;
        }
        let ok = unsafe {
            ControlTraceW(
                self.handle,
                ptr::null(),
                &mut self.props.props,
                EVENT_TRACE_CONTROL_STOP,
            )
        } == 0;
        self.handle = CONTROLTRACE_HANDLE::default();
        if !ok {
            self.disconnect()
        }
        ok
    }
    fn disconnect(&mut self) {
        if let Some(reader) = self.consumer.take() {
            unsafe {
                CloseTrace(reader);
            }
        }
    }
    pub fn close(mut self, root: u32) -> Batch {
        let stopped = self.stop();
        let result = self.reader.take().and_then(|r| r.join().ok());
        self.disconnect();
        let mut batch = Batch::new(Source::Etw);
        if let Some(mut state) = result {
            state.members();
            let known = state.pids.contains(&root);
            batch = state.batch;
            batch.partial |= !known;
        } else {
            batch.partial = true;
        }
        batch.partial |=
            !stopped || self.props.props.EventsLost > 0 || self.props.props.RealTimeBuffersLost > 0;
        batch
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
        self.disconnect();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

struct Consumer {
    port: OwnedHandle,
    pids: HashSet<u32>,
    devices: Vec<(String, PathBuf)>,
    open: HashMap<u64, PathBuf>,
    batch: Batch,
}

impl Consumer {
    fn new(port: OwnedHandle, drives: &[PathBuf]) -> Self {
        let devices = drives
            .iter()
            .filter_map(|p| {
                let mut buf = [0u16; 1024];
                let letter = [p.to_str()?.as_bytes()[0] as u16, 58, 0];
                if unsafe { QueryDosDeviceW(letter.as_ptr(), buf.as_mut_ptr(), 1024) } == 0 {
                    return None;
                }
                let n = buf.iter().position(|&c| c == 0)?;
                Some((
                    format!("{}\\", String::from_utf16_lossy(&buf[..n])),
                    p.clone(),
                ))
            })
            .collect();
        Self {
            port,
            pids: HashSet::new(),
            devices,
            open: HashMap::new(),
            batch: Batch::new(Source::Etw),
        }
    }
    fn members(&mut self) {
        let mut code = 0;
        let mut key = 0;
        let mut pid = ptr::null_mut();
        while unsafe {
            GetQueuedCompletionStatus(self.port.as_raw_handle(), &mut code, &mut key, &mut pid, 0)
        } != 0
        {
            if code == JOB_OBJECT_MSG_NEW_PROCESS {
                if self.pids.len() >= 4096 {
                    self.batch.partial = true;
                    break;
                }
                self.pids.insert(pid as u32);
            }
        }
    }

    fn accept(&mut self, pid: u32, id: u16, v: u8, width: usize, data: &[u8]) {
        let Some((file, change, name)) = decode(id, v, width, data) else {
            return;
        };
        if id == 14 {
            self.open.remove(&file);
            return;
        }
        if let Some(name) = name {
            let Some(path) = self
                .devices
                .iter()
                .find_map(|(dev, drive)| name.strip_prefix(dev).map(|rel| drive.join(rel)))
            else {
                return;
            };
            if self.open.len() >= 4096 {
                self.batch.partial = true;
                return;
            }
            self.open.insert(file, path);
        }
        if let (Some(op), Some(path)) = (change, self.open.get(&file)) {
            self.batch.add(path.clone(), op, Some(pid));
        }
    }
}

unsafe extern "system" fn on_file(event: *mut EVENT_RECORD) {
    let record = unsafe { &*event };
    let h = &record.EventHeader;
    if h.ProviderId.data1 != FILE.data1
        || h.ProviderId.data2 != FILE.data2
        || h.ProviderId.data3 != FILE.data3
        || h.ProviderId.data4 != FILE.data4
        || record.UserData.is_null()
    {
        return;
    }
    let ctx = unsafe { &mut *record.UserContext.cast::<Consumer>() };
    if !ctx.pids.contains(&h.ProcessId) {
        ctx.members();
        if !ctx.pids.contains(&h.ProcessId) {
            return;
        }
    }
    if h.EventDescriptor.Version > 1 {
        ctx.batch.partial = true;
        return;
    }
    // A 32-bit consumer on 64-bit Windows can receive 64-bit kernel pointers.
    let width = match u32::from(h.Flags)
        & (EVENT_HEADER_FLAG_32_BIT_HEADER | EVENT_HEADER_FLAG_64_BIT_HEADER)
    {
        EVENT_HEADER_FLAG_32_BIT_HEADER => 4,
        EVENT_HEADER_FLAG_64_BIT_HEADER => 8,
        _ => {
            ctx.batch.partial = true;
            return;
        }
    };
    let data = unsafe {
        std::slice::from_raw_parts(record.UserData.cast::<u8>(), record.UserDataLength as usize)
    };
    ctx.accept(
        h.ProcessId,
        h.EventDescriptor.Id,
        h.EventDescriptor.Version,
        width,
        data,
    );
}

fn decode(
    id: u16,
    version: u8,
    width: usize,
    data: &[u8],
) -> Option<(u64, Option<Change>, Option<String>)> {
    // Kernel-File v1 replaced the thread pointer before FileObject with a later DWORD.
    let (offset, thread_size) = match version {
        0 => (2 * width, width),
        1 => (width, 4),
        _ => return None,
    };
    // Write events start with a 64-bit byte offset on both architectures.
    let pos = if id == 16 { offset + 8 } else { offset };
    let object = match width {
        4 => u64::from(u32::from_le_bytes(data.get(pos..pos + 4)?.try_into().ok()?)),
        8 => u64::from_le_bytes(data.get(pos..pos + 8)?.try_into().ok()?),
        _ => return None,
    };
    let create_name = 2 * width + thread_size + 12;
    let info_class = 4 * width + thread_size;
    let wide = |at| -> Option<String> {
        let buf: Vec<_> = data
            .get(at..)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&c| c != 0)
            .collect();
        String::from_utf16(&buf).ok()
    };
    let (change, path) = match id {
        12 | 30 => (
            (id == 30).then_some(Change::Created),
            Some(wide(create_name)?),
        ),
        14 => (None, None),
        16 => (Some(Change::Modified), None),
        17 => {
            let class = data.get(info_class..info_class + 4)?;
            if u32::from_le_bytes(class.try_into().ok()?) != 20 {
                return None;
            }
            (Some(Change::Modified), None)
        }
        27 => (Some(Change::Renamed), Some(wide(info_class + 4)?)),
        _ => return None,
    };
    Some((object, change, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kernel_file_events_correlate_by_file_object() {
        let path = r"\Device\HarddiskVolume9\New Files\image.jpg";
        for (version, width, at, name, info) in [
            (0, 4, 8, 24, 20),
            (1, 4, 4, 24, 20),
            (0, 8, 16, 36, 40),
            (1, 8, 8, 32, 36),
        ] {
            let id: u64 = if width == 4 {
                0xfa12_3456
            } else {
                0xffff_abcd_fa12_3456
            };
            let bytes = &id.to_le_bytes()[..width];
            let mut create = vec![0u8; name];
            create[at..at + width].copy_from_slice(bytes);
            create.extend(path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            assert_eq!(
                decode(12, version, width, &create),
                Some((id, None, Some(path.into())))
            );
            assert_eq!(
                decode(30, version, width, &create),
                Some((id, Some(Change::Created), Some(path.into())))
            );
            let mut write = vec![0u8; 48];
            write[at + 8..at + 8 + width].copy_from_slice(bytes);
            assert_eq!(
                decode(16, version, width, &write),
                Some((id, Some(Change::Modified), None))
            );
            let mut change = vec![0u8; info];
            change[at..at + width].copy_from_slice(bytes);
            change.extend(20u32.to_le_bytes());
            assert_eq!(
                decode(17, version, width, &change),
                Some((id, Some(Change::Modified), None))
            );
            change.extend(&create[name..]);
            assert_eq!(
                decode(27, version, width, &change),
                Some((id, Some(Change::Renamed), Some(path.into())))
            );
            assert_eq!(decode(14, version, width, &change), Some((id, None, None)));
            assert!(decode(12, version, width, &create[..10]).is_none());
            assert!(decode(16, version, width, &write[..at + 8 + width - 1]).is_none());
        }
    }
}
