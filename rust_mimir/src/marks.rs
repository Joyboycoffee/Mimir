//! Drawings over the screen:
//! - "show numbers": a number beside everything that can be pressed in the window in front, then "click 7", or
//!   just "seven" (the idea and the placing come from saadkamal/opensky, see THIRD_PARTY_NOTICES.md);
//! - "where is the save button?": a box around the place, with an arrow and a few words.
//!
//! Each drawing is one window: layered, click-through, topmost, never takes the focus. It is made when there is
//! something to show and goes with its thread and its memory when the time is up, so in between it costs nothing.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, MonitorFromRect, SelectObject, BLENDFUNCTION, HFONT, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostQuitMessage, RegisterClassExW,
    SendMessageTimeoutW, SetTimer, ShowWindow, UpdateLayeredWindow, MSG, SMTO_ABORTIFHUNG, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WM_APP, WM_DESTROY, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::keys::ClickKind;
use crate::overlay::{draw_text, font_of, mix, new_dib, over, sd_box, sd_segment, smoothstep, Canvas, TextMask, BODY_BOTTOM, BODY_TOP, ICE};
use crate::uia::Control;

/// left, top, right, bottom in screen pixels
pub type Rect = (i32, i32, i32, i32);

#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    /// The number `n` with its middle at (x, y)
    Number { x: i32, y: i32, n: usize },
    /// A box around `rect`, an arrow to it and `label` beside it; `step` counts places in order (0: no number)
    Place { rect: Rect, label: String, step: usize },
}

// ---------------------------------------------------------------- "show numbers", "click 7"

/// How long the numbers stay when nothing is said.
const NUMBERS_LIFE: Duration = Duration::from_secs(30);
/// How long a box and its arrow stay.
pub const PLACE_LIFE: Duration = Duration::from_secs(12);
const MOST_NUMBERS: usize = 99;

struct Numbers {
    hwnd: isize,
    items: Vec<Control>,
    at: Instant,
}

static NUMBERS: Mutex<Option<Numbers>> = Mutex::new(None);

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum NumberAsk {
    Show,
    Hide,
    Click(usize, ClickKind),
}

/// "seven", "7", "twenty one", "twenty-one": 1 to 99. `loose`: also what speech-to-text writes for a number
/// said alone ("to" for two).
fn number_in(s: &str, loose: bool) -> Option<usize> {
    const ONES: [&str; 20] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen",
        "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
    ];
    const TENS: [&str; 8] = ["twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    let s = s.trim();
    if !s.is_empty() && s.len() <= 2 && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse().ok().filter(|n| *n > 0);
    }
    if loose {
        match s {
            "to" | "too" => return Some(2),
            "for" => return Some(4),
            "won" => return Some(1),
            "ate" => return Some(8),
            _ => {}
        }
    }
    let ones = |w: &str| ONES.iter().position(|o| *o == w).filter(|n| *n > 0);
    let tens = |w: &str| TENS.iter().position(|t| *t == w).map(|i| 20 + 10 * i);
    match s.split(' ').collect::<Vec<_>>()[..] {
        [w] => ones(w).or_else(|| tens(w)),
        [t, o] => Some(tens(t)? + ones(o).filter(|n| *n < 10)?),
        _ => None,
    }
}

/// `shown`: the numbers are on the screen now, so "seven" alone is a click. Without them only "click number 7"
/// is about the numbers ("click 7" may be a key of the calculator).
pub fn parse_numbers(text: &str, shown: bool) -> Option<NumberAsk> {
    let c = crate::desk::core(text);
    const SHOW: &[&str] = &[
        "show numbers", "show the numbers", "show me numbers", "show me the numbers", "show all numbers", "show all the numbers",
        "show number", "show the number", "show me the number", "so numbers", "show numbers again", "show the numbers again",
        "number everything", "number the buttons", "number the screen", "number all the buttons", "put numbers on the screen",
        "put numbers on screen", "put numbers on everything", "show numbers on the screen", "show numbers on screen",
        "show the numbers on the screen", "show me numbers on the screen", "numbers on", "turn on numbers", "turn on the numbers",
        "show button numbers", "show numbers on the buttons",
    ];
    const HIDE: &[&str] = &[
        "hide numbers", "hide the numbers", "hide number", "hide the number", "remove numbers", "remove the numbers",
        "clear numbers", "clear the numbers", "numbers off", "turn off numbers", "turn off the numbers", "no numbers",
        "close the numbers", "take the numbers away", "clear the drawings", "remove the drawings", "hide the drawings",
        "clear the screen drawings", "remove the box", "hide the box", "remove the boxes", "hide the boxes", "clear the box",
        "clear the boxes", "remove the arrow", "hide the arrow", "clear the arrow", "remove the arrows", "clear the arrows",
    ];
    if SHOW.contains(&c.as_str()) || (shown && matches!(c.as_str(), "numbers" | "number")) {
        return Some(NumberAsk::Show);
    }
    if HIDE.contains(&c.as_str()) {
        return Some(NumberAsk::Hide);
    }
    let (kind, rest) = if let Some(r) = c.strip_prefix("double click") {
        (ClickKind::Double, r)
    } else if let Some(r) = c.strip_prefix("right click") {
        (ClickKind::Right, r)
    } else {
        let verbs: &[&str] = &["click", "press", "tap", "hit", "select", "choose", "pick", "open", "go to"];
        match verbs.iter().find_map(|v| c.strip_prefix(v)) {
            Some(r) => (ClickKind::Left, r),
            None if shown || c.starts_with("number ") => (ClickKind::Left, c.as_str()),
            None => return None,
        }
    };
    let mut rest = rest.trim();
    for w in ["on ", "the "] {
        rest = rest.strip_prefix(w).unwrap_or(rest);
    }
    let named = rest.strip_prefix("number ");
    if !shown && (named.is_none() || c.starts_with("number ")) {
        return None;
    }
    let value = named.unwrap_or(rest);
    let value = if shown { value.strip_suffix(" one").filter(|v| *v != "twenty" && number_in(v, false).is_some()).unwrap_or(value) } else { value };
    number_in(value, shown && value == c).map(|n| NumberAsk::Click(n, kind))
}

