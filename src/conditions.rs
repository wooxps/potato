pub mod disk;
use crate::plan::relative;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    hash::{BuildHasher, RandomState},
    io::{self, BufRead, BufReader, Read, Seek, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::ChildStdin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(clap::Args, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Conditions {
    /// Feed --stdin at this many KiB/s
    #[arg(long)]
    pub stdin_kib_s: Option<u64>,
    /// Run an isolated, disposable WebDAV disk at {disk_url} ({disk} via Windows WebClient)
    #[arg(long)]
    pub virtual_disk: bool,
    /// Simulated disk latency per operation
    #[arg(long)]
    pub disk_latency_ms: Option<u64>,
    /// Total writable virtual disk capacity (up to 32768 KiB)
    #[arg(long)]
    pub disk_capacity_kib: Option<u64>,
    /// Interrupt the first virtual disk write larger than this many bytes
    #[arg(long)]
    pub disk_cut_after: Option<u64>,
    /// Limit virtual disk or Linux project device reads and writes in KiB/s
    #[arg(long)]
    pub disk_kib_s: Option<u64>,
    /// Limit outgoing traffic for the process tree in KiB/s (Windows)
    #[arg(long)]
    pub upload_kib_s: Option<u64>,
    /// Serve a local fixture at {url} for this run
    #[arg(long)]
    pub http_file: Option<String>,
    /// Limit fixture downloads in KiB/s
    #[arg(long)]
    pub http_kib_s: Option<u64>,
    /// Delay each fixture response
    #[arg(long)]
    pub http_delay_ms: Option<u64>,
    /// Disconnect the first fixture download after this many bytes
    #[arg(long)]
    pub http_cut_after: Option<u64>,
}

impl Conditions {
    pub fn validate(&self, has_stdin: bool) -> Result<()> {
        for value in [
            self.stdin_kib_s,
            self.disk_kib_s,
            self.upload_kib_s,
            self.http_kib_s,
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                (1..=16 * 1024 * 1024).contains(&value),
                "Use 1 to 16777216 KiB/s"
            );
        }
        ensure!(
            self.stdin_kib_s.is_none() || has_stdin,
            "stdin_kib_s requires stdin"
        );
        ensure!(
            self.disk_kib_s.is_none() || self.virtual_disk || cfg!(target_os = "linux"),
            "Use --virtual-disk for simulated storage. Native disk limits need Linux cgroup v2."
        );
        ensure!(
            self.upload_kib_s.is_none() || cfg!(windows),
            "Upload limits require Windows Job Objects"
        );
        ensure!(
            self.http_file.is_some()
                || (self.http_kib_s.is_none()
                    && self.http_delay_ms.is_none()
                    && self.http_cut_after.is_none()),
            "HTTP conditions require --http-file"
        );
        ensure!(
            self.virtual_disk
                || (self.disk_latency_ms.is_none()
                    && self.disk_capacity_kib.is_none()
                    && self.disk_cut_after.is_none()),
            "Disk simulation requires --virtual-disk"
        );
        ensure!(
            self.disk_capacity_kib.unwrap_or_default() <= 32768
                && self.disk_latency_ms.unwrap_or_default() <= 60000,
            "Use up to 32768 KiB capacity and up to 60000 ms latency"
        );
        if let Some(f) = &self.http_file {
            ensure!(
                relative(Path::new(f)),
                "Use a project-relative HTTP fixture"
            );
            ensure!(
                self.http_delay_ms.unwrap_or(0) <= 60_000,
                "Use at most 60000 ms HTTP delay"
            );
        }
        Ok(())
    }

    pub fn labels(&self) -> Vec<String> {
        let mut labels = vec![];
        if self.virtual_disk {
            labels.push(format!(
                "Virtual disk · {} KiB · {} ms",
                self.disk_capacity_kib.unwrap_or(32768),
                self.disk_latency_ms.unwrap_or_default()
            ));
            if let Some(cut) = self.disk_cut_after {
                labels.push(format!("First write interrupted at {cut} bytes"))
            }
        }
        for (label, rate) in [
            ("stdin", self.stdin_kib_s),
            ("disk", self.disk_kib_s),
            ("upload", self.upload_kib_s),
            ("HTTP", self.http_kib_s),
        ] {
            if let Some(rate) = rate {
                labels.push(format!("{label} {rate} KiB/s"))
            }
        }
        if let Some(ms) = self.http_delay_ms {
            labels.push(format!("HTTP delay {ms} ms"))
        }
        if let Some(n) = self.http_cut_after {
            labels.push(format!("First disconnect at {n} bytes"))
        }
        labels
    }
}

fn wait(until: Instant, cancel: &AtomicBool) -> bool {
    while !cancel.load(Ordering::Acquire) {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    false
}

fn send(
    mut src: impl Read,
    mut dest: impl Write,
    rate: Option<u64>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let mut buf = [0u8; 16384];
    let chunk = rate.map_or(buf.len(), |r| {
        ((r * 1024 / 40).min(buf.len() as u64) as usize).max(1)
    });
    let start = Instant::now();
    let mut sent = 0u64;
    while !cancel.load(Ordering::Acquire) {
        let n = src.read(&mut buf[..chunk])?;
        if n == 0 {
            break;
        }
        sent += n as u64;
        if let Some(r) = rate
            && !wait(
                start + Duration::from_secs_f64(sent as f64 / (r * 1024) as f64),
                cancel,
            )
        {
            break;
        }
        dest.write_all(&buf[..n])?;
    }
    Ok(())
}

struct Server {
    listener: TcpListener,
    token: String,
    file: File,
    len: u64,
    conditions: Conditions,
}
impl Server {
    fn serve(mut self, cancel: Arc<AtomicBool>) -> Result<usize> {
        let mut gets = 0;
        let mut connections = 0;
        while !cancel.load(Ordering::Acquire) {
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    connections += 1;
                    ensure!(connections <= 64, "HTTP fixture exceeded 64 connections");
                    if let Err(e) = self.respond(&mut stream, &mut gets, &cancel)
                        && !matches!(
                            e.kind(),
                            io::ErrorKind::BrokenPipe
                                | io::ErrorKind::ConnectionAborted
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::UnexpectedEof
                        )
                    {
                        return Err(e.into());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(gets)
    }
    fn respond(
        &mut self,
        stream: &mut TcpStream,
        gets: &mut usize,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        // Windows inherits the listener's nonblocking mode on accepted sockets.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_millis(250)))?;
        stream.set_write_timeout(Some(Duration::from_millis(250)))?;
        let mut reader = BufReader::new(stream.take(8192));
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut words = line.split_ascii_whitespace();
        let method = words.next();
        let head = method == Some("HEAD");
        if (!head && method != Some("GET")) || words.next() != Some(&self.token) {
            return stream.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
        }
        let start = Instant::now();
        loop {
            line.clear();
            if cancel.load(Ordering::Acquire)
                || start.elapsed() > Duration::from_secs(1)
                || reader.read_line(&mut line)? == 0
            {
                return Ok(());
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        let c = &self.conditions;
        if !wait(
            Instant::now() + Duration::from_millis(c.http_delay_ms.unwrap_or(0)),
            cancel,
        ) {
            return Ok(());
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
            self.len
        )?;
        if !head {
            *gets += 1;
            let count = if *gets == 1 {
                c.http_cut_after.unwrap_or(self.len)
            } else {
                self.len
            };
            self.file.rewind()?;
            send((&self.file).take(count), stream, c.http_kib_s, cancel)?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Feeds {
    pub url: Option<String>,
    pub disk: Option<disk::Disk>,
    cancel: Arc<AtomicBool>,
    server: Option<JoinHandle<Result<usize>>>,
    stdin: Option<JoinHandle<io::Result<()>>>,
}

impl Feeds {
    pub fn new(c: &Conditions) -> Result<Self> {
        let mut this = Self::default();
        if c.virtual_disk {
            this.disk = Some(disk::Disk::new(c)?);
        }
        if let Some(path) = &c.http_file {
            let file = File::open(path)?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && c.http_cut_after.is_none_or(|n| n < meta.len()),
                "Use a regular HTTP fixture and disconnect before its end"
            );
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            listener.set_nonblocking(true)?;
            let token = format!(
                "/{:016x}{:016x}",
                RandomState::new().hash_one(0u64),
                RandomState::new().hash_one(1u64)
            );
            this.url = Some(format!("http://{}{}", listener.local_addr()?, token));
            let server = Server {
                listener,
                token,
                file,
                len: meta.len(),
                conditions: c.clone(),
            };
            let cancel = this.cancel.clone();
            this.server = Some(thread::Builder::new().spawn(move || server.serve(cancel))?);
        }
        Ok(this)
    }

    pub fn feed(&mut self, input: File, pipe: ChildStdin, rate: u64) -> Result<()> {
        let cancel = self.cancel.clone();
        self.stdin =
            Some(thread::Builder::new().spawn(move || send(input, pipe, Some(rate), &cancel))?);
        Ok(())
    }

    pub fn finish(&mut self) -> Result<()> {
        self.cancel.store(true, Ordering::Release);
        if let Some(handle) = self.stdin.take()
            && let Err(err) = handle.join().ok().context("stdin thread failed")?
            && err.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(err.into());
        }
        if let Some(handle) = self.server.take() {
            let gets = handle.join().ok().context("HTTP fixture failed")??;
            ensure!(
                gets > 0 || self.disk.is_some(),
                "No GET received by the HTTP fixture. Pass {{url}} to the program."
            );
        }
        Ok(())
    }
}

impl Drop for Feeds {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release)
    }
}
