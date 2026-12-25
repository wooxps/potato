use crate::plan::{Budget, MIB};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io,
    mem::size_of,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command},
    ptr,
    time::Instant,
};
use std::{os::windows::ffi::OsStrExt, path::Path};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        Diagnostics::ToolHelp::*,
        JobObjects::*,
        ProcessStatus::{
            K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
            PROCESS_MEMORY_COUNTERS_EX,
        },
        Threading::*,
    },
};

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn available_bytes(perf: &PERFORMANCE_INFORMATION) -> (u64, u64) {
    let pages = perf.CommitLimit.saturating_sub(perf.CommitTotal);
    let page_size = perf.PageSize as u64;
    (
        pages as u64 * page_size,
        perf.PhysicalAvailable as u64 * page_size,
    )
}

pub fn headroom(cap: Option<u32>, path: &Path) -> Result<()> {
    let mut perf = PERFORMANCE_INFORMATION::default();
    let mut free = 0;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide includes the trailing NUL and lives through the call.
    unsafe {
        check(K32GetPerformanceInfo(&mut perf, size_of_val(&perf) as u32))?;
        check(GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            ptr::null_mut(),
            ptr::null_mut(),
        ))?;
    }
    let (commit, available) = available_bytes(&perf);
    let requested = cap.unwrap_or_default() as u64;
    ensure!(
        commit >= (requested + 1536) * MIB && available >= (512 + requested / 3) * MIB,
        "Insufficient free memory for this run ({:.0} MiB available commit, {:.0} MiB physical). Close apps or lower ceiling_mib.",
        commit / MIB,
        available / MIB
    );
    ensure!(
        free >= 512 * MIB,
        "Less than 512 MiB free on the scratch volume"
    );
    Ok(())
}

pub struct Job(OwnedHandle);
impl Job {
    pub fn constrain(&self, c: &crate::conditions::Conditions) -> Result<()> {
        if let Some(rate) = c.upload_kib_s {
            let limits = JOBOBJECT_NET_RATE_CONTROL_INFORMATION {
                MaxBandwidth: rate * 1024,
                ControlFlags: JOB_OBJECT_NET_RATE_CONTROL_ENABLE
                    | JOB_OBJECT_NET_RATE_CONTROL_MAX_BANDWIDTH,
                ..Default::default()
            };
            // Windows copies the job settings before returning.
            unsafe {
                check(SetInformationJobObject(
                    self.raw(),
                    JobObjectNetRateControlInformation,
                    ptr::from_ref(&limits).cast(),
                    size_of_val(&limits) as u32,
                ))
            }
            .context("Cannot enforce the job upload limit")?;
        }
        Ok(())
    }
    pub fn new(b: &Budget) -> Result<Self> {
        // SAFETY: OwnedHandle takes the new job handle once. Windows copies the limits.
        unsafe {
            let job = CreateJobObjectW(ptr::null(), ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            let this = Self(OwnedHandle::from_raw_handle(job));
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
                        | JOB_OBJECT_LIMIT_JOB_MEMORY,
                    ActiveProcessLimit: 96,
                    ..Default::default()
                },
                JobMemoryLimit: usize::try_from(b.memory_mib as u64 * MIB)?,
                ..Default::default()
            };
            check(SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            ))
            .context("Cannot enforce memory limit")?;
            if b.cpu_percent < 100 {
                let cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                    ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                        | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                    Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                        CpuRate: b.cpu_percent * 100,
                    },
                };
                check(SetInformationJobObject(
                    job,
                    JobObjectCpuRateControlInformation,
                    ptr::from_ref(&cpu).cast(),
                    size_of_val(&cpu) as u32,
                ))
                .context("Cannot enforce CPU hard cap")?;
            }
            Ok(this)
        }
    }
    pub fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }
    pub fn spawn(
        &self,
        command: &mut Command,
        before: impl FnOnce(u32),
    ) -> Result<(Child, Instant)> {
        let mut child = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()
            .with_context(|| format!("Cannot launch {:?}", command.get_program()))?;
        // Assign the job before the child can start any other processes.
        let start = unsafe { check(AssignProcessToJobObject(self.raw(), child.as_raw_handle())) }
            .context("Failed to constrain child process")
            .and_then(|_| {
                before(child.id());
                resume(&child)
            });
        let start = match start {
            Ok(start) => start,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        Ok((child, start))
    }
    pub fn stop(&self) -> Result<()> {
        unsafe { check(TerminateJobObject(self.raw(), 1))? }
        Ok(())
    }
    pub fn accounting(&self) -> Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        let mut data = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            check(QueryInformationJobObject(
                self.raw(),
                JobObjectBasicAccountingInformation,
                ptr::from_mut(&mut data).cast(),
                size_of_val(&data) as u32,
                ptr::null_mut(),
            ))?;
        }
        Ok(data)
    }
    pub fn write_bytes(&self) -> Option<u64> {
        let mut data = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
        unsafe {
            check(QueryInformationJobObject(
                self.raw(),
                JobObjectBasicAndIoAccountingInformation,
                ptr::from_mut(&mut data).cast(),
                size_of_val(&data) as u32,
                ptr::null_mut(),
            ))
            .ok()?;
        }
        Some(data.IoInfo.WriteTransferCount)
    }
    pub fn active(&self) -> Result<bool> {
        Ok(self.accounting()?.ActiveProcesses != 0)
    }
    pub fn totals(&self) -> Result<(u64, u32)> {
        let a = self.accounting()?;
        Ok((
            ((a.TotalUserTime + a.TotalKernelTime) / 10) as u64,
            a.TotalProcesses,
        ))
    }
    pub fn peak(&self) -> Result<u64> {
        let mut data = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        unsafe {
            check(QueryInformationJobObject(
                self.raw(),
                JobObjectExtendedLimitInformation,
                ptr::from_mut(&mut data).cast(),
                size_of_val(&data) as u32,
                ptr::null_mut(),
            ))?;
        }
        Ok(data.PeakJobMemoryUsed as u64)
    }
}