/// The numbers are on the screen now.
pub fn numbers_shown() -> bool {
    NUMBERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|n| n.at.elapsed() < NUMBERS_LIFE)
}

/// What is said now is a number to click, or about the numbers.
pub fn is_number_answer(text: &str) -> bool {
    let shown = numbers_shown();
    shown && parse_numbers(text, shown).is_some()
}

/// Draws a number beside each of these controls of window `hwnd` that is on `screen`. How many got one.
pub fn show_numbers(hwnd: isize, controls: &[Control], screen: Rect) -> usize {
    let placed = place_numbers(controls, screen, scale_of(screen));
    if placed.is_empty() {
        return 0;
    }
    let marks = placed.iter().enumerate().map(|(i, (_, p))| Mark::Number { x: p.0, y: p.1, n: i + 1 }).collect();
    let items: Vec<Control> = placed.into_iter().map(|(c, _)| c).collect();
    let n = items.len();
    show(marks, screen, NUMBERS_LIFE);
    *NUMBERS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Numbers { hwnd, items, at: Instant::now() });
    n
}

/// Where `c` is now among the controls just read: the page may have moved since its number was drawn.
pub fn find_again(now: &[Control], c: &Control) -> Option<Control> {
    let (x, y) = middle(c.rect);
    now.iter()
        .filter(|o| o.kind == c.kind && o.name == c.name)
        .min_by_key(|o| {
            let (ox, oy) = middle(o.rect);
            (ox - x).abs() + (oy - y).abs()
        })
        .cloned()
}


/// The control with number `n` and its window. The numbers are used up by one click.
pub fn take_number(n: usize) -> Result<(isize, Control), String> {
    let mut g = NUMBERS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(nums) = g.as_ref().filter(|x| x.at.elapsed() < NUMBERS_LIFE) else {
        return Err("There are no numbers on the screen, lad. Say: show numbers.".into());
    };
    let most = nums.items.len();
    let Some(c) = nums.items.get(n.wrapping_sub(1)).cloned() else {
        return Err(format!("There's no number {}, lad, they go up to {}.", n, most));
    };
    let hwnd = nums.hwnd;
    *g = None;
    drop(g);
    clear();
    Ok((hwnd, c))
}

pub(crate) fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.0 && x < r.2 && y >= r.1 && y < r.3
}

pub(crate) fn middle(r: Rect) -> (i32, i32) {
    ((r.0 + r.2) / 2, (r.1 + r.3) / 2)
}

/// Which controls get a number, and where it goes: beside the control when there is room, so its name stays
/// readable, else on its corner. Ported from `layout` in saadkamal/opensky's numbers.js (MIT).
fn place_numbers(controls: &[Control], screen: Rect, scale: f32) -> Vec<(Control, (i32, i32))> {
    let (hw, hh) = ((12.0 * scale) as i32, (10.0 * scale) as i32);
    let gap = (4.0 * scale) as i32;
    let area = |r: Rect| (r.2 - r.0) as i64 * (r.3 - r.1) as i64;
    let items: Vec<&Control> = controls
        .iter()
        .filter(|c| {
            let (x, y) = middle(c.rect);
            contains(screen, x, y)
                // the cells of a file in File Explorer ("Date modified") are not things to press
                && !(c.kind == "box" && controls.iter().any(|o| o.kind == "item" && contains(o.rect, x, y) && area(o.rect) >= area(c.rect)))
        })
        .collect();
    let mut out: Vec<(Control, (i32, i32))> = Vec::new();
    for c in &items {
        let (mx, my) = middle(c.rect);
        // covered by a smaller control at its middle: a click there would press that one
        let on_top = items.iter().filter(|o| contains(o.rect, mx, my)).min_by_key(|o| area(o.rect));
        if on_top.is_some_and(|o| o.rect != c.rect) || out.iter().any(|(o, _)| o.rect == c.rect) {
            continue;
        }
        let crowded = |x: i32, y: i32| out.iter().any(|(_, p)| (p.0 - x).abs() < 2 * hw + 3 && (p.1 - y).abs() < 2 * hh + 2);
        let free = |&(x, y): &(i32, i32)| {
            x >= screen.0 + hw + 2
                && y >= screen.1 + hh + 2
                && x <= screen.2 - hw - 2
                && y <= screen.3 - hh - 2
                && !crowded(x, y)
                && !items.iter().any(|o| x + hw > o.rect.0 && x - hw < o.rect.2 && y + hh > o.rect.1 && y - hh < o.rect.3)
        };
        let beside = [
            (c.rect.0 - hw - gap, my),
            (c.rect.2 + hw + gap, my),
            (mx, c.rect.3 + hh + gap / 2),
            (mx, c.rect.1 - hh - gap / 2),
        ]
        .into_iter()
        .find(|p| free(p));
        let at = beside.or_else(|| {
            let corner = (
                c.rect.0.clamp(screen.0 + hw + 2, screen.2 - hw - 2),
                c.rect.1.clamp(screen.1 + hh + 2, screen.3 - hh - 2),
            );
            (!crowded(corner.0, corner.1)).then_some(corner)
        });
        if let Some(p) = at {
            out.push(((*c).clone(), p));
            if out.len() == MOST_NUMBERS {
                break;
            }
        }
    }
    out
}

