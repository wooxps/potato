use super::{Allocation, Hotspot, Profile};
use crate::job::Job;
use std::{
    collections::HashMap,
    ffi::CStr,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        Diagnostics::{Debug::*, ProcessSnapshotting::*},
        JobObjects::IsProcessInJob,
        Memory::*,
        ProcessStatus::K32GetModuleFileNameExW,
        Threading::*,
    },
};

#[derive(Default)]
pub struct Sampler {
    processes: HashMap<u32, Target>,
    next: u64,
    counts: HashMap<String, u64>,
    regions: Vec<Allocation>,
}

struct Target {
    handle: OwnedHandle,
    symbols: bool,
    locations: HashMap<u64, String>,
    refresh_at: u64,
    ticks: HashMap<u32, u64>,
    sizes: HashMap<usize, u64>,
    last_bytes: Option<u64>,
}

impl Drop for Target {
    fn drop(&mut self) {
        if self.symbols {
            unsafe {
                SymCleanup(self.handle.as_raw_handle());
            }
        }
    }
}

fn ticks(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

impl Target {
    fn open(pid: u32, job: &Job, ms: u64) -> Option<Self> {
        // Restrict snapshots to the active workload even if a PID has been recycled.
        unsafe {
            let raw = OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE,
                0,
                pid,
            );
            if raw.is_null() {
                return None;
            }
            let handle = OwnedHandle::from_raw_handle(raw);
            let mut member = 0;
            if IsProcessInJob(raw, job.raw(), &mut member) == 0 || member == 0 {
                return None;
            }
            let mut path = [0u16; 4096];
            let mut n = path.len() as u32;
            let mut search = vec![0u16];
            if QueryFullProcessImageNameW(raw, 0, path.as_mut_ptr(), &mut n) != 0
                && let Some(i) = path[..n as usize].iter().rposition(|c| *c == 92)
            {
                search = path[..i].to_vec();
                search.push(0);
            }
            SymSetOptions(
                SYMOPT_LOAD_LINES
                    | SYMOPT_UNDNAME
                    | SYMOPT_DEFERRED_LOADS
                    | SYMOPT_NO_PROMPTS
                    | SYMOPT_FAIL_CRITICAL_ERRORS,
            );
            let symbols = SymInitializeW(raw, search.as_ptr(), 1) != 0;
            Some(Self {
                handle,
                symbols,
                locations: HashMap::new(),
                // The first snapshot can precede the Windows loader.
                refresh_at: ms + 20,
                ticks: HashMap::new(),
                sizes: HashMap::new(),
                last_bytes: None,
            })
        }
    }

    fn location(&self, addr: u64) -> String {
        let h = self.handle.as_raw_handle();
        #[repr(C)]
        struct Buffer {
            info: SYMBOL_INFO,
            extra: [u8; 1024],
        }
        let mut buf = Buffer {
            info: SYMBOL_INFO {
                SizeOfStruct: size_of::<SYMBOL_INFO>() as u32,
                MaxNameLen: 1024,
                ..Default::default()
            },
            extra: [0; 1024],
        };
        // DbgHelp appends the name to SYMBOL_INFO. Copy the line before its next call.
        unsafe {
            if self.symbols && SymFromAddr(h, addr, ptr::null_mut(), &mut buf.info) != 0 {
                let offset = std::mem::offset_of!(SYMBOL_INFO, Name);
                let name = std::slice::from_raw_parts(
                    ptr::from_ref(&buf).cast::<u8>().add(offset),
                    (buf.info.NameLen as usize).min(1024),
                );
                let mut label = String::from_utf8_lossy(name).into_owned();
                let mut line = IMAGEHLP_LINE64 {
                    SizeOfStruct: size_of::<IMAGEHLP_LINE64>() as u32,
                    ..Default::default()
                };
                let mut delta = 0;
                if SymGetLineFromAddr64(h, addr, &mut delta, &mut line) != 0
                    && !line.FileName.is_null()
                {
                    let path = CStr::from_ptr(line.FileName.cast()).to_string_lossy();
                    let file = path.rsplit(['\\', '/']).next().unwrap_or("");
                    label.push_str(&format!(" · {file}:{}", line.LineNumber));
                }
                return label;
            }
            // A module-relative offset is comparable across launches with ASLR.
            let mut region = MEMORY_BASIC_INFORMATION::default();
            if VirtualQueryEx(h, addr as *const _, &mut region, size_of_val(&region)) != 0
                && region.Type == MEM_IMAGE
            {
                let mut buf = [0u16; 4096];
                let n = K32GetModuleFileNameExW(
                    h,
                    region.AllocationBase,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                ) as usize;
                if n > 0 && n < buf.len() {
                    let path = String::from_utf16_lossy(&buf[..n]);
                    let name = path.rsplit('\\').next().unwrap_or("");
                    let offset = addr.saturating_sub(region.AllocationBase as usize as u64);
                    return format!("{name}+0x{offset:x}");
                }
            }
        }
        format!("0x{addr:x} (no symbol)")
    }

    fn sample(&mut self) -> Vec<u64> {
        let mut ips = vec![];
        #[cfg(target_arch = "x86_64")]
        let flags = CONTEXT_CONTROL_AMD64;
        #[cfg(target_arch = "x86")]
        let flags = CONTEXT_CONTROL_X86;
        #[cfg(target_arch = "aarch64")]
        let flags = CONTEXT_CONTROL_ARM64;
        // Thread contexts belong to the local snapshot. Never suspend threads manually.
        unsafe {
            let mut snap = ptr::null_mut();
            if PssCaptureSnapshot(
                self.handle.as_raw_handle(),
                PSS_CAPTURE_THREADS | PSS_CAPTURE_THREAD_CONTEXT,
                flags,
                &mut snap,
            ) != 0
            {
                return ips;
            }
            let mut marker = ptr::null_mut();
            if PssWalkMarkerCreate(ptr::null(), &mut marker) == 0 {
                let mut e = PSS_THREAD_ENTRY::default();
                let mut active = HashMap::with_capacity(self.ticks.len());
                for _ in 0..512 {
                    if PssWalkSnapshot(
                        snap,
                        PSS_WALK_THREADS,
                        marker,
                        ptr::from_mut(&mut e).cast(),
                        size_of_val(&e) as u32,
                    ) != 0
                    {
                        break;
                    }
                    let now = ticks(e.KernelTime) + ticks(e.UserTime);
                    let previous = self.ticks.get(&e.ThreadId).copied().unwrap_or_default();
                    active.insert(e.ThreadId, now);
                    if now <= previous
                        || e.ContextRecord.is_null()
                        || (e.SizeOfContextRecord as usize) < size_of::<CONTEXT>()
                    {
                        continue;
                    }
                    let ctx = ptr::read_unaligned(e.ContextRecord);
                    #[cfg(target_arch = "x86_64")]
                    ips.push(ctx.Rip);
                    #[cfg(target_arch = "x86")]
                    ips.push(u64::from(ctx.Eip));
                    #[cfg(target_arch = "aarch64")]
                    ips.push(ctx.Pc);
                }
                self.ticks = active;
                PssWalkMarkerFree(marker);
            }
            PssFreeSnapshot(GetCurrentProcess(), snap);
        }
        ips
    }

    fn memory(&mut self, bytes: u64, ms: u64, name: &str, out: &mut Vec<Allocation>) {
        if self.last_bytes == Some(bytes) {
            return;
        }
        let initial = self.last_bytes.replace(bytes).is_none();
        let mut sizes = HashMap::<usize, u64>::new();
        let mut address = 0usize;
        for _ in 0..8192 {
            let mut m = MEMORY_BASIC_INFORMATION::default();
            if unsafe {
                VirtualQueryEx(
                    self.handle.as_raw_handle(),
                    address as *const _,
                    &mut m,
                    size_of_val(&m),
                )
            } == 0
            {
                break;
            }
            if m.State == MEM_COMMIT && m.Type == MEM_PRIVATE {
                *sizes.entry(m.AllocationBase as usize).or_default() += m.RegionSize as u64;
            }
            let Some(next) = (m.BaseAddress as usize).checked_add(m.RegionSize) else {
                break;
            };
            if next <= address {
                break;
            }
            address = next;
        }
        if !initial {
            for (base, amount) in &sizes {
                let growth =
                    amount.saturating_sub(self.sizes.get(base).copied().unwrap_or_default());
                if growth >= 64 * 1024 {
                    out.push(Allocation {
                        location: format!("{name} · private region 0x{base:x}"),
                        bytes: growth,
                        ms: Some(ms),
                    });
                }
            }
            out.sort_by_key(|a| std::cmp::Reverse(a.bytes));
            out.truncate(10);
        }
        self.sizes = sizes;
    }
}

