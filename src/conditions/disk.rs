use super::*;
use std::collections::BTreeMap;
use std::fmt::Write as _;

pub struct Disk {
    pub url: String,
    pub path: String,
    pub input: String,
    #[cfg(windows)]
    input_server: Option<JoinHandle<Result<bool>>>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<Store>>>,
}

struct Store {
    token: String,
    files: BTreeMap<String, Vec<u8>>,
    used: bool,
    interrupted: bool,
    c: Conditions,
}

impl Disk {
    pub fn new(c: &Conditions) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let token = format!(
            "{:016x}{:016x}",
            RandomState::new().hash_one(port),
            RandomState::new().hash_one(1u64)
        );
        let url = format!("http://127.0.0.1:{port}/{token}");
        let path = if cfg!(windows) {
            format!(r"\\127.0.0.1@{port}\DavWWWRoot\{token}")
        } else {
            url.clone()
        };
        let mut files = BTreeMap::new();
        if let Some(file) = &c.http_file {
            let mut input = vec![];
            File::open(file)?
                .take(32 * 1024 * 1024 + 1)
                .read_to_end(&mut input)?;
            ensure!(
                input.len() <= 32 * 1024 * 1024,
                "Virtual disk input exceeds 32 MiB"
            );
            files.insert("input".into(), input);
        }
        let mut store = Store {
            token: format!("/{token}"),
            files,
            c: c.clone(),
            used: false,
            interrupted: false,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        #[cfg(windows)]
        let (input, input_server) = if let Some(file) = &c.http_file {
            let input = format!(r"\\.\pipe\potato-{}", store.token.trim_start_matches('/'));
            let handle = serve_pipe(&input, File::open(file)?, c.clone(), cancel.clone())?;
            (input, Some(handle))
        } else {
            (String::new(), None)
        };
        #[cfg(target_os = "linux")]
        let input = format!("{url}/input");
        let handle = thread::Builder::new().spawn(move || {
            let mut count = 0;
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        count += 1;
                        ensure!(count <= 512, "Virtual disk exceeded 512 requests");
                        if let Err(e) = store.respond(&mut stream, &stop)
                            && !matches!(
                                e.kind(),
                                io::ErrorKind::BrokenPipe
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::ConnectionAborted
                                    | io::ErrorKind::UnexpectedEof
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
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
            Ok(store)
        })?;
        Ok(Self {
            input,
            #[cfg(windows)]
            input_server,
            url,
            path,
            cancel,
            handle: Some(handle),
        })
    }

    pub fn finish(&mut self, root: &Path) -> Result<()> {
        self.cancel.store(true, Ordering::Release);
        let store = self
            .handle
            .take()
            .unwrap()
            .join()
            .ok()
            .context("Virtual disk thread failed")??;
        #[cfg(windows)]
        let pipe_read = if let Some(server) = self.input_server.take() {
            server.join().ok().context("Pipe thread failed")??
        } else {
            false
        };
        #[cfg(target_os = "linux")]
        let pipe_read = false;
        ensure!(
            store.used || pipe_read,
            "No virtual disk I/O. Use {{disk_url}} or a Windows WebDAV path via {{disk}}."
        );
        let dir = root.join("disk");
        std::fs::create_dir(&dir)?;
        for (name, data) in store.files {
            if name != "input" {
                File::create_new(dir.join(name))?.write_all(&data)?
            }
        }
        Ok(())
    }
}
impl Drop for Disk {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release)
    }
}

fn valid(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !stem.is_empty()
        && name.len() <= 120
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")))
}

fn status(s: &mut TcpStream, code: &str) -> io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {code}\r\nDAV: 1\r\nAllow: OPTIONS, HEAD, GET, PROPFIND, PUT, DELETE\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

