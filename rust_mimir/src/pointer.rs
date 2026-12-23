//! Mimir's own mouse pointer: the arrow of the user's Windows pointer in purple and pink. It comes out of the user's
//! pointer, glides to what Mimir is about to press, gets smaller with a left click and bigger with a right click, and
//! fades away, so one can see what he does.
//!
//! It is only a picture. The presses are made in `uia.rs` (which needs no mouse) and `keys.rs` (which borrows the
//! user's), and they are made just the same when the picture cannot be shown. The window is like the pill's: layered,
//! click-through, topmost, never takes the focus. It goes with its thread and its memory when the pointer has faded, so in
//! between it costs nothing, and nothing is drawn while the pointer rests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, DeleteObject, SelectObject, BLENDFUNCTION};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetAncestor, MsgWaitForMultipleObjectsEx, PeekMessageW,
    PostMessageW, RegisterClassExW, SetWindowPos, ShowWindow, UpdateLayeredWindow, WindowFromPoint, GA_ROOT, HWND_TOPMOST, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::keys::ClickKind;
use crate::marks::Rect;
use crate::overlay::{mix, new_dib, over, smoothstep, Canvas};

/// Bigger than the user's own pointer by this much, so it can be seen beside it.
const BIGGER: f32 = 1.3;
/// The longest a way takes, however far it is.
pub const LONGEST_WAY: Duration = Duration::from_millis(380);
/// How long it stays after the last click.
const REST: Duration = Duration::from_millis(1600);
const FADE_IN: f32 = 0.10;
const FADE_OUT: f32 = 0.30;

type P = (f32, f32);

struct Now {
    hwnd: isize,
    from: P,
    to: P,
    /// When it set off for `to`
    since: Instant,
    press: Option<(ClickKind, Instant)>,
    /// It fades away after this
    until: Instant,
}

/// The pointer on the screen, None when there is none.
static NOW: Mutex<Option<Now>> = Mutex::new(None);
/// The screen agent is at work: the pointer waits where it is.
static STAYS: AtomicUsize = AtomicUsize::new(0);
const WM_NEWS: u32 = WM_APP + 61;

fn now() -> std::sync::MutexGuard<'static, Option<Now>> {
    NOW.lock().unwrap_or_else(|e| e.into_inner())
}

/// Its window, 0 when there is none.
pub fn window() -> isize {
    now().as_ref().map_or(0, |n| n.hwnd)
}

/// Not over a game, and in tests only when asked for.
fn wanted() -> bool {
    if cfg!(test) {
        return std::env::var("MIMIR_POINTER_LIVE").is_ok();
    }
    !crate::pc::foreground_is_game()
}

/// Moves the pointer to (x, y) in screen pixels, and returns when it is there.
pub fn go_to(x: i32, y: i32) {
    if wanted() {
        let way = set_off((x as f32, y as f32));
        std::thread::sleep(way);
    }
}

/// A click where the user's mouse is now: `keys.rs` has taken it there after `go_to`, or he said "right click", and then the
/// pointer comes to him.
pub fn press(kind: ClickKind) {
    if !wanted() {
        return;
    }
    let m = mouse();
    let there = now().as_ref().is_some_and(|n| (n.to.0 - m.0).abs() <= 3.0 && (n.to.1 - m.1).abs() <= 3.0);
    if !there {
        set_off(m);
    }
    click(kind);
}

fn click(kind: ClickKind) {
    if let Some(n) = now().as_mut() {
        let t = Instant::now();
        n.press = Some((kind, t));
        n.until = t + REST;
        n.tell();
    }
}

/// A press that needs no mouse: the pointer goes to the middle of `rect` and clicks there, if window `hwnd` can be seen
/// at that place.
pub fn press_over(hwnd: isize, rect: Rect) {
    let (x, y) = ((rect.0 + rect.2) / 2, (rect.1 + rect.3) / 2);
    let root = |h: HWND| unsafe { GetAncestor(h, GA_ROOT) };
    let there = root(unsafe { WindowFromPoint(POINT { x, y }) });
    if rect.2 > rect.0 && rect.3 > rect.1 && !there.is_null() && there == root(hwnd as HWND) {
        go_to(x, y);
        if wanted() {
            click(ClickKind::Left);
        }
    }
}

