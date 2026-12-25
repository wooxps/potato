use crate::{
    plan::{Budget, MIB},
    trace::{Point, Process},
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    env, fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Instant,
};

fn field(file: &Path, key: &str) -> Result<u64> {
    let text = fs::read_to_string(file)?;
    let line = text
        .lines()
        .find(|s| s.split_whitespace().next() == Some(key))
        .context("Missing accounting field")?;
    Ok(line
        .split_whitespace()
        .nth(1)
        .context("Missing counter")?
        .parse()?)
}

pub fn headroom(cap: Option<u32>, dir: &Path) -> Result<()> {
    let kb = field(Path::new("/proc/meminfo"), "MemAvailable:")?;
    ensure!(
        kb / 1024 >= 512 + u64::from(cap.unwrap_or(0)) / 3,
        "Insufficient available memory"
    );
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    let mut buf = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the structure on success.
    let stats = unsafe {
        if libc::statvfs(path.as_ptr(), buf.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        buf.assume_init()
    };
    ensure!(
        stats.f_bavail.saturating_mul(stats.f_frsize) >= 512 * MIB,
        "Low scratch disk space"
    );
    Ok(())
}

pub struct Job {
    dir: PathBuf,
    seen: RefCell<BTreeSet<u32>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.stop();
        for _ in 0..20 {
            if fs::remove_dir(&self.dir).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

impl Job {
    pub fn constrain(&self, c: &crate::conditions::Conditions) -> Result<()> {
        if let Some(rate) = c.disk_kib_s
            && !c.virtual_disk
        {
            use std::os::unix::fs::MetadataExt;
            let dev = fs::metadata(".")?.dev();
            let device = format!("{}:{}", libc::major(dev), libc::minor(dev));
            let bps = rate * 1024;
            fs::OpenOptions::new()
                .write(true)
                .open(self.dir.join("io.max"))
                .context("Enable the io controller in the delegated cgroup")?
                .write_all(format!("{device} rbps={bps} wbps={bps}").as_bytes())
                .context("Cannot enforce disk limit on the project device")?;
        }
        Ok(())
    }
    pub fn new(b: &Budget) -> Result<Self> {
        let parent = if let Some(p) = env::var_os("POTATO_CGROUP") {
            PathBuf::from(p)
        } else {
            let path = fs::read_to_string("/proc/self/cgroup")?;
            let rel = path
                .lines()
                .find_map(|s| s.strip_prefix("0::/"))
                .context("Potato requires cgroup v2")?;
            Path::new("/sys/fs/cgroup").join(rel)
        };
        let parent = parent.canonicalize()?;
        ensure!(
            parent.starts_with("/sys/fs/cgroup") && parent.join("cgroup.controllers").exists(),
            "POTATO_CGROUP must be a delegated cgroup v2 directory"
        );
        let dir = parent.join(format!("potato-{}", std::process::id()));
        fs::create_dir(&dir).context("Set POTATO_CGROUP to a writable delegated subtree with memory, pids and cpu controllers enabled")?;
        let job = Self {
            dir,
            seen: RefCell::default(),
        };
        ensure!(
            job.dir.join("cgroup.kill").exists() && job.dir.join("memory.peak").exists(),
            "Need cgroup.kill and memory.peak"
        );
        let put = |name: &str, value: &str| -> Result<()> {
            let file = job.dir.join(name);
            fs::OpenOptions::new()
                .write(true)
                .open(&file)
                .with_context(|| format!("Required cgroup control {name} unavailable"))?
                .write_all(value.as_bytes())?;
            Ok(())
        };
        put("memory.max", &(u64::from(b.memory_mib) * MIB).to_string())?;
        if job.dir.join("memory.swap.max").exists() {
            put("memory.swap.max", "0")?;
        }
        put("memory.oom.group", "1")?;
        put("pids.max", "96")?;
        let cpus = std::thread::available_parallelism()?.get();
        put(
            "cpu.max",
            &format!("{} 100000", cpus * b.cpu_percent as usize * 1000),
        )?;
        Ok(job)
    }
    pub fn spawn(&self, cmd: &mut Command) -> Result<(Child, Instant)> {
        let mut procs = fs::OpenOptions::new()
            .write(true)
            .open(self.dir.join("cgroup.procs"))?;
        // Writing zero moves the calling child into the cgroup before exec.
        unsafe {
            cmd.pre_exec(move || procs.write_all(b"0"));
        }
        let start = Instant::now();
        let child = cmd.spawn()?;
        self.seen.borrow_mut().insert(child.id());
        Ok((child, start))
    }
    pub fn stop(&self) -> Result<()> {
        fs::write(self.dir.join("cgroup.kill"), "1")?;
        Ok(())
    }
    pub fn members_file(&self) -> PathBuf {
        self.dir.join("cgroup.procs")
    }
    pub fn active(&self) -> Result<bool> {
        Ok(field(&self.dir.join("cgroup.events"), "populated")? != 0)
    }
    pub fn peak(&self) -> Result<u64> {
        Ok(fs::read_to_string(self.dir.join("memory.peak"))?
            .trim()
            .parse()?)
    }
    pub fn totals(&self) -> Result<(u64, u32)> {
        Ok((
            field(&self.dir.join("cpu.stat"), "usage_usec")?,
            self.seen.borrow().len() as u32,
        ))
    }
    pub fn oom(&self) -> Result<bool> {
        Ok(field(&self.dir.join("memory.events"), "oom_kill")? > 0)
    }
    pub fn snapshot(&self, ms: u64) -> Option<(Point, Vec<Process>)> {
        let bytes = fs::read_to_string(self.dir.join("memory.current"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let cpu_us = self.totals().ok()?.0;
        let pids = fs::read_to_string(self.dir.join("cgroup.procs")).ok()?;
        let list = pids
            .lines()
            .filter_map(|id| {
                let pid = id.parse().ok()?;
                if self.seen.borrow().len() < 4096 {
                    self.seen.borrow_mut().insert(pid);
                }
                let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let (prefix, rest) = stat.rsplit_once(") ")?;
                let name = prefix.split_once('(')?.1.to_owned();
                let fields: Vec<_> = rest.split_whitespace().collect();
                let counter = |idx: usize| fields.get(idx)?.parse::<u64>().ok();
                let bytes = counter(21)? * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
                let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as u64;
                let cpu_us = (counter(11)? + counter(12)?) * 1_000_000 / ticks.max(1);
                Some(Process {
                    pid,
                    name,
                    bytes,
                    cpu_us,
                })
            })
            .collect();
        Some((Point { ms, bytes, cpu_us }, list))
    }
}
