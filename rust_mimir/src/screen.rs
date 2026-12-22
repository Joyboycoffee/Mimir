//! Screenshots for "what's on my screen?": the monitor the app in front is on, captured with GDI, scaled to
//! at most 1280 px wide and sent as a JPEG (about 0.1 s and 100-200 KB, the size opensky measured as the
//! fast choice over PNG). Also the window in front (its title and handle), for replies and for the
//! UI Automation lookups in `uia.rs`. Groundwork for the screen agent: the agent loop will look with this.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, ROP_CODE, SRCCOPY,
};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, IsWindowVisible};

pub const MAX_WIDTH: u32 = 1280;

/// The window in front and its title.
pub fn foreground() -> (isize, String) {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || IsWindowVisible(hwnd) == 0 {
            return (0, String::new());
        }
        (hwnd as isize, window_title(hwnd))
    }
}

pub fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A short name for the window in front: "YouTube - Brave" -> "Brave", for spoken replies.
pub fn app_label(title: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        return "the app in front".into();
    }
    let last = t.rsplit(" - ").next().unwrap_or(t).trim();
    let last = last.strip_prefix("Microsoft ").unwrap_or(last);
    if last.chars().count() > 40 {
        "the app in front".into()
    } else {
        last.to_string()
    }
}

pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

/// Real screen pixels while it lives. Mimir's threads are DPI-unaware: on a scaled screen they get the
/// monitor's size in scaled units while the screen copy is in real pixels, which crops the picture.
pub struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    pub fn new() -> Self {
        PhysicalPixels(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

/// The monitor the window in front is on, as a JPEG no wider than `max_width`, and where that monitor is, in real
/// screen pixels (left, top, right, bottom): a point on the picture is turned back into a point on the screen with it.
pub fn capture_front_monitor_rect(max_width: u32) -> Result<(Shot, (i32, i32, i32, i32)), String> {
    let _real = PhysicalPixels::new();
    let _no_pill = crate::overlay::OutOfCapture::new();
    let r = front_monitor_rect()?;
    let shot = capture_rect(r.0, r.1, (r.2 - r.0) as u32, (r.3 - r.1) as u32, max_width)?;
    Ok((shot, r))
}

/// The monitor the window in front is on (left, top, right, bottom), in the calling thread's pixels.
pub fn front_monitor_rect() -> Result<(i32, i32, i32, i32), String> {
    unsafe {
        let fg = GetForegroundWindow();
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return Err("could not find the screen".into());
        }
        let r = mi.rcMonitor;
        Ok((r.left, r.top, r.right, r.bottom))
    }
}

/// Screen pixels from (x, y), `w` x `h`, scaled down to at most `max_width` wide, as a JPEG.
pub fn capture_rect(x: i32, y: i32, w: u32, h: u32, max_width: u32) -> Result<Shot, String> {
    capture_rect_rop(x, y, w, h, max_width, SRCCOPY)
}

/// `capture_rect` with the given copy mode (SRCCOPY | CAPTUREBLT also takes layered windows such as the pill).
pub fn capture_rect_rop(x: i32, y: i32, w: u32, h: u32, max_width: u32, rop: ROP_CODE) -> Result<Shot, String> {
    if w == 0 || h == 0 {
        return Err("empty screen area".into());
    }
    let bgra = unsafe { grab_bgra(x, y, w, h, rop)? };
    let (tw, th, rgb) = downscale_to_rgb(&bgra, w, h, max_width);
    let mut jpeg = Vec::with_capacity(200_000);
    let enc = jpeg_encoder::Encoder::new(&mut jpeg, 72);
    enc.encode(&rgb, tw as u16, th as u16, jpeg_encoder::ColorType::Rgb).map_err(|e| e.to_string())?;
    Ok(Shot { width: tw, height: th, jpeg })
}

/// Screen pixels as they are, 4 bytes each (blue, green, red, -), without Mimir's own pill.
pub fn grab_plain(x: i32, y: i32, w: u32, h: u32) -> Result<Vec<u8>, String> {
    unsafe { grab_bgra(x, y, w, h, SRCCOPY) }
}

unsafe fn grab_bgra(x: i32, y: i32, w: u32, h: u32, rop: ROP_CODE) -> Result<Vec<u8>, String> {
    let screen = GetDC(std::ptr::null_mut());
    if screen.is_null() {
        return Err("no screen device".into());
    }
    let mem = CreateCompatibleDC(screen);
    let bmp = CreateCompatibleBitmap(screen, w as i32, h as i32);
    let old = SelectObject(mem, bmp as _);
    let blt_ok = BitBlt(mem, 0, 0, w as i32, h as i32, screen, x, y, rop) != 0;
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32), // top-down rows
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB as _,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let lines = if blt_ok {
        GetDIBits(mem, bmp, 0, h, buf.as_mut_ptr() as _, &mut info, DIB_RGB_COLORS)
    } else {
        0
    };
    SelectObject(mem, old);
    DeleteObject(bmp as _);
    DeleteDC(mem);
    ReleaseDC(std::ptr::null_mut(), screen);
    if lines == 0 {
        return Err("screen capture failed".into());
    }
    Ok(buf)
}

/// Box-filter scale to at most `max_width` wide (aspect kept), BGRA -> RGB.
pub fn downscale_to_rgb(bgra: &[u8], w: u32, h: u32, max_width: u32) -> (u32, u32, Vec<u8>) {
    let (tw, th) = if w > max_width {
        (max_width, ((h as u64 * max_width as u64) / w as u64).max(1) as u32)
    } else {
        (w, h)
    };
    let mut out = vec![0u8; (tw * th * 3) as usize];
    for ty in 0..th {
        let y0 = (ty as u64 * h as u64 / th as u64) as u32;
        let y1 = (((ty + 1) as u64 * h as u64 / th as u64) as u32).max(y0 + 1).min(h);
        for tx in 0..tw {
            let x0 = (tx as u64 * w as u64 / tw as u64) as u32;
            let x1 = (((tx + 1) as u64 * w as u64 / tw as u64) as u32).max(x0 + 1).min(w);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for y in y0..y1 {
                let row = (y * w) as usize * 4;
                for x in x0..x1 {
                    let i = row + x as usize * 4;
                    b += bgra[i] as u32;
                    g += bgra[i + 1] as u32;
                    r += bgra[i + 2] as u32;
                    n += 1;
                }
            }
            let o = ((ty * tw + tx) * 3) as usize;
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
        }
    }
    (tw, th, out)
}

/// `data:image/jpeg;base64,...` for a chat request.
pub fn data_url(jpeg: &[u8]) -> String {
    format!("data:image/jpeg;base64,{}", crate::pc::base64_encode(jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_keeps_aspect_and_colour() {
        // 4x2 red BGRA picture scaled to 2 px wide
        let px = [0u8, 0, 200, 255];
        let bgra: Vec<u8> = px.iter().copied().cycle().take(4 * 2 * 4).collect();
        let (w, h, rgb) = downscale_to_rgb(&bgra, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&rgb[..3], &[200, 0, 0]);
    }

    #[test]
    fn app_label_from_title() {
        assert_eq!(app_label("YouTube - Brave"), "Brave");
        assert_eq!(app_label("Document1 - Microsoft Word"), "Word");
        assert_eq!(app_label(""), "the app in front");
    }

    #[test]
    fn jpeg_of_a_small_area_encodes() {
        let bgra = vec![128u8; 64 * 32 * 4];
        let (w, h, rgb) = downscale_to_rgb(&bgra, 64, 32, 1280);
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 72)
            .encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(data_url(&jpeg).starts_with("data:image/jpeg;base64,/9j/"));
    }
}