/// While this lives the pointer does not go: the screen agent looks and thinks between its clicks.
pub struct Stay;

impl Stay {
    pub fn new() -> Self {
        STAYS.fetch_add(1, Ordering::SeqCst);
        Stay
    }
}

impl Drop for Stay {
    fn drop(&mut self) {
        STAYS.fetch_sub(1, Ordering::SeqCst);
        if let Some(n) = now().as_mut() {
            n.until = n.until.max(Instant::now() + REST / 2);
            n.tell();
        }
    }
}

fn mouse() -> P {
    let _px = crate::screen::PhysicalPixels::new();
    let (x, y) = crate::keys::cursor_pos();
    (x as f32, y as f32)
}

/// Sets off for `to`; how long the way takes.
fn set_off(to: P) -> Duration {
    let mut now = now();
    let t = Instant::now();
    let new = now.is_none();
    let from = now.as_ref().map_or_else(mouse, |n| n.place(t));
    // a new window takes a moment to come up
    let since = if new { t + Duration::from_millis(40) } else { t };
    let hwnd = now.as_ref().map_or(0, |n| n.hwnd);
    let n = now.insert(Now { hwnd, from, to, since, press: None, until: t + REST });
    n.tell();
    let way = n.since + way(from, to) - t;
    if new && std::thread::Builder::new().name("mimir-pointer".into()).spawn(|| unsafe { run() }).is_err() {
        *now = None;
        return Duration::ZERO;
    }
    way
}

/// How long the pointer takes from `a` to `b`: a short hop is quick, and the far end of the screen is not much slower.
fn way(a: P, b: P) -> Duration {
    let far = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    if far < 3.0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f32(0.13 + 0.21 * (far / 1300.0).min(1.0).sqrt())
}

impl Now {
    /// Something changed: the pointer's thread looks again.
    fn tell(&self) {
        if self.hwnd != 0 {
            unsafe { PostMessageW(self.hwnd as HWND, WM_NEWS, 0, 0) };
        }
    }

    /// Where it is at `t`: it starts and stops gently, on a slight bow like a hand's.
    fn place(&self, t: Instant) -> P {
        let whole = way(self.from, self.to).as_secs_f32();
        let p = if whole > 0.0 { (t.saturating_duration_since(self.since).as_secs_f32() / whole).min(1.0) } else { 1.0 };
        let p = p * p * p * (p * (p * 6.0 - 15.0) + 10.0);
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        let bow = (p * std::f32::consts::PI).sin() * 0.05;
        (self.from.0 + dx * p + dy * bow, self.from.1 + dy * p - dx * bow)
    }

    fn arrives(&self) -> Instant {
        self.since + way(self.from, self.to)
    }
}

/// How big the pointer is `t` seconds into a click: smaller for the left button, bigger for the right one, and back with
/// a little spring.
fn size_in(kind: ClickKind, t: f32) -> f32 {
    let go = |t: f32, to: f32, there: f32, hold: f32, back: f32| {
        let p = (t - there - hold) / back;
        if t <= 0.0 || p >= 1.0 {
            1.0
        } else if t < there {
            1.0 + (to - 1.0) * (1.0 - (1.0 - t / there).powi(2))
        } else if p < 0.0 {
            to
        } else {
            let q = p - 1.0;
            to + (1.0 - to) * (1.0 + 2.9 * q * q * q + 1.9 * q * q)
        }
    };
    match kind {
        ClickKind::Left | ClickKind::Middle => go(t, 0.70, 0.08, 0.07, 0.27),
        ClickKind::Double if t < 0.18 => go(t, 0.70, 0.06, 0.03, 0.09),
        ClickKind::Double => go(t - 0.18, 0.70, 0.06, 0.05, 0.27),
        ClickKind::Right => go(t, 1.36, 0.11, 0.09, 0.30),
    }
}

fn click_takes(kind: ClickKind) -> f32 {
    match kind {
        ClickKind::Left | ClickKind::Middle => 0.42,
        ClickKind::Double => 0.56,
        ClickKind::Right => 0.50,
    }
}

