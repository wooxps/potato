use crate::{
    gui::Probe,
    job::{self, Job},
    plan::{self, Budget, Click, MIB, Workload},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Sample {
    #[serde(skip)]
    pub profile: Option<crate::profile::Profile>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deep: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decoded: crate::content::Checks,
    pub elapsed_ms: u64,
    pub cpu_us: u64,
    pub peak_bytes: u64,
    pub processes: u32,
    pub ready_ms: Option<u64>,
    pub clicks: usize,
    pub exit: Option<i32>,
    #[serde(default)]
    pub reported_count: Option<u64>,
    pub stdout_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_stdout: Option<crate::signature::Signature>,
    pub files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signatures: BTreeMap<String, crate::signature::Signature>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
    pub problem: Option<String>,
    #[serde(default)]
    pub trace: crate::trace::Trace,
    #[serde(default)]
    pub activity: crate::activity::Activity,
    #[serde(default)]
    pub visual: Option<String>,
}
impl Sample {
    pub fn fail(&mut self, why: impl Into<String>) {
        if self.problem.is_none() {
            self.problem = Some(why.into());
        }
    }
}

// Read stdout and stderr concurrently so a full pipe can't block the child.
const OUTPUT_LIMIT: u64 = 8 * MIB;
fn drain(
    reader: impl Read + Send + 'static,
    overflow: Arc<AtomicBool>,
) -> std::io::Result<thread::JoinHandle<std::io::Result<Vec<u8>>>> {
    thread::Builder::new().spawn(move || {
        let mut bytes = vec![];
        let mut input = reader.take(OUTPUT_LIMIT + 1);
        input.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > OUTPUT_LIMIT {
            overflow.store(true, Ordering::Release);
        }
        Ok(bytes)
    })
}
fn collected(t: thread::JoinHandle<std::io::Result<Vec<u8>>>) -> Result<Vec<u8>> {
    Ok(t.join().map_err(|_| anyhow::anyhow!("Reader failed"))??)
}
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Record,
    Discover,
    Measure,
}

pub fn run(
    w: &Workload,
    b: &Budget,
    plan: &plan::Plan,
    mode: Mode,
    verbose: bool,
) -> Result<(Sample, Vec<Click>)> {
    let outputs = tempfile::Builder::new().prefix("potato-").tempdir()?;
    let (mut s, clicks) = execute(w, b, plan.timeout_ms, mode, verbose, outputs.path())?;
    if s.problem.is_none() && !w.verify.is_empty() {
        let verifier = Workload {
            name: format!("{} verifier", w.name),
            command: w.verify.clone(),
            declared_only: true,
            ..Workload::default()
        };
        let (check, _) = execute(
            &verifier,
            &plan.control(),
            plan.timeout_ms,
            Mode::Measure,
            verbose,
            outputs.path(),
        )?;
        if let Some(reason) = check.problem {
            s.fail(format!("Verifier failed: {reason}"));
        }
    }
    Ok((s, clicks))
}