// std::process::Child doesn't keep the primary thread handle.
fn resume(child: &Child) -> Result<Instant> {
    // SAFETY: Check each handle against its API's failure value before taking ownership.
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let snapshot = OwnedHandle::from_raw_handle(h);
        let mut item = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(snapshot.as_raw_handle(), &mut item);
        while more != 0 {
            if item.th32OwnerProcessID == child.id() {
                let t = OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
                    0,
                    item.th32ThreadID,
                );
                if t.is_null() {
                    return Err(io::Error::last_os_error().into());
                }
                let thread = OwnedHandle::from_raw_handle(t);
                // Windows may have reused the thread ID since the snapshot.
                ensure!(
                    GetProcessIdOfThread(thread.as_raw_handle()) == child.id(),
                    "Child exited before launch"
                );
                let started = Instant::now();
                ensure!(
                    ResumeThread(thread.as_raw_handle()) == 1,
                    "Could not resume workload"
                );
                return Ok(started);
            }
            item.dwSize = size_of::<THREADENTRY32>() as u32;
            more = Thread32Next(snapshot.as_raw_handle(), &mut item);
        }
    }
    bail!("Suspended workload has no usable thread")
}

use crate::trace::{Point, Process};
use windows_sys::Win32::Foundation::FILETIME;

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

impl Job {
    pub fn snapshot(&self, ms: u64) -> Option<(Point, Vec<Process>)> {
        #[repr(C)]
        struct Pids {
            total: u32,
            count: u32,
            ids: [usize; 96],
        }
        let mut pids = Pids {
            total: 0,
            count: 0,
            ids: [0; 96],
        };
        let stats = self.accounting().ok()?;
        let mut list = Vec::new();
        // The variable-length PID array has one slot per allowed process.
        unsafe {
            if QueryInformationJobObject(
                self.raw(),
                JobObjectBasicProcessIdList,
                ptr::from_mut(&mut pids).cast(),
                size_of_val(&pids) as u32,
                ptr::null_mut(),
            ) == 0
            {
                return None;
            }
            for &id in pids.ids.iter().take(pids.count as usize) {
                let h = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
                    0,
                    id as u32,
                );
                if h.is_null() {
                    continue;
                }
                let handle = OwnedHandle::from_raw_handle(h);
                let h = handle.as_raw_handle();
                let mut member = 0;
                if IsProcessInJob(h, self.raw(), &mut member) == 0 || member == 0 {
                    continue;
                }
                let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
                mem.cb = size_of_val(&mem) as u32;
                if K32GetProcessMemoryInfo(h, ptr::from_mut(&mut mem).cast(), mem.cb) == 0 {
                    continue;
                }
                let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
                GetProcessTimes(h, &mut start, &mut end, &mut kernel, &mut user);
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                let name = if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
                    String::from_utf16_lossy(&buf[..len as usize])
                        .rsplit('\\')
                        .next()
                        .unwrap_or("")
                        .to_string()
                } else {
                    format!("PID {id}")
                };
                list.push(Process {
                    pid: id as u32,
                    name,
                    bytes: mem.PrivateUsage as u64,
                    cpu_us: (ticks(kernel) + ticks(user)) / 10,
                });
            }
        }
        let point = Point {
            ms,
            bytes: list.iter().map(|p| p.bytes).sum(),
            cpu_us: ((stats.TotalUserTime + stats.TotalKernelTime) / 10) as u64,
        };
        Some((point, list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_memory_can_exceed_four_gib() {
        let perf = PERFORMANCE_INFORMATION {
            PageSize: 4096,
            CommitLimit: 3 << 20,
            CommitTotal: 1 << 20,
            PhysicalAvailable: 2 << 20,
            ..Default::default()
        };
        assert_eq!(available_bytes(&perf), (8192 * MIB, 8192 * MIB));
    }
}