impl Sampler {
    pub fn poll(&mut self, job: &Job, ms: u64) {
        if ms < self.next {
            return;
        }
        self.next = ms + 10;
        let Some((_, mut list)) = job.snapshot(ms) else {
            return;
        };
        self.processes
            .retain(|id, _| list.iter().any(|p| p.pid == *id));
        list.sort_by_key(|p| std::cmp::Reverse(p.cpu_us));
        for process in list.into_iter().take(6) {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                self.processes.entry(process.pid)
            {
                let Some(t) = Target::open(process.pid, job, ms) else {
                    continue;
                };
                entry.insert(t);
            }
            let t = self.processes.get_mut(&process.pid).unwrap();
            let name = &process.name;
            if ms >= t.refresh_at {
                t.locations.clear();
                t.refresh_at = ms + 1000;
                if t.symbols {
                    unsafe {
                        SymRefreshModuleList(t.handle.as_raw_handle());
                    }
                }
            }
            for ip in t.sample().into_iter().filter(|v| *v != 0).take(16) {
                if let Some(key) = t.locations.get(&ip)
                    && let Some(count) = self.counts.get_mut(key)
                {
                    *count += 1;
                    continue;
                }
                let key = format!("{name} · {}", t.location(ip));
                if t.locations.len() < 1024 {
                    t.locations.insert(ip, key.clone());
                }
                if let Some(count) = self.counts.get_mut(&key) {
                    *count += 1;
                } else if self.counts.len() < 4096 {
                    self.counts.insert(key, 1);
                }
            }
            t.memory(process.bytes, ms, name, &mut self.regions);
        }
    }