fn execute(
    w: &Workload,
    b: &Budget,
    default_timeout: u64,
    mode: Mode,
    verbose: bool,
    outputs: &std::path::Path,
) -> Result<(Sample, Vec<Click>)> {
    job::headroom(Some(b.memory_mib), outputs)?;
    let job = Job::new(b)?;
    let conditions = w.conditions.clone().unwrap_or_default();
    job.constrain(&conditions)?;
    let mut feeds = crate::conditions::Feeds::new(&conditions)?;
    let mut input = w.stdin.as_ref().map(fs::File::open).transpose()?;
    let original_root = outputs.canonicalize()?;
    let dest = outputs.to_str().context("Non-UTF8 temporary path")?;
    let expand = |s: &String| {
        let mut value = s.replace("{out}", dest);
        if let Some(d) = &feeds.disk {
            value = value
                .replace("{disk_input}", &d.input)
                .replace("{disk_url}", &d.url)
                .replace("{disk}", &d.path);
        }
        match &feeds.url {
            Some(url) => value.replace("{url}", url),
            None => value,
        }
    };
    let mut command = Command::new(&w.command[0]);
    if let Some(d) = &feeds.disk {
        command
            .env("POTATO_DISK_INPUT", &d.input)
            .env("POTATO_DISK", &d.path)
            .env("POTATO_DISK_URL", &d.url);
    }
    if let Some(url) = &feeds.url {
        command.env("POTATO_URL", url);
    }
    command
        .args(w.command[1..].iter().map(expand))
        .envs(w.env.iter().map(|(k, v)| (k, expand(v))))
        .env("POTATO_OUT", dest)
        .stdin(if conditions.stdin_kib_s.is_some() {
            Stdio::piped()
        } else {
            input.take().map_or_else(Stdio::null, Stdio::from)
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let limit = w.timeout_ms.unwrap_or(default_timeout);
    let mut probe = Probe::default();
    let record = mode == Mode::Record;
    let gui = record || w.window_ms.is_some();
    let overflow = Arc::new(AtomicBool::new(false));
    let mut monitor = (!record && !w.declared_only)
        .then(|| crate::activity::Monitor::start(&job, w, mode == Mode::Discover));
    #[cfg(windows)]
    let mut heap = None;
    #[cfg(windows)]
    let (mut child, start) = job.spawn(&mut command, |pid| {
        if let Some(dir) = &w.trace_dir {
            heap = Some(crate::profile::HeapSession::start(pid, dir));
        }
    })?;
    #[cfg(target_os = "linux")]
    let (mut child, start) = job.spawn(&mut command)?;
    if let Some(rate) = conditions.stdin_kib_s {
        feeds.feed(
            input.context("Missing stdin")?,
            child.stdin.take().context("Missing stdin pipe")?,
            rate,
        )?;
    }
    let out = drain(child.stdout.take().unwrap(), overflow.clone())?;
    let err = drain(child.stderr.take().unwrap(), overflow.clone())?;
    #[cfg(windows)]
    let mut sampler = w.profile.then(crate::profile::Sampler::default);
    let mut trace = crate::trace::Trace::default();
    let mut last_check = 0;
    let mut issue = None;
    let mut stopped = false;
    loop {
        let ms = start.elapsed().as_millis() as u64;
        if overflow.load(Ordering::Acquire) {
            issue = Some("Output exceeded 8 MiB per stream".into());
            break;
        }
        let status = child.try_wait()?;
        if let Some(s) = status {
            if !s.success() {
                issue = Some(s.to_string());
                break;
            }
            if !job.active()? {
                if gui {
                    issue = Some("Exited before completing the window probe".into());
                }
                break;
            }
        }
        if ms >= limit {
            issue = Some(format!("Timeout at {limit} ms"));
            break;
        }
        if let Some(m) = &mut monitor {
            m.poll();
        }
        trace.poll(&job, ms);
        #[cfg(windows)]
        if let Some(p) = &mut sampler {
            p.poll(&job, ms);
        }
        if ms >= last_check + 100 {
            job::headroom(None, outputs)?;
            last_check = ms;
        }
        if gui {
            match probe.poll(&job, w, record, ms) {
                Ok(true) => {
                    stopped = true;
                    break;
                }
                Err(e) => {
                    issue = Some(e.to_string());
                    break;
                }
                Ok(false) => {}
            }
        }
        // A fixed sleep here would round short runs up to 8 ms.
        #[cfg(unix)]
        thread::sleep(Duration::from_millis(1));
        #[cfg(windows)]
        if status.is_none() {
            use std::os::windows::io::AsRawHandle;
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    child.as_raw_handle(),
                    8,
                );
            }
        } else {
            thread::sleep(Duration::from_millis(8));
        }
    }
    let elapsed_ms = start.elapsed().as_millis() as u64;
    if elapsed_ms > limit && issue.is_none() {
        issue = Some(format!("Exceeded {limit} ms deadline"));
    }
    let exit = child.try_wait()?.and_then(|s| s.code());
    if stopped || issue.is_some() {
        job.stop()?;
    }
    child.wait()?;
    let cleanup = Instant::now();
    while job.active()? {
        ensure!(
            cleanup.elapsed() < Duration::from_secs(3),
            "Job cleanup did not finish"
        );
        thread::sleep(Duration::from_millis(5));
    }
    if let Err(e) = feeds.finish()
        && issue.is_none()
    {
        issue = Some(format!("{e:#}"))
    }
    let (cpu_us, processes) = job.totals()?;
    #[cfg(target_os = "linux")]
    if job.oom()? {
        issue = Some("Memory limit triggered the OOM killer".into());
    }
    let peak = job.peak()?;
    let stdout = collected(out)?;
    let stderr = collected(err)?;
    let events = monitor.map(|m| m.finish(&job, child.id(), (stdout.len() + stderr.len()) as u64));
    drop(job);
    let activity = events
        .map(|events| events.finish(&original_root))
        .unwrap_or_default();
    let mut sample = Sample {
        #[cfg(windows)]
        profile: sampler.map(|p| p.finish()),
        #[cfg(target_os = "linux")]
        profile: None,
        deep: w.deep,
        decoded: BTreeMap::new(),
        elapsed_ms,
        cpu_us,
        peak_bytes: peak,
        processes,
        ready_ms: probe.ready,
        clicks: probe.index,
        exit,
        reported_count: None,
        binary_stdout: if w.stdout == plan::Stdout::Auto {
            crate::signature::Signature::binary(&stdout)
        } else {
            None
        },
        stdout_sha256: (!stdout.is_empty()).then(|| plan::hash(&stdout)),
        files: BTreeMap::new(),
        signatures: BTreeMap::new(),
        conditions: conditions.labels(),
        problem: issue,
        trace,
        activity,
        visual: probe.visual,
    };
    #[cfg(windows)]
    if let Some(mut session) = heap
        && let Some(p) = &mut sample.profile
    {
        p.notes.push(match &mut session {
            Ok(session) => session.finish(),
            Err(e) => e.clone(),
        });
    }
    if overflow.load(Ordering::Acquire) {
        sample.fail("Output exceeded 8 MiB per stream");
    }
    if let Some(pattern) = &w.count_pattern {
        let text = String::from_utf8_lossy(&stdout);
        let re = regex::Regex::new(pattern)?;
        let total = re.captures_iter(&text).try_fold(0_u64, |n, c| {
            n.checked_add(c.get(1)?.as_str().parse::<u64>().ok()?)
        });
        sample.reported_count = total;
        if total.unwrap_or_default() == 0 {
            sample.fail("Missing, invalid or zero test count");
        }
    }
    if !w.contains.is_empty() {
        let text = String::from_utf8_lossy(&stdout);
        for (idx, s) in w.contains.iter().enumerate() {
            if !text.contains(s) {
                sample.fail(format!("Missing stdout assertion {}", idx + 1));
            }
        }
    }
    if sample.problem.is_none() {
        let root = original_root;
        ensure!(
            outputs.canonicalize()? == root,
            "The workload replaced its output directory"
        );
        if let Some(disk) = &mut feeds.disk
            && let Err(e) = disk.finish(&root)
        {
            sample.fail(format!("{e:#}"))
        }
        match crate::outputs::collect(&root, w, &mut sample.signatures) {
            Ok(files) => sample.files = files,
            Err(e) => sample.fail(format!("{e:#}")),
        }
        if w.deep
            && sample.problem.is_none()
            && let Err(e) = crate::content::collect(&mut sample, w, &root, &stdout)
        {
            sample.fail(format!("{e:#}"));
        }
        if !w.verify.is_empty() && sample.problem.is_none() {
            fs::File::create_new(root.join(".potato-stdout"))?.write_all(&stdout)?;
        }
    }
    if verbose {
        for (label, data) in [("stdout", stdout), ("stderr", stderr)] {
            if data.is_empty() {
                continue;
            }
            if data.contains(&0) || std::str::from_utf8(&data).is_err() {
                eprintln!("[{} {label}] {} binary bytes", w.name, data.len());
                continue;
            }
            let tail = &data[data.len().saturating_sub(4096)..];
            let safe: String = String::from_utf8_lossy(tail)
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .collect();
            let _ = writeln!(std::io::stderr(), "[{} {label}]\n{safe}", w.name);
        }
    }
    Ok((sample, probe.trace))
}