impl Store {
    fn respond(&mut self, s: &mut TcpStream, cancel: &AtomicBool) -> io::Result<()> {
        s.set_nonblocking(false)?;
        s.set_read_timeout(Some(Duration::from_millis(500)))?;
        s.set_write_timeout(Some(Duration::from_millis(500)))?;
        let mut r = BufReader::new(&*s);
        let mut headers = vec![];
        let start = Instant::now();
        while headers.len() < 16384 && start.elapsed() < Duration::from_secs(2) {
            if r.by_ref()
                .take(16384 - headers.len() as u64)
                .read_until(b'\n', &mut headers)?
                == 0
            {
                return Ok(());
            }
            if headers.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        if !headers.ends_with(b"\r\n\r\n") {
            return status(s, "400 Bad Request");
        }
        let text = String::from_utf8_lossy(&headers);
        let header = |key: &str| {
            text.lines()
                .filter_map(|v| v.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.trim())
        };
        let mut request = text.split_ascii_whitespace();
        let method = request.next().unwrap_or("");
        let path = request.next().unwrap_or("").trim_end_matches('/');
        if method == "OPTIONS" {
            return status(s, "200 OK");
        }
        let root = path == self.token || path.is_empty();
        let name = path
            .strip_prefix(&self.token)
            .and_then(|v| v.strip_prefix('/'))
            .unwrap_or("");
        if !root && !valid(name) {
            return status(s, "404 Not Found");
        }
        let length = header("Content-Length").and_then(|n| n.parse::<usize>().ok());
        if method == "PROPFIND" {
            if length.unwrap_or_default() > 8192 {
                return status(s, "400 Bad Request");
            }
            io::copy(
                &mut r.take(length.unwrap_or_default() as u64),
                &mut io::sink(),
            )?;
            if !root && !self.files.contains_key(name) {
                return status(s, "404 Not Found");
            }
            let mut xml = String::from(r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">"#);
            let mut item = |href: &str, kind: &str, len: usize| {
                let _ = write!(
                    xml,
                    "<D:response><D:href>{href}</D:href><D:propstat><D:prop><D:resourcetype>{kind}</D:resourcetype><D:getcontentlength>{len}</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                );
            };
            if root {
                item(&format!("{path}/"), "<D:collection/>", 0);
            }
            if !path.is_empty() {
                for (file, data) in &self.files {
                    if file == name || (root && header("Depth") != Some("0")) {
                        item(&format!("{}/{file}", self.token), "", data.len());
                    }
                }
            }
            xml.push_str("</D:multistatus>");
            return write!(
                s,
                "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{xml}",
                xml.len()
            );
        }
        if root {
            return status(s, "403 Forbidden");
        }
        if !wait(
            Instant::now() + Duration::from_millis(self.c.disk_latency_ms.unwrap_or_default()),
            cancel,
        ) {
            return Ok(());
        }
        match method {
            "GET" | "HEAD" => {
                let Some(data) = self.files.get(name) else {
                    return status(s, "404 Not Found");
                };
                let mut part = &data[..];
                let mut code = "200 OK".into();
                if let Some(range) = header("Range")
                    .and_then(|v| v.strip_prefix("bytes="))
                    .and_then(|v| v.split_once('-'))
                {
                    let offset = range.0.parse::<usize>().unwrap_or(0);
                    let end = range
                        .1
                        .parse::<usize>()
                        .unwrap_or(usize::MAX)
                        .saturating_add(1)
                        .min(data.len());
                    if offset >= end {
                        return status(s, "416 Range Not Satisfiable");
                    }
                    part = &data[offset..end];
                    code = format!(
                        "206 Partial Content\r\nContent-Range: bytes {offset}-{}/{}",
                        end - 1,
                        data.len()
                    );
                }
                write!(
                    s,
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    part.len()
                )?;
                if method == "GET" {
                    self.used = true;
                    send(part, s, self.c.disk_kib_s, cancel)?
                }
                Ok(())
            }
            "PUT" if name != "input" => {
                let Some(n) = length else {
                    return status(s, "411 Length Required");
                };
                self.used = true;
                let used: usize = self
                    .files
                    .iter()
                    .filter(|(k, _)| k.as_str() != name && k.as_str() != "input")
                    .map(|(_, data)| data.len())
                    .sum();
                if self.files.len() >= 128
                    || n.saturating_add(used)
                        > self.c.disk_capacity_kib.unwrap_or(32768) as usize * 1024
                {
                    return status(s, "507 Insufficient Storage");
                }
                if header("Expect").is_some() {
                    write!(&*s, "HTTP/1.1 100 Continue\r\n\r\n")?;
                }
                let mut data = Vec::with_capacity(n);
                let cut = self
                    .c
                    .disk_cut_after
                    .filter(|limit| !self.interrupted && *limit < n as u64);
                let take = cut.unwrap_or(n as u64);
                send(r.take(take), &mut data, self.c.disk_kib_s, cancel)?;
                if data.len() as u64 != take {
                    return Ok(());
                }
                if cut.is_some() {
                    self.interrupted = true;
                    return Ok(());
                }
                let replaced = self.files.insert(name.into(), data).is_some();
                status(
                    s,
                    if replaced {
                        "204 No Content"
                    } else {
                        "201 Created"
                    },
                )
            }
            "DELETE" if name != "input" => {
                self.files.remove(name);
                status(s, "204 No Content")
            }
            _ => status(s, "405 Method Not Allowed"),
        }
    }
}

// The sequential path works even on Windows installations without WebClient.
#[cfg(windows)]
fn serve_pipe(
    path: &str,
    file: File,
    c: Conditions,
    cancel: Arc<AtomicBool>,
) -> Result<JoinHandle<Result<bool>>> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND},
        System::Pipes::*,
    };
    let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
    let h = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            0,
            0,
            std::ptr::null(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    let pipe = unsafe { File::from_raw_handle(h) };
    Ok(thread::Builder::new().spawn(move || {
        loop {
            if cancel.load(Ordering::Acquire) {
                return Ok(false);
            }
            if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) } != 0 {
                break;
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|n| n as u32) {
                Some(ERROR_PIPE_CONNECTED) => break,
                Some(ERROR_PIPE_LISTENING) => thread::sleep(Duration::from_millis(2)),
                _ => return Err(error.into()),
            }
        }
        let mode = PIPE_WAIT;
        if unsafe {
            SetNamedPipeHandleState(
                pipe.as_raw_handle(),
                &mode,
                std::ptr::null(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if wait(
            Instant::now() + Duration::from_millis(c.disk_latency_ms.unwrap_or_default()),
            &cancel,
        ) && let Err(e) = send(file, pipe, c.disk_kib_s, &cancel)
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(e.into());
        }
        Ok(true)
    })?)
}