// ---------------------------------------------------------------- places the vision model points at

/// What the vision model is told about pointing. The places of the controls come from Windows, so they are exact; the
/// boxes this model draws by eye were often hundreds of pixels off (22 Dec), so it only gives numbers.
pub const HOW_TO_MARK: &str = "To point at controls from the list, end with one line of JSON, at most 4 of them in the order he needs them: [{\"id\": 12, \"label\": \"1 to 4 words\"}]. If it isn't in the list, leave that line out. Never talk about that line, the list or the numbers.";

/// Takes the JSON that says where to point (`HOW_TO_MARK`) out of a model's answer. `controls`: the list it was given.
pub fn cut_marks(reply: &str, controls: &[Control]) -> (String, Vec<Mark>) {
    let Some(start) = ["[{", "[ {", "[\n", "{\"id\"", "{\"bbox", "{\"label\"", "```"].iter().filter_map(|k| reply.find(k)).min() else {
        return (reply.trim().to_string(), Vec::new());
    };
    let (said, json) = reply.split_at(start);
    let place = |v: &serde_json::Value| -> Option<(Rect, String)> {
        let label: String = v["label"].as_str().unwrap_or("").trim().chars().take(60).collect();
        let id = v["id"].as_u64().or_else(|| v["id"].as_str().and_then(|s| s.trim().parse().ok()));
        if let Some(c) = id.and_then(|i| controls.get((i as usize).wrapping_sub(1))) {
            let name = c.name.replace('&', "").chars().take(40).collect();
            return Some((c.rect, if label.is_empty() { name } else { label }));
        }
        None
    };
    let mut found: Vec<(Rect, String)> = Vec::new();
    for object in json.split('{').skip(1) {
        let Some(end) = object.find('}') else { continue };
        let Ok(v) = serde_json::from_str(&format!("{{{}", &object[..=end])) else { continue };
        if let Some(p) = place(&v).filter(|p| found.len() < 4 && !found.iter().any(|f| f.0 == p.0)) {
            found.push(p);
        }
    }
    // words after the JSON are for him too
    let rest = json.rfind(['}', ']']).map_or("", |i| &json[i + 1..]).trim_matches(|c: char| c == '`' || c == ']' || c.is_whitespace());
    let many = found.len() > 1;
    let marks = found
        .into_iter()
        .enumerate()
        .map(|(i, (rect, label))| Mark::Place { rect, label, step: if many { i + 1 } else { 0 } })
        .collect();
    (format!("{} {}", said.trim(), rest).trim().to_string(), marks)
}

// ---------------------------------------------------------------- the window

const WM_MARKS_CLOSE: u32 = WM_APP + 51;

/// The newest drawing: its number, and its window once it is there.
static NEWEST: Mutex<(u64, isize)> = Mutex::new((0, 0));

/// The window of the newest drawing, 0 when there is none.
pub fn window() -> isize {
    NEWEST.lock().unwrap_or_else(|e| e.into_inner()).1
}

/// Draws `marks` over the monitor `screen` for `life`, instead of what was drawn before.
pub fn show(marks: Vec<Mark>, screen: Rect, life: Duration) {
    clear();
    if marks.is_empty() || (cfg!(test) && std::env::var("MIMIR_MARKS_LIVE").is_err()) {
        return;
    }
    let id = NEWEST.lock().unwrap_or_else(|e| e.into_inner()).0;
    let _ = std::thread::Builder::new()
        .name("mimir-marks".into())
        .spawn(move || unsafe { run_window(id, &marks, screen, life) });
}