// ---------------------------------------------------------------- the window

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Settings > Accessibility > Mouse pointer: 1 is the usual size.
fn own_size() -> f32 {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide("Control Panel\\Cursors"), wide("CursorBaseSize"));
    let (mut size, mut bytes) = (32u32, 4u32);
    let got = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut size as *mut u32).cast(), &mut bytes)
    };
    if got == 0 { (size as f32 / 32.0).clamp(1.0, 8.0) } else { 1.0 }
}

unsafe fn run() {
    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let Some(to) = now().as_ref().map(|n| (n.to.0 as i32, n.to.1 as i32)) else { return };
    // screen pixels for one pixel of the user's pointer at its usual size
    let k = crate::marks::scale_of((to.0, to.1, to.0 + 1, to.1 + 1)) * own_size() * BIGGER;
    let half = (ROOM * k).ceil() as i32;
    let side = half * 2;
    let hinst = GetModuleHandleW(std::ptr::null());
    let class: Vec<u16> = "MimirPointer\0".encode_utf16().collect();
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinst;
    wc.lpszClassName = class.as_ptr();
    RegisterClassExW(&wc); // once per run; later calls fail and change nothing
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        class.as_ptr(),
        class.as_ptr(),
        WS_POPUP,
        0,
        0,
        side,
        side,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        hinst,
        std::ptr::null(),
    );
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = if hwnd.is_null() { std::ptr::null_mut() } else { new_dib(dc, side, side, &mut bits) };
    if dib.is_null() || bits.is_null() {
        *now() = None;
    } else {
        let old = SelectObject(dc, dib as _);
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (side * side) as usize);
        if let Some(n) = now().as_mut() {
            n.hwnd = hwnd as isize;
        }
        let shape = Shape::new();
        let mut paint = |look: &Look, at: P| {
            px.fill(0);
            // whole pixels for the window, the rest inside it, so that slow parts of a way do not stutter
            let (wx, wy) = (at.0.floor(), at.1.floor());
            draw(&mut Canvas { px: &mut *px, w: side, h: side }, &shape, (half as f32 + at.0 - wx, half as f32 + at.1 - wy), k, look);
            let (to, size, zero) = (POINT { x: wx as i32 - half, y: wy as i32 - half }, SIZE { cx: side, cy: side }, POINT { x: 0, y: 0 });
            // AC_SRC_OVER, AC_SRC_ALPHA
            let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &to, &size, dc, &zero, 0, &blend, ULW_ALPHA);
        };
        follow(hwnd, &mut paint);
        SelectObject(dc, old);
    }
    if !dib.is_null() {
        DeleteObject(dib as _);
    }
    DeleteDC(dc);
    if !hwnd.is_null() {
        DestroyWindow(hwnd);
    }
}

