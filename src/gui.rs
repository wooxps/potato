//! Replay clicks only in windows owned by the job.
use crate::{
    job::Job,
    plan::{Click, Workload},
};
use anyhow::{Result, ensure};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::{
        JobObjects::IsProcessInJob,
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F8, VK_LBUTTON},
        WindowsAndMessaging::*,
    },
};

fn member(job: &Job, hwnd: HWND) -> bool {
    // SAFETY: OpenProcess returns a new handle. OwnedHandle takes it once.
    unsafe {
        let mut pid = 0;
        if hwnd.is_null() || GetWindowThreadProcessId(hwnd, &mut pid) == 0 {
            return false;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let h = OwnedHandle::from_raw_handle(process);
        let mut yes = 0;
        IsProcessInJob(h.as_raw_handle(), job.raw(), &mut yes) != 0 && yes != 0
    }
}
fn class(hwnd: HWND) -> String {
    let mut buf = [0; 256];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

struct Search<'a> {
    job: &'a Job,
    filter: Option<&'a str>,
    matches: Vec<HWND>,
}
unsafe extern "system" fn visit(hwnd: HWND, ctx: isize) -> i32 {
    // SAFETY: EnumWindows calls visit synchronously with window's &mut Search.
    let s = unsafe { &mut *(ctx as *mut Search<'_>) };
    if unsafe { IsWindowVisible(hwnd) } != 0
        && member(s.job, hwnd)
        && s.filter.is_none_or(|c| c == class(hwnd))
        && size(hwnd).is_some()
    {
        s.matches.push(hwnd);
    }
    1
}
fn window(job: &Job, filter: Option<&str>) -> Option<HWND> {
    let mut s = Search {
        job,
        filter,
        matches: vec![],
    };
    unsafe {
        EnumWindows(Some(visit), ptr::from_mut(&mut s) as isize);
    }
    if filter.is_some() && s.matches.len() != 1 {
        return None;
    }
    s.matches.first().copied()
}
fn size(hwnd: HWND) -> Option<(i32, i32)> {
    let mut r = RECT::default();
    (unsafe { GetClientRect(hwnd, &mut r) } != 0 && r.right > 0 && r.bottom > 0)
        .then_some((r.right, r.bottom))
}

fn hit(mut hwnd: HWND, mut p: POINT) -> Option<(HWND, POINT)> {
    for _ in 0..32 {
        unsafe {
            let next = ChildWindowFromPointEx(
                hwnd,
                p,
                CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
            );
            if next.is_null() {
                return None;
            }
            if next == hwnd {
                return Some((hwnd, p));
            }
            if ClientToScreen(hwnd, &mut p) == 0 || ScreenToClient(next, &mut p) == 0 {
                return None;
            }
            hwnd = next;
        }
    }
    None
}
fn send(job: &Job, hwnd: HWND, msg: u32, param: usize, pos: isize) -> bool {
    // SAFETY: WM_NULL and the mouse messages carry no pointers.
    member(job, hwnd)
        && unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                param,
                pos,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                200,
                ptr::null_mut(),
            )
        } != 0
}
fn replay(job: &Job, target: HWND, c: &Click) -> Result<()> {
    let (w, h) = size(target).ok_or_else(|| anyhow::anyhow!("Target resized"))?;
    let scale = |x: u32, n: i32| ((x as i64 * n as i64 + 5000) / 10000).min(n as i64 - 1) as i32;
    let (sub, p) = hit(
        target,
        POINT {
            x: scale(c.x, w),
            y: scale(c.y, h),
        },
    )
    .ok_or_else(|| anyhow::anyhow!("Recorded control missing"))?;
    ensure!(
        class(sub) == c.control && (0..32768).contains(&p.x) && (0..32768).contains(&p.y),
        "Window layout changed. The recorded control no longer matches."
    );
    let pos = (p.x | (p.y << 16)) as isize;
    ensure!(
        send(job, sub, WM_LBUTTONDOWN, 1, pos) && send(job, sub, WM_LBUTTONUP, 0, pos),
        "Control did not respond to click"
    );
    Ok(())
}

#[derive(Default)]
pub struct Probe {
    pub ready: Option<u64>,
    pub visual: Option<String>,
    pub trace: Vec<Click>,
    pub index: usize,
    down: bool,
    last: u64,
    last_check: u64,
    responsive_since: Option<u64>,
}
impl Probe {
    pub fn poll(&mut self, job: &Job, w: &Workload, record: bool, ms: u64) -> Result<bool> {
        if !record && ms < self.last_check + 30 {
            return Ok(false);
        }
        self.last_check = ms;
        if record {
            let down = unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } < 0;
            let clicked = down && !self.down;
            self.down = down;
            let hwnd = unsafe { GetForegroundWindow() };
            if !member(job, hwnd) {
                return Ok(false);
            }
            self.ready.get_or_insert(ms);
            if unsafe { GetAsyncKeyState(VK_F8 as i32) } < 0 {
                return Ok(true);
            }
            if clicked {
                let mut p = POINT::default();
                let Some((width, height)) = size(hwnd) else {
                    return Ok(false);
                };
                if unsafe { GetCursorPos(&mut p) } == 0
                    || !member(job, unsafe { WindowFromPoint(p) })
                    || unsafe { ScreenToClient(hwnd, &mut p) } == 0
                    || !(0..width).contains(&p.x)
                    || !(0..height).contains(&p.y)
                {
                    return Ok(false);
                }
                if let Some((control, _)) = hit(hwnd, p)
                    && member(job, control)
                {
                    ensure!(self.trace.len() < 256, "Recording limited to 256 clicks");
                    let pct =
                        |v: i32, n: i32| ((v as u64 * 10000 + n as u64 / 2) / n as u64) as u32;
                    self.trace.push(Click {
                        after_ms: ms.saturating_sub(self.last.max(self.ready.unwrap_or(0))),
                        class: class(hwnd),
                        control: class(control),
                        x: pct(p.x, width),
                        y: pct(p.y, height),
                    });
                    self.last = ms;
                    eprintln!("Recorded click {}", self.trace.len());
                }
            }
            return Ok(false);
        }
        let click = w.clicks.get(self.index);
        let Some(target) = window(job, click.map(|c| c.class.as_str())) else {
            self.responsive_since = None;
            return Ok(false);
        };
        if !send(job, target, WM_NULL, 0, 0) {
            self.responsive_since = None;
            return Ok(false);
        }
        let start = *self.ready.get_or_insert(ms);
        if let Some(c) = click {
            if ms >= self.last.max(start) + c.after_ms {
                replay(job, target, c)?;
                self.index += 1;
                self.last = ms;
            }
            return Ok(false);
        }
        let since = *self.responsive_since.get_or_insert(ms);
        if ms - since < w.window_ms.unwrap_or_default() {
            return Ok(false);
        }
        if w.visual {
            ensure!(member(job, target), "Visual target left the job");
            self.visual = Some(window_hash(target)?);
        }
        Ok(true)
    }
}