/// Takes the drawing off the screen; gone when this returns.
pub fn clear() {
    *NUMBERS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let hwnd = {
        let mut n = NEWEST.lock().unwrap_or_else(|e| e.into_inner());
        n.0 += 1;
        std::mem::take(&mut n.1)
    };
    if hwnd != 0 {
        let mut res = 0;
        unsafe { SendMessageTimeoutW(hwnd as HWND, WM_MARKS_CLOSE, 0, 0, SMTO_ABORTIFHUNG, 250, &mut res) };
    }
}

/// What the marks point at, for the log.
pub fn labels(marks: &[Mark]) -> String {
    marks.iter().filter_map(|m| if let Mark::Place { label, .. } = m { Some(label.as_str()) } else { None }).collect::<Vec<_>>().join(", ")
}

pub(crate) fn scale_of(screen: Rect) -> f32 {
    let r = RECT { left: screen.0, top: screen.1, right: screen.2, bottom: screen.3 };
    let (mut dx, mut dy) = (96u32, 96u32);
    let ok = unsafe { GetDpiForMonitor(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } == 0;
    if ok { (dx as f32 / 96.0).clamp(1.0, 4.0) } else { 1.0 }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MARKS_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn run_window(id: u64, marks: &[Mark], screen: Rect, life: Duration) {
    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let drawing = Drawing::new(marks, screen, scale_of(screen));
    let (x, y, w, h) = (drawing.bounds.0, drawing.bounds.1, drawing.bounds.2 - drawing.bounds.0, drawing.bounds.3 - drawing.bounds.1);
    if w <= 0 || h <= 0 {
        return;
    }
    let hinst = GetModuleHandleW(std::ptr::null());
    let class: Vec<u16> = "MimirMarks\0".encode_utf16().collect();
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
        x,
        y,
        w,
        h,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        hinst,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        return;
    }
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = new_dib(dc, w, h, &mut bits);
    if !dib.is_null() && !bits.is_null() {
        let old = SelectObject(dc, dib as _);
        drawing.draw(&mut Canvas { px: std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize), w, h });
        let paint = |alpha: f32| {
            let (at, size, zero) = (POINT { x, y }, SIZE { cx: w, cy: h }, POINT { x: 0, y: 0 });
            // AC_SRC_OVER, AC_SRC_ALPHA
            let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0) as u8, AlphaFormat: 1 };
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &at, &size, dc, &zero, 0, &blend, ULW_ALPHA);
        };
        paint(0.0);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let current = {
            let mut n = NEWEST.lock().unwrap_or_else(|e| e.into_inner());
            if n.0 == id {
                n.1 = hwnd as isize;
            }
            n.0 == id
        };
        if current {
            let born = Instant::now();
            let blinks = marks.iter().any(|m| matches!(m, Mark::Place { .. }));
            SetTimer(hwnd, 1, 16, None);
            let mut calm = false;
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_TIMER && msg.hwnd == hwnd {
                    let t = born.elapsed().as_secs_f32();
                    let left = life.as_secs_f32() - t;
                    if left <= 0.0 {
                        DestroyWindow(hwnd);
                    } else if left < 0.25 {
                        if calm {
                            calm = false;
                            SetTimer(hwnd, 1, 16, None);
                        }
                        paint(left / 0.25);
                    } else if t < if blinks { 1.3 } else { 0.16 } {
                        // it fades in, and a box blinks twice so the eye finds it
                        let fade = (t / 0.16).min(1.0);
                        let blink = if blinks && t > 0.3 { 0.72 + 0.28 * ((t - 0.3) * std::f32::consts::TAU / 0.5).cos() } else { 1.0 };
                        paint(fade * blink);
                    } else if !calm {
                        // nothing moves until the end: one more timer message
                        calm = true;
                        paint(1.0);
                        SetTimer(hwnd, 1, ((left - 0.25).max(0.02) * 1000.0) as u32, None);
                    }
                    continue;
                }
                DispatchMessageW(&msg);
            }
            let mut n = NEWEST.lock().unwrap_or_else(|e| e.into_inner());
            if n.0 == id {
                n.1 = 0;
            }
        } else {
            DestroyWindow(hwnd);
        }
        SelectObject(dc, old);
        DeleteObject(dib as _);
    } else {
        DestroyWindow(hwnd);
    }
    DeleteDC(dc);
}

// ---------------------------------------------------------------- the drawing

enum Piece {
    Number { x: f32, y: f32, hw: f32, hh: f32, text: TextMask },
    Frame(Rect),
    Arrow { from: (f32, f32), to: (f32, f32) },
    Chip { rect: Rect, text: TextMask, step: Option<TextMask> },
}

struct Drawing {
    pieces: Vec<Piece>,
    /// The part of the screen it covers
    bounds: Rect,
    s: f32,
}

fn grow(r: Rect, by: i32) -> Rect {
    (r.0 - by, r.1 - by, r.2 + by, r.3 + by)
}