    pub fn finish(self) -> Profile {
        Profile {
            hotspots: self
                .counts
                .into_iter()
                .map(|(location, weight)| Hotspot { location, weight })
                .collect(),
            allocations: self.regions,
            ..Default::default()
        }
    }
}

pub struct HeapSession {
    tool: std::path::PathBuf,
    name: String,
    path: std::path::PathBuf,
    active: bool,
}

impl HeapSession {
    pub fn start(pid: u32, dir: &std::path::Path) -> Result<Self, String> {
        let tool = std::path::PathBuf::from(
            r"C:\Program Files (x86)\Windows Kits\10\Windows Performance Toolkit\xperf.exe",
        );
        if !tool.is_file() {
            return Err("Heap stacks unavailable. Install the Windows Performance Toolkit for optional ETL capture.".into());
        }
        let name = format!("PotatoHeap-{}-{pid}", std::process::id());
        let path = dir.join(format!("{name}.etl"));
        if path.exists() {
            return Err("Heap trace already exists".into());
        }
        let result = std::process::Command::new(&tool)
            .args([
                "-start",
                &name,
                "-heap",
                "-Pid",
                &pid.to_string(),
                "-BufferSize",
                "256",
                "-MinBuffers",
                "8",
                "-MaxBuffers",
                "32",
                "-stackwalk",
                "HeapAlloc+HeapRealloc",
                "-FileMode",
                "Circular",
                "-MaxFile",
                "64",
                "-f",
            ])
            .arg(&path)
            .output();
        if !result.is_ok_and(|o| o.status.success()) {
            return Err("Windows declined heap tracing. Check tracing permissions.".into());
        }
        Ok(Self {
            tool,
            name,
            path,
            active: true,
        })
    }

    pub fn finish(&mut self) -> String {
        if self.active
            && std::process::Command::new(&self.tool)
                .args(["-stop", &self.name])
                .output()
                .is_ok_and(|o| o.status.success())
        {
            self.active = false
        }
        if self.active {
            return format!(
                "Unable to stop trace {}. Run xperf -stop {}",
                self.name, self.name
            );
        }
        if self.path.is_file() {
            format!(
                "Heap allocation stacks · {}.etl (open in Windows Performance Analyzer)",
                self.name
            )
        } else {
            "Heap trace unavailable".into()
        }
    }
}
impl Drop for HeapSession {
    fn drop(&mut self) {
        if self.active {
            self.finish();
        }
    }
}