/// Draws the pointer where it is until it has faded away.
unsafe fn follow(hwnd: HWND, paint: &mut dyn FnMut(&Look, P)) {
    let (mut alpha, mut before, mut shown) = (0.0f32, Instant::now(), false);
    let mut msg: MSG = std::mem::zeroed();
    loop {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_NEWS {
                // above menus that came up since
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            DispatchMessageW(&msg);
        }
        let t = Instant::now();
        let dt = (t - before).as_secs_f32().min(0.05);
        before = t;
        let (at, look, rests_for) = {
            let mut now = now();
            let Some(n) = now.as_ref() else { return };
            let stays = STAYS.load(Ordering::SeqCst) > 0;
            let leaving = !stays && t >= n.until;
            alpha = if leaving { alpha - dt / FADE_OUT } else { alpha + dt / FADE_IN }.clamp(0.0, 1.0);
            if leaving && alpha <= 0.0 {
                // whoever needs it from here on gets a new one
                *now = None;
                return;
            }
            let click = n.press.map(|(kind, at)| (kind, t.saturating_duration_since(at).as_secs_f32())).filter(|(kind, s)| *s < click_takes(*kind));
            let at = n.place(t);
            let was = n.place(t.checked_sub(Duration::from_millis(60)).unwrap_or(t));
            let look = Look {
                size: click.map_or(1.0, |(kind, s)| size_in(kind, s)) * (0.6 + 0.4 * alpha),
                alpha,
                shine: click.map_or(0.0, |(kind, s)| 1.0 - s / click_takes(kind)),
                tail: (was.0 - at.0, was.1 - at.1),
            };
            let still = !leaving && alpha >= 1.0 && click.is_none() && t > n.arrives() + Duration::from_millis(70);
            let rests_for = still.then(|| if stays { Duration::from_secs(10) } else { n.until - t });
            (at, look, rests_for)
        };
        paint(&look, at);
        if !shown {
            shown = true;
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        match rests_for {
            // nothing moves: the next news or the end wakes it
            Some(d) => {
                MsgWaitForMultipleObjectsEx(0, std::ptr::null(), d.as_millis() as u32 + 1, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                before = Instant::now();
            }
            // with the screen's next frame
            None => {
                DwmFlush();
                if t.elapsed() < Duration::from_millis(4) {
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
        }
    }
}

// ---------------------------------------------------------------- the drawing

struct Look {
    size: f32,
    alpha: f32,
    /// 1 when a click begins, 0 when it is over: the glow flares up
    shine: f32,
    /// From here to where it was a moment ago, in screen pixels
    tail: P,
}

/// The sunset of GTA VI, from the tip down: violet, purple, hot pink, a touch of peach.
const COLOURS: [(f32, [f32; 3]); 4] =
    [(0.0, [0.400, 0.141, 0.925]), (0.50, [0.620, 0.133, 0.910]), (0.84, [0.965, 0.220, 0.655]), (1.05, [1.000, 0.545, 0.420])];

fn colour(t: f32) -> [f32; 3] {
    let i = COLOURS[1..].iter().position(|c| t < c.0).unwrap_or(COLOURS.len() - 2);
    let ((a, from), (b, to)) = (COLOURS[i], COLOURS[i + 1]);
    mix(from, to, ((t - a) / (b - a)).clamp(0.0, 1.0))
}

/// Room round the tip for the biggest pointer, its glow and its tail, in pixels of the user's pointer.
const ROOM: f32 = 62.0;
const GLOW: f32 = 9.0;
const LONGEST_TAIL: f32 = 46.0;

/// How far a point is from the edge of the arrow (negative inside), in pixels of the user's pointer, its tip at (0, 0).
struct Shape(Vec<f32>);

impl Shape {
    const LOW: f32 = -12.0;
    const STEP: f32 = 0.25;
    const N: usize = 164;

    fn new() -> Self {
        let line = outline();
        let at = |i: usize| Self::LOW + i as f32 * Self::STEP;
        let mut grid = Vec::with_capacity(Self::N * Self::N);
        for y in 0..Self::N {
            for x in 0..Self::N {
                grid.push(distance(&line, (at(x), at(y))));
            }
        }
        Shape(grid)
    }

    fn at(&self, x: f32, y: f32) -> f32 {
        let top = (Self::N - 2) as f32;
        let (gx, gy) = (((x - Self::LOW) / Self::STEP).clamp(0.0, top), ((y - Self::LOW) / Self::STEP).clamp(0.0, top));
        let (ix, iy) = (gx as usize, gy as usize);
        let (fx, fy) = (gx - ix as f32, gy - iy as f32);
        let g = |x: usize, y: usize| self.0[y * Self::N + x];
        let row = |y: usize| g(ix, y) * (1.0 - fx) + g(ix + 1, y) * fx;
        row(iy) * (1.0 - fy) + row(iy + 1) * fy
    }
}

/// The outline of the user's pointer ("W11 Cursor Dark Free", an arrowhead without a stem), read off its 32-pixel picture.
fn outline() -> Vec<P> {
    let mut v: Vec<P> = Vec::new();
    let arc = |v: &mut Vec<P>, c: P, r: f32, from: f32, to: f32| {
        for i in 0..=10 {
            let a = (from + (to - from) * i as f32 / 10.0).to_radians();
            v.push((c.0 + r * a.cos(), c.1 + r * a.sin()));
        }
    };
    let bow = |v: &mut Vec<P>, a: P, b: P, c: P, d: P| {
        for i in 1..=10 {
            let t = i as f32 / 10.0;
            let u = 1.0 - t;
            let f = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
            v.push((f(a.0, b.0, c.0, d.0), f(a.1, b.1, c.1, d.1)));
        }
    };
    arc(&mut v, (2.72, 2.72), 2.72, 180.0, 315.0);
    v.push((12.1, 8.25));
    bow(&mut v, (12.1, 8.25), (12.55, 8.7), (12.8, 9.35), (12.8, 10.0));
    bow(&mut v, (12.8, 10.0), (12.8, 11.2), (11.9, 12.45), (10.6, 12.62));
    bow(&mut v, (10.6, 12.62), (8.13, 12.87), (5.92, 13.97), (3.95, 15.9));
    arc(&mut v, (2.3, 14.2), 2.3, 46.0, 180.0);
    v
}

fn distance(line: &[P], p: P) -> f32 {
    let (mut best, mut inside) = (f32::MAX, false);
    for (i, a) in line.iter().enumerate() {
        let b = line[(i + 1) % line.len()];
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let h = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
        best = best.min((p.0 - a.0 - dx * h).powi(2) + (p.1 - a.1 - dy * h).powi(2));
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + dx * (p.1 - a.1) / dy {
            inside = !inside;
        }
    }
    if inside { -best.sqrt() } else { best.sqrt() }
}

/// The pointer with its tip at `tip`; `k` screen pixels for one of the user's pointer.
fn draw(c: &mut Canvas, shape: &Shape, tip: P, k: f32, look: &Look) {
    let s = k * look.size;
    let a = look.alpha;
    // along the arrow, from the tip to its lower end
    let along = |x: f32, y: f32| ((x * 0.45 + y * 0.89) / 15.5).clamp(0.0, 1.0);

    // where it came from, a moment ago
    let length = (look.tail.0.powi(2) + look.tail.1.powi(2)).sqrt();
    if length > 4.0 {
        let cut = (LONGEST_TAIL * k / length).min(1.0);
        let (from, back) = ((tip.0 + 5.0 * s, tip.1 + 7.6 * s), (look.tail.0 * cut, look.tail.1 * cut));
        let r = 6.0 * s;
        let (x0, x1) = (from.0.min(from.0 + back.0) - r, from.0.max(from.0 + back.0) + r);
        let (y0, y1) = (from.1.min(from.1 + back.1) - r, from.1.max(from.1 + back.1) + r);
        let len2 = back.0 * back.0 + back.1 * back.1;
        let strong = 0.55 * smoothstep(4.0, 30.0 * k, length) * a;
        c.each(x0, y0, x1, y1, |px, x, y| {
            let h = (((x - from.0) * back.0 + (y - from.1) * back.1) / len2).clamp(0.0, 1.0);
            let d = ((x - from.0 - back.0 * h).powi(2) + (y - from.1 - back.1 * h).powi(2)).sqrt();
            let wide = r * (1.0 - 0.75 * h);
            over(px, colour(0.8 * (1.0 - h)), strong * (1.0 - h).powf(1.3) * (1.0 - smoothstep(0.0, wide, d)));
        });
    }

    let edge = GLOW * s;
    c.each(tip.0 - edge, tip.1 - edge, tip.0 + 13.0 * s + edge, tip.1 + 17.0 * s + edge, |px, x, y| {
        let (ux, uy) = ((x - tip.0) / s, (y - tip.1) / s);
        let d = shape.at(ux, uy);
        // half a screen pixel, in pixels of the user's pointer
        let soft = 0.5 / s;
        let t = along(ux, uy);
        if d > -soft {
            let glow = (-d.max(0.0) / 2.6).exp() * (1.0 - smoothstep(GLOW * 0.55, GLOW, d));
            over(px, colour(0.12 + 0.7 * t), a * glow * (0.50 + 0.35 * look.shine));
            // a soft shadow below keeps it readable on white
            let low = shape.at(ux - 0.9, uy - 1.5);
            over(px, [0.09, 0.02, 0.20], a * 0.34 * (1.0 - smoothstep(-1.2, 2.8, low)));
        }
        let body = 1.0 - smoothstep(-soft, soft, d);
        if body > 0.0 {
            // the white edge of the user's pointer, one pixel wide, and inside it the colours
            over(px, [1.0, 1.0, 1.0], a * body);
            let inner = 1.0 - smoothstep(-soft, soft, d + 1.05);
            // a little light on the upper side
            let light = 0.16 * (1.0 - smoothstep(0.0, 9.0, uy - ux * 0.35)) + 0.18 * look.shine;
            over(px, mix(colour(t), [1.0, 1.0, 1.0], light.min(0.5)), a * inner);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_gets_there_and_a_click_leaves_it_as_it_was() {
        let t = Instant::now();
        let mut n = Now { hwnd: 0, from: (100.0, 900.0), to: (1700.0, 80.0), since: t, press: None, until: t };
        assert_eq!(n.place(t), (100.0, 900.0));
        let (x, y) = n.place(n.arrives());
        assert!((x - 1700.0).abs() < 0.01 && (y - 80.0).abs() < 0.01, "{x} {y}");
        let half = n.place(t + (n.arrives() - t) / 2);
        assert!((800.0..1000.0).contains(&half.0) && (350.0..600.0).contains(&half.1), "{half:?}");
        assert!(way(n.from, n.to) <= LONGEST_WAY - Duration::from_millis(40));
        // the whole width of three big screens is no slower
        n.to = (12000.0, 80.0);
        assert!(way(n.from, n.to) <= LONGEST_WAY - Duration::from_millis(40));
        assert_eq!(way((5.0, 5.0), (6.0, 6.0)), Duration::ZERO);

        for kind in [ClickKind::Left, ClickKind::Right, ClickKind::Double, ClickKind::Middle] {
            let sizes: Vec<f32> = (0..=100).map(|i| size_in(kind, i as f32 / 100.0 * click_takes(kind))).collect();
            assert!((sizes[0] - 1.0).abs() < 0.01 && (sizes[100] - 1.0).abs() < 0.01, "{kind:?}");
            assert!(sizes.windows(2).all(|w| (w[0] - w[1]).abs() < 0.12), "{kind:?} jumps");
            let (low, high) = sizes.iter().fold((1.0f32, 1.0f32), |(l, h), s| (l.min(*s), h.max(*s)));
            if kind == ClickKind::Right {
                assert!(high > 1.3 && low > 0.9, "{low} {high}");
            } else {
                assert!(low < 0.75 && high < 1.1, "{low} {high}");
            }
        }
        let dips = (0..56).map(|i| size_in(ClickKind::Double, i as f32 / 100.0)).collect::<Vec<_>>();
        assert_eq!(dips.windows(3).filter(|w| w[0] > 0.75 && w[1] <= 0.75).count(), 2, "{dips:?}");
    }

    #[test]
    fn it_has_the_shape_of_the_users_pointer() {
        let s = Shape::new();
        // from the alpha values of its picture: (x, y) inside, and outside
        for (x, y) in [(2.5, 0.5), (0.5, 8.5), (8.5, 5.5), (11.5, 9.5), (8.5, 12.5), (3.5, 15.5), (2.5, 16.2)] {
            assert!(s.at(x, y) < 0.0, "{x} {y}: {}", s.at(x, y));
        }
        for (x, y) in [(0.3, 0.3), (5.5, 0.5), (12.7, 7.5), (13.3, 10.0), (12.5, 12.5), (8.5, 13.6), (6.5, 14.6), (0.2, 16.4), (4.6, 16.3)] {
            assert!(s.at(x, y) > 0.0, "{x} {y}: {}", s.at(x, y));
        }
        assert!((s.at(-5.0, 8.0) - 5.0).abs() < 0.05);
    }

    /// Nothing of it in a test that does not ask for it.
    #[test]
    fn it_does_not_come_up_in_tests() {
        if std::env::var("MIMIR_POINTER_LIVE").is_ok() {
            return;
        }
        go_to(500, 500);
        press(ClickKind::Left);
        assert_eq!(window(), 0);
        assert!(now().is_none());
    }

    /// Draws it big and at its real size on a light and a dark ground, for looking at (MIMIR_POINTER_PREVIEW: the .jpg).
    #[test]
    #[ignore]
    fn preview() {
        let (w, h) = (1240, 560);
        let mut px = vec![0u32; (w * h) as usize];
        let shape = Shape::new();
        let mut c = Canvas { px: &mut px, w, h };
        let look = |size: f32, shine: f32, tail: P| Look { size, alpha: 1.0, shine, tail };
        for (i, (size, shine)) in [(1.0, 0.0), (0.70, 0.8), (1.36, 0.8)].into_iter().enumerate() {
            for half in [0, 1] {
                draw(&mut c, &shape, (60.0 + i as f32 * 185.0 + half as f32 * 620.0, 60.0), 9.0, &look(size, shine, (0.0, 0.0)));
            }
        }
        for half in [0, 1] {
            let x0 = 40.0 + half as f32 * 620.0;
            for (i, size) in [1.0, 0.70, 1.36].into_iter().enumerate() {
                draw(&mut c, &shape, (x0 + i as f32 * 60.0, 420.0), BIGGER, &look(size, 0.0, (0.0, 0.0)));
            }
            draw(&mut c, &shape, (x0 + 290.0, 480.0), BIGGER, &look(1.0, 0.0, (-55.0, 30.0)));
            draw(&mut c, &shape, (x0 + 420.0, 420.0), BIGGER, &look(1.0, 0.0, (70.0, 20.0)));
        }
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let ground: f32 = if x < w / 2 { 246.0 } else { 30.0 };
                let p = px[(y * w + x) as usize];
                let a = (p >> 24) as f32 / 255.0;
                rgb.extend([16, 8, 0].map(|sh| (((p >> sh) & 255) as f32 + ground * (1.0 - a)).min(255.0) as u8));
            }
        }
        let path = std::env::var("MIMIR_POINTER_PREVIEW").unwrap_or_else(|_| "pointer.jpg".into());
        jpeg_encoder::Encoder::new_file(path, 95).unwrap().encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).unwrap();
    }

    /// Shows it on the real screen for a few seconds; it clicks nothing. (MIMIR_POINTER_LIVE=1)
    #[test]
    #[ignore]
    fn live_show() {
        assert!(std::env::var("MIMIR_POINTER_LIVE").is_ok(), "set MIMIR_POINTER_LIVE=1");
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let t = Instant::now();
        // red, green and blue at a point of the pointer (in pixels of the user's own one) whose tip is at (x, y)
        let seen = |x: i32, y: i32, ux: f32, uy: f32| unsafe {
            use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
            let _px = crate::screen::PhysicalPixels::new();
            let k = crate::marks::scale_of((x, y, x + 1, y + 1)) * own_size() * BIGGER;
            let dc = GetDC(std::ptr::null_mut());
            let c = GetPixel(dc, x + (ux * k).round() as i32, y + (uy * k).round() as i32);
            ReleaseDC(std::ptr::null_mut(), dc);
            (c & 255, c >> 8 & 255, c >> 16 & 255)
        };
        go_to(620, 420);
        println!("there after {} ms, window {:x}", t.elapsed().as_millis(), window());
        // the user's click, or Mimir's, reaches the program below, all over the arrow
        for (dx, dy) in [(0, 0), (1, 1), (3, 8), (6, 12), (9, 14), (14, 14)] {
            let below = unsafe { WindowFromPoint(POINT { x: 620 + dx, y: 420 + dy }) } as isize;
            assert!(below != 0 && below != window(), "a click at +{dx} +{dy} would hit the pointer");
        }
        click(ClickKind::Left);
        wait(130);
        println!("in a left click, 12 pixels down its middle: {:?}", seen(620, 420, 4.5, 12.0));
        wait(770);
        let (r, g, b) = seen(620, 420, 3.5, 7.5);
        println!("at rest: {r} {g} {b}, 12 down: {:?}", seen(620, 420, 4.5, 12.0));
        assert!(r > 90 && g < 90 && b > 180, "purple: {r} {g} {b}");
        go_to(1250, 640);
        click(ClickKind::Right);
        wait(150);
        println!("in a right click, just right of it: {:?}", seen(1250, 640, 14.5, 12.0));
        wait(750);
        println!("at rest, just right of it: {:?}", seen(1250, 640, 14.5, 12.0));
        {
            let _stay = Stay::new();
            go_to(900, 300);
            click(ClickKind::Double);
            wait(2500);
            assert_ne!(window(), 0, "it stays while the agent thinks");
            let _hidden = crate::overlay::OutOfCapture::new();
            let (r, g, b) = seen(900, 300, 3.5, 7.5);
            println!("in a screenshot for the agent: {r} {g} {b}");
        }
        wait(2600);
        assert_eq!(window(), 0, "gone");
    }
}