fn join(a: Rect, b: Rect) -> Rect {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

fn clip(a: Rect, b: Rect) -> Rect {
    (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3))
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

/// Where the words of a place go (`size` with the room around them), and the arrow from them to the box: under
/// the box, above it, or on its right or left, on the screen and clear of everything in `taken`.
fn place_words(frame: Rect, size: (i32, i32), screen: Rect, taken: &[Rect], s: f32) -> (Rect, (f32, f32), (f32, f32)) {
    let gap = (46.0 * s) as i32;
    let edge = (8.0 * s) as i32;
    let (w, h) = size;
    let (mx, my) = middle(frame);
    let x = (mx - w / 2).clamp(screen.0 + edge, (screen.2 - edge - w).max(screen.0 + edge));
    let y = (my - h / 2).clamp(screen.1 + edge, (screen.3 - edge - h).max(screen.1 + edge));
    let tip = 5.0 * s;
    let r = h as f32 / 2.0;
    let along = |v: f32, lo: i32, hi: i32| v.clamp(lo as f32 + r, (hi as f32 - r).max(lo as f32 + r));
    let options = [
        ((x, frame.3 + gap, x + w, frame.3 + gap + h), 0),
        ((x, frame.1 - gap - h, x + w, frame.1 - gap), 1),
        ((frame.2 + gap, y, frame.2 + gap + w, y + h), 2),
        ((frame.0 - gap - w, y, frame.0 - gap, y + h), 3),
    ];
    let fits = |c: Rect| {
        c.0 >= screen.0 + edge && c.1 >= screen.1 + edge && c.2 <= screen.2 - edge && c.3 <= screen.3 - edge
            && !taken.iter().any(|t| overlap(*t, grow(c, edge)))
    };
    let (chip, side) = options.into_iter().find(|(c, _)| fits(*c)).unwrap_or_else(|| {
        // a box as large as the screen: the words go inside it, at the bottom
        let b = screen.3 - edge * 6 - h;
        ((x, b, x + w, b + h), 4)
    });
    let (fx, fy) = (along(mx as f32, chip.0, chip.2), my as f32);
    let (from, to) = match side {
        0 => ((fx, chip.1 as f32), (mx as f32, frame.3 as f32 + tip)),
        1 => ((fx, chip.3 as f32), (mx as f32, frame.1 as f32 - tip)),
        2 => ((chip.0 as f32, middle(chip).1 as f32), (frame.2 as f32 + tip, fy)),
        3 => ((chip.2 as f32, middle(chip).1 as f32), (frame.0 as f32 - tip, fy)),
        _ => ((0.0, 0.0), (0.0, 0.0)),
    };
    (chip, from, to)
}

impl Drawing {
    unsafe fn new(marks: &[Mark], screen: Rect, s: f32) -> Self {
        let small = font_of(-((12.5 * s).round() as i32));
        let words = font_of(-((15.0 * s).round() as i32));
        let write = |font: HFONT, t: &str, line: f32| draw_text(font, &[t.to_string()], (line * s).round() as i32, 0);
        let mut pieces = Vec::new();
        let mut boxes = Vec::new();
        let mut taken: Vec<Rect> = marks
            .iter()
            .filter_map(|m| if let Mark::Place { rect, .. } = m { Some(grow(*rect, (6.0 * s) as i32)) } else { None })
            .collect();
        let mut bounds: Option<Rect> = None;
        let mut cover = |r: Rect| bounds = Some(bounds.map_or(r, |b| join(b, r)));
        for m in marks {
            match m {
                Mark::Number { x, y, n } => {
                    let text = write(small, &n.to_string(), 17.0);
                    let hh = 10.0 * s;
                    let hw = (text.w as f32 / 2.0 + 5.0 * s).max(hh);
                    let m = 5.0 * s;
                    cover(((*x as f32 - hw - m) as i32, (*y as f32 - hh - m) as i32, (*x as f32 + hw + m) as i32 + 1, (*y as f32 + hh + m) as i32 + 1));
                    pieces.push(Piece::Number { x: *x as f32, y: *y as f32, hw, hh, text });
                }
                Mark::Place { rect, label, step } => {
                    let frame = clip(grow(*rect, (5.0 * s) as i32), grow(screen, -((3.0 * s) as i32)));
                    cover(grow(frame, (14.0 * s) as i32));
                    boxes.push(frame);
                    if label.is_empty() && *step == 0 {
                        continue;
                    }
                    let text = write(words, label, 21.0);
                    let step = (*step > 0).then(|| write(small, &step.to_string(), 17.0));
                    let h = (34.0 * s) as i32;
                    let w = text.w + (28.0 * s) as i32 + if step.is_some() { (28.0 * s) as i32 } else { 0 };
                    let (chip, from, to) = place_words(frame, (w, h), screen, &taken, s);
                    taken.push(chip);
                    cover(grow(chip, (14.0 * s) as i32));
                    if from != to {
                        pieces.push(Piece::Arrow { from, to });
                    }
                    pieces.push(Piece::Chip { rect: chip, text, step });
                }
            }
        }
        // the boxes go under the words of the others
        for f in boxes.into_iter().rev() {
            pieces.insert(0, Piece::Frame(f));
        }
        for f in [small, words] {
            DeleteObject(f as _);
        }
        Drawing { pieces, bounds: clip(bounds.unwrap_or((0, 0, 0, 0)), screen), s }
    }

    fn draw(&self, cv: &mut Canvas) {
        let s = self.s;
        let (ox, oy) = (self.bounds.0 as f32, self.bounds.1 as f32);
        let light = mix(ICE, [1.0; 3], 0.35);
        for p in &self.pieces {
            match p {
                Piece::Number { x, y, hw, hh, text } => {
                    let (cx, cy) = (x - ox, y - oy);
                    let r = 6.0 * s;
                    let m = 5.0 * s;
                    cv.each(cx - hw - m, cy - hh - m, cx + hw + m, cy + hh + m, |px, fx, fy| {
                        let d = sd_box(fx - cx, fy - cy, *hw, *hh, r);
                        let ds = sd_box(fx - cx, fy - cy - 1.0 * s, *hw, *hh, r);
                        over(px, [0.0; 3], 0.45 * (1.0 - smoothstep(-1.0 * s, 4.0 * s, ds)));
                        // a dark rim, so it stands out on white and on black
                        over(px, BODY_BOTTOM, (0.5 - (d - 1.2 * s)).clamp(0.0, 1.0));
                        over(px, mix(light, ICE, ((fy - cy) / hh * 0.5 + 0.5).clamp(0.0, 1.0)), (0.5 - d).clamp(0.0, 1.0));
                    });
                    put_text(cv, text, cx - text.w as f32 / 2.0 + 1.0, cy - text.h as f32 / 2.0, BODY_BOTTOM);
                }
                Piece::Frame(r) => {
                    let (cx, cy) = ((r.0 + r.2) as f32 / 2.0 - ox, (r.1 + r.3) as f32 / 2.0 - oy);
                    let (hw, hh) = ((r.2 - r.0) as f32 / 2.0, (r.3 - r.1) as f32 / 2.0);
                    let rad = (9.0 * s).min(hw).min(hh);
                    let m = 13.0 * s;
                    cv.each(cx - hw - m, cy - hh - m, cx + hw + m, cy + hh + m, |px, fx, fy| {
                        let d = sd_box(fx - cx, fy - cy, hw, hh, rad);
                        if d < -9.0 * s {
                            return;
                        }
                        let glow = 0.42 * (1.0 - smoothstep(0.0, if d > 0.0 { m } else { 9.0 * s }, d.abs()));
                        over(px, ICE, glow);
                        let ring = d.abs() - 1.6 * s;
                        over(px, BODY_BOTTOM, (0.5 - (ring - 1.3 * s)).clamp(0.0, 1.0) * 0.85);
                        over(px, light, (0.5 - ring).clamp(0.0, 1.0));
                    });
                }
                Piece::Arrow { from, to } => {
                    let (ax, ay, bx, by) = (from.0 - ox, from.1 - oy, to.0 - ox, to.1 - oy);
                    let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt().max(1.0);
                    let (dx, dy) = ((bx - ax) / len, (by - ay) / len);
                    let head = 13.0 * s;
                    // the line ends inside the head
                    let (ex, ey) = (bx - dx * head * 0.7, by - dy * head * 0.7);
                    let m = 12.0 * s;
                    cv.each(ax.min(bx) - m, ay.min(by) - m, ax.max(bx) + m, ay.max(by) + m, |px, fx, fy| {
                        let line = sd_segment(fx, fy, ax, ay, ex, ey) - 1.7 * s;
                        // how far behind the tip, and how far from the middle line
                        let back = (bx - fx) * dx + (by - fy) * dy;
                        let side = ((fx - bx) * dy - (fy - by) * dx).abs();
                        let tri = (side - back * 0.52).max(back - head) * 0.88;
                        let d = line.min(if back > -2.0 * s { tri } else { f32::MAX });
                        over(px, BODY_BOTTOM, (0.5 - (d - 1.4 * s)).clamp(0.0, 1.0) * 0.85);
                        over(px, light, (0.5 - d).clamp(0.0, 1.0));
                    });
                }
                Piece::Chip { rect, text, step } => {
                    let (cx, cy) = ((rect.0 + rect.2) as f32 / 2.0 - ox, (rect.1 + rect.3) as f32 / 2.0 - oy);
                    let (hw, hh) = ((rect.2 - rect.0) as f32 / 2.0, (rect.3 - rect.1) as f32 / 2.0);
                    let m = 12.0 * s;
                    cv.each(cx - hw - m, cy - hh - m, cx + hw + m, cy + hh + m, |px, fx, fy| {
                        let d = sd_box(fx - cx, fy - cy, hw, hh, hh);
                        let ds = sd_box(fx - cx, fy - cy - 2.0 * s, hw, hh, hh);
                        over(px, [0.0; 3], 0.34 * (1.0 - smoothstep(-3.0 * s, m, ds)));
                        over(px, light, (0.5 - (d - 1.4 * s)).clamp(0.0, 1.0));
                        over(px, mix(BODY_TOP, BODY_BOTTOM, ((fy - cy) / hh * 0.5 + 0.5).clamp(0.0, 1.0)), (0.5 - d).clamp(0.0, 1.0));
                    });
                    let mut tx = cx - hw + 14.0 * s;
                    if let Some(n) = step {
                        let (bx, r) = (cx - hw + hh, 11.0 * s);
                        cv.each(bx - r - 1.0, cy - r - 1.0, bx + r + 1.0, cy + r + 1.0, |px, fx, fy| {
                            let d = ((fx - bx).powi(2) + (fy - cy).powi(2)).sqrt() - r;
                            over(px, ICE, (0.5 - d).clamp(0.0, 1.0));
                        });
                        put_text(cv, n, bx - n.w as f32 / 2.0 + 1.0, cy - n.h as f32 / 2.0, BODY_BOTTOM);
                        tx += 24.0 * s;
                    }
                    put_text(cv, text, tx, cy - text.h as f32 / 2.0, [1.0; 3]);
                }
            }
        }
    }
}

fn put_text(cv: &mut Canvas, t: &TextMask, x: f32, y: f32, col: [f32; 3]) {
    let (x0, y0) = (x.round() as i32, y.round() as i32);
    for my in 0..t.h {
        for mx in 0..t.w {
            let c = t.mask[(my * t.w + mx) as usize];
            let (px, py) = (x0 + mx, y0 + my);
            if c > 0 && px >= 0 && py >= 0 && px < cv.w && py < cv.h {
                over(&mut cv.px[(py * cv.w + px) as usize], col, c as f32 / 255.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = (0, 0, 1920, 1080);

    fn c(name: &str, kind: &'static str, rect: Rect) -> Control {
        Control { name: name.into(), kind, rect }
    }

    #[test]
    fn number_words() {
        use NumberAsk::*;
        for (t, want) in [
            ("Show numbers.", Show),
            ("Hey Mimir, show me the numbers please", Show),
            ("Hide the numbers.", Hide),
            ("Click 7.", Click(7, ClickKind::Left)),
            ("click on number seven", Click(7, ClickKind::Left)),
            ("Double click 12", Click(12, ClickKind::Double)),
            ("Right-click on 3.", Click(3, ClickKind::Right)),
            ("twenty-one", Click(21, ClickKind::Left)),
            ("Number forty two.", Click(42, ClickKind::Left)),
            ("Open 5", Click(5, ClickKind::Left)),
            ("Two.", Click(2, ClickKind::Left)),
            ("To.", Click(2, ClickKind::Left)),
            ("99", Click(99, ClickKind::Left)),
        ] {
            assert_eq!(parse_numbers(t, true), Some(want), "{}", t);
        }
        for t in ["scroll down", "click Save", "open Brave", "for example", "what is seven times two", "0", "100", "seventy seven eight", "one more time"] {
            assert_eq!(parse_numbers(t, true), None, "{}", t);
        }
        // with no numbers on the screen only "click number 7" is about them
        assert_eq!(parse_numbers("click number 7", false), Some(Click(7, ClickKind::Left)));
        for t in ["click 7", "seven", "number seven", "press 7", "open 5", "numbers", "two"] {
            assert_eq!(parse_numbers(t, false), None, "{}", t);
        }
        assert_eq!(parse_numbers("show numbers", false), Some(Show));
    }

    #[test]
    fn numbers_stand_beside_their_controls() {
        let mut cs = vec![c("Back", "button", (10, 10, 50, 40)), c("Forward", "button", (120, 10, 160, 40))];
        // files in a list, each with its "Name" and "Date modified" cells
        for i in 0..30 {
            let y = 100 + i * 28;
            cs.push(c(&format!("file{}", i), "item", (300, y, 1400, y + 27)));
            cs.push(c("Name", "box", (310, y + 2, 700, y + 25)));
            cs.push(c("Date modified", "box", (710, y + 2, 900, y + 25)));
        }
        cs.push(c("off the screen", "button", (2000, 10, 2050, 40)));
        cs.push(c("Back", "button", (10, 10, 50, 40)));
        let got = place_numbers(&cs, SCREEN, 1.0);
        assert_eq!(got.len(), 32);
        assert!(got.iter().all(|(c, _)| c.kind != "box" && c.rect.0 < 1920));
        for (i, (c, p)) in got.iter().enumerate() {
            assert!(contains(SCREEN, p.0, p.1));
            // close to its own control, and not on top of another number
            assert!((p.0 - c.rect.0).abs() < 70 && p.1 >= c.rect.1 - 14 && p.1 <= c.rect.3 + 14, "{:?} {:?}", c, p);
            assert!(got.iter().skip(i + 1).all(|(_, q)| (p.0 - q.0).abs() >= 24 || (p.1 - q.1).abs() >= 20));
        }
    }

    #[test]
    fn marks_from_the_model() {
        let list = [c("&File", "menu", (15, 2, 60, 22)), c("Document", "box", (0, 0, 1900, 1000)), c("Print", "button", (100, 300, 200, 330))];
        // controls by their number in the list
        let (said, marks) = cut_marks("First File, then Print.\n[{\"id\": 1, \"label\": \"File\"}, {\"id\": \"3\"}]", &list);
        assert_eq!(said, "First File, then Print.");
        assert_eq!(marks[0], Mark::Place { rect: (15, 2, 60, 22), label: "File".into(), step: 1 });
        assert_eq!(marks[1], Mark::Place { rect: (100, 300, 200, 330), label: "Print".into(), step: 2 });
        // in a code block with words after it
        let (said, marks) = cut_marks("Top left, lad.\n```json\n[\n  {\"id\": 1, \"label\": \"File menu\"}\n]\n```\nThe first one.", &list);
        assert_eq!(said, "Top left, lad. The first one.");
        assert_eq!(marks, vec![Mark::Place { rect: (15, 2, 60, 22), label: "File menu".into(), step: 0 }]);
        // nothing to point at: a number that is not in the list, the whole screen, an answer that was cut off
        for t in ["Hm. [{\"id\": 40}]", "Hm. [{\"bbox_2d\": [0, 0, 1000, 1000]}]", "Hm. [{\"id\": 1, \"lab", "Hm."] {
            assert_eq!(cut_marks(t, &list), ("Hm.".to_string(), vec![]), "{}", t);
        }
    }

    #[test]
    fn a_numbered_control_is_found_after_the_page_moved() {
        let was = c("Reply", "button", (100, 500, 160, 520));
        let now = [c("Reply", "button", (100, 100, 160, 120)), c("Reply", "button", (100, 460, 160, 480)), c("Send", "button", (100, 500, 160, 520))];
        assert_eq!(find_again(&now, &was).unwrap().rect, (100, 460, 160, 480));
        assert!(find_again(&now[2..], &was).is_none());
    }

    #[test]
    fn words_stay_on_the_screen_and_apart() {
        let boxes = [(5, 5, 60, 40), (1850, 5, 1915, 40), (5, 1040, 200, 1075), (900, 500, 1000, 540), (900, 560, 1000, 600), (0, 0, 1920, 1080)];
        let mut taken: Vec<Rect> = boxes[..5].to_vec();
        for f in boxes {
            let (chip, from, to) = place_words(f, (220, 34), SCREEN, &taken, 1.0);
            assert!(chip.0 >= 0 && chip.1 >= 0 && chip.2 <= 1920 && chip.3 <= 1080, "{:?} {:?}", f, chip);
            assert!(!taken.iter().any(|t| overlap(*t, chip)), "{:?} {:?}", f, chip);
            if from != to {
                assert!(!contains(chip, to.0 as i32, to.1 as i32));
            }
            taken.push(chip);
        }
    }

    /// Draws both kinds on a light and a dark ground, for looking at (MIMIR_MARKS_PREVIEW: the .jpg).
    #[test]
    #[ignore]
    fn preview() {
        let (w, h) = (1100, 420);
        let screen = (0, 0, w, h);
        let cs = [
            c("File", "menu", (60, 40, 100, 64)), c("Edit", "menu", (150, 40, 190, 64)), c("View", "menu", (192, 40, 236, 64)),
            c("Save", "button", (340, 40, 420, 74)), c("Cancel", "button", (424, 40, 520, 74)), c("a.txt", "item", (60, 110, 520, 134)),
            c("b.txt", "item", (60, 136, 520, 160)),
        ];
        let mut marks: Vec<Mark> = place_numbers(&cs, screen, 1.0).iter().enumerate().map(|(i, (_, p))| Mark::Number { x: p.0, y: p.1, n: i * 9 + 1 }).collect();
        marks.push(Mark::Place { rect: (700, 60, 780, 90), label: "Settings".into(), step: 0 });
        marks.push(Mark::Place { rect: (120, 230, 260, 262), label: "Open this first".into(), step: 1 });
        marks.push(Mark::Place { rect: (820, 330, 1000, 360), label: "Then press Print".into(), step: 2 });
        let d = unsafe { Drawing::new(&marks, screen, 1.0) };
        let (bw, bh) = (d.bounds.2 - d.bounds.0, d.bounds.3 - d.bounds.1);
        let mut px = vec![0u32; (bw * bh) as usize];
        d.draw(&mut Canvas { px: &mut px, w: bw, h: bh });
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let ground = if x < w / 2 { [250.0, 250.0, 250.0] } else { [32.0, 34.0, 40.0] };
                let hit = cs.iter().any(|c| contains(c.rect, x, y));
                let ground: [f32; 3] = if hit { [170.0, 180.0, 190.0] } else { ground };
                let p = if contains(d.bounds, x, y) { px[((y - d.bounds.1) * bw + x - d.bounds.0) as usize] } else { 0 };
                let a = (p >> 24) as f32 / 255.0;
                for (i, sh) in [16, 8, 0].into_iter().enumerate() {
                    rgb.push((((p >> sh) & 255) as f32 + ground[i] * (1.0 - a)).min(255.0) as u8);
                }
            }
        }
        let path = std::env::var("MIMIR_MARKS_PREVIEW").unwrap_or_else(|_| "marks.jpg".into());
        jpeg_encoder::Encoder::new_file(path, 92).unwrap().encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).unwrap();
    }
}