fn window_hash(hwnd: HWND) -> Result<String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let target = hwnd as usize;
    let owner = unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) };
    std::thread::Builder::new().spawn(move || {
        let hwnd = target as HWND;
        let result =
            if owner != 0 && unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) } == owner {
                render(hwnd)
            } else {
                Err(anyhow::anyhow!("Window changed during capture"))
            };
        let _ = tx.send(result);
    })?;
    rx.recv_timeout(std::time::Duration::from_millis(1000))
        .map_err(|_| anyhow::anyhow!("Visual check timed out"))?
}

fn render(hwnd: HWND) -> Result<String> {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Storage::Xps::{PW_CLIENTONLY, PrintWindow};
    let (width, height) = size(hwnd).ok_or_else(|| anyhow::anyhow!("Missing window bounds"))?;
    let bytes = width as u64 * height as u64 * 4;
    ensure!(bytes <= 48 * 1024 * 1024, "Window exceeds 12 megapixels");
    let bytes = bytes as usize;
    let mut pixels = ptr::null_mut();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // The DIB owns the pixel buffer until the bitmap is deselected and deleted.
    unsafe {
        let dc = CreateCompatibleDC(ptr::null_mut());
        ensure!(!dc.is_null(), "Cannot create visual check context");
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, ptr::null_mut(), 0);
        if bitmap.is_null() {
            DeleteDC(dc);
            anyhow::bail!("Cannot allocate visual check buffer");
        }
        let old = SelectObject(dc, bitmap);
        let result = (|| -> Result<String> {
            ensure!(
                !old.is_null() && !pixels.is_null(),
                "Cannot select visual check buffer"
            );
            ptr::write_bytes(pixels.cast::<u8>(), 0xa5, bytes);
            let ok = PrintWindow(hwnd, dc, PW_CLIENTONLY);
            ensure!(
                ok != 0 && GdiFlush() != 0,
                "Window did not respond to visual check"
            );
            let data = std::slice::from_raw_parts(pixels.cast::<u8>(), bytes);
            ensure!(
                data.as_chunks::<4>().0.iter().any(|p| p[..3] != data[..3]),
                "Empty or solid window. Visual comparison unavailable"
            );
            Ok(format!("{width}x{height}:{}", crate::plan::hash(data)))
        })();
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        result
    }
}
