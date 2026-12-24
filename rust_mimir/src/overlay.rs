//! The pill at the top of the screen: what Mimir is doing, at a glance.
//! - Listening (after "Hey Mimir" or Page Up): a wave of three colours that follows the real voice
//! - A question that waits for a spoken answer ("Say yes to press Send"): the question, in amber
//! - What it heard, with a spinner while it works ("Looking at your screen")
//! - The words as they are spoken, moving with the voice; a text longer than the pill scrolls along
//! - "Done" for instant commands that say nothing ("Scroll down"), gone in 2 seconds
//! - Advanced mode: stays up the whole time Mimir listens without the wake word
//! - A second, small pill when a timed switch did its work ("3 minutes over"): it comes down from the edge of the
//!   screen, or from behind the pill above when that is there, and goes back up after a moment
//!
//! It has its own thread and window: layered (per-pixel alpha), topmost, click-through, never takes
//! the focus, drawn in software. The voice thread only stores the new state and posts a message, so
//! nothing here can delay listening or speaking. Hidden, it runs no timer and uses no CPU.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW,
    GetTextExtentPoint32W, GetTextFaceW, GetTextMetricsW, MonitorFromWindow, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, TextOutW, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTOPRIMARY, TEXTMETRICW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW, KillTimer, PostMessageW,
    RegisterClassExW, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_MOUSEACTIVATE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Hidden,
    /// After the wake word: waiting for the command
    Listening,
    /// A question waits for a spoken answer (no wake word needed)
    Answer(String),
    /// What was heard ("" while it is still being written down)
    Heard(String),
    /// A step that takes a moment: "Looking at your screen"
    Working(String),
    /// The reply being spoken
    Speaking(String),
    /// An instant command ran
    Done(String),
    /// Something to know: "Didn't catch that", "Microphone off"
    Note(String),
    /// Advanced mode: Mimir listens to everything, no wake word
    Live,
}

struct State {
    mode: Mode,
    /// What the pill goes back to when a Done, Note or finished sentence runs out: Live in advanced mode
    base: Mode,
    seq: u64,
    since: Instant,
    expires: Option<Instant>,
    /// The whole reply being spoken (the question, when an answer is expected next)
    last_spoken: String,
    voice: Option<Voice>,
    last_note: Option<(String, Instant)>,
}

fn nothing() -> Mutex<State> {
    Mutex::new(State {
        mode: Mode::Hidden,
        base: Mode::Hidden,
        seq: 0,
        since: Instant::now(),
        expires: None,
        last_spoken: String::new(),
        voice: None,
        last_note: None,
    })
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(nothing)
}

/// What the small second pill shows; it knows nothing of the one above.
fn small_state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(nothing)
}

/// The sentence being spoken now
#[derive(Clone)]
struct Voice {
    /// Level per 20 ms (none when Piper speaks)
    env: Vec<Bands>,
    /// When it started playing
    at: Instant,
    /// Which letters of the reply it is, spaces not counted
    from: usize,
    to: usize,
}

impl Voice {
    /// The letter the voice is at, a moment ahead so that its line is there in time.
    fn letter(&self, now: Instant) -> usize {
        let all = (self.to - self.from) as f32;
        let secs = if self.env.is_empty() { all / 14.0 } else { self.env.len() as f32 * 0.02 };
        let done = (now.duration_since(self.at).as_secs_f32() + 0.25) / secs.max(0.1);
        self.from + (all * done.min(1.0)) as usize
    }
}

fn letters(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

static PILL_HWND: AtomicIsize = AtomicIsize::new(0);
static SMALL_HWND: AtomicIsize = AtomicIsize::new(0);
/// Loudness of the low, middle and high sounds, 0..1 each
type Bands = [f32; 3];
/// The microphone chunk recorded last, per 20 ms, and when it came
static MIC: Mutex<([Bands; 4], Option<Instant>)> = Mutex::new(([[0.0; 3]; 4], None));

fn mic_silent() {
    *MIC.lock().unwrap_or_else(|e| e.into_inner()) = ([[0.0; 3]; 4], None);
}
const WM_PILL_WAKE: u32 = WM_APP + 41;

fn wake() {
    wake_window(&PILL_HWND);
}

fn wake_window(window: &AtomicIsize) {
    let h = window.load(Ordering::Acquire);
    if h != 0 {
        unsafe {
            PostMessageW(h as HWND, WM_PILL_WAKE, 0, 0);
        }
    }
}

fn set_locked(s: &mut State, mode: Mode) {
    s.mode = mode;
    s.seq += 1;
    s.since = Instant::now();
    s.expires = None;
}

fn set(mode: Mode) {
    {
        let mut s = state().lock().unwrap();
        if s.mode == mode && s.expires.is_none() {
            return;
        }
        if !matches!(mode, Mode::Speaking(_)) {
            s.voice = None;
        }
        set_locked(&mut s, mode);
    }
    wake();
}

/// The tray status, as the voice thread sets it: the pill follows it.
pub fn status(st: &str) {
    match st {
        "listening command" => {
            mic_silent();
            set(Mode::Listening);
        }
        "interactive listening" => {
            mic_silent();
            let q = last_question(&state().lock().unwrap().last_spoken);
            set(Mode::Answer(if q.is_empty() { "Go ahead, I'm listening".into() } else { q }));
        }
        "thinking" => {
            let keep = matches!(state().lock().unwrap().mode, Mode::Heard(_) | Mode::Working(_));
            if !keep {
                set(Mode::Heard(String::new()));
            }
        }
        "advanced live" | "private + adv" => {
            {
                let mut s = state().lock().unwrap();
                s.base = Mode::Live;
                // a Done or Note runs its time first, then the pill goes back to Live
                if matches!(s.mode, Mode::Done(_) | Mode::Note(_)) || s.mode == Mode::Live {
                    return;
                }
            }
            set(Mode::Live);
        }
        "muted" => note("Microphone off"),
        "mic error" => note("Can't reach the microphone, retrying"),
        "listening" | "private offline" => {
            state().lock().unwrap().base = Mode::Hidden;
            hide();
        }
        _ => {}
    }
}

/// Back to nothing (or Live in advanced mode). A Done or Note stays until its time is up.
pub fn hide() {
    {
        let mut s = state().lock().unwrap();
        if matches!(s.mode, Mode::Done(_) | Mode::Note(_)) || s.mode == s.base {
            return;
        }
        let base = s.base.clone();
        s.voice = None;
        set_locked(&mut s, base);
    }
    wake();
}

/// The words just heard (shown with a spinner until the reply).
pub fn heard(text: &str) {
    set(Mode::Heard(text.trim().to_string()));
}

/// A step that takes a moment: "Looking at your screen".
pub fn working(text: &str) {
    set(Mode::Working(text.trim().to_string()));
}

/// An instant command ran ("scroll down" shows as "Scroll down"), for 2 seconds.
pub fn done(label: &str) {
    set(Mode::Done(sentence_case(label.trim().trim_end_matches('.'))));
}

/// A short notice for 2.6 seconds. The same notice again within 30 seconds is not shown twice.
pub fn note(text: &str) {
    {
        let mut s = state().lock().unwrap();
        if let Some((t, at)) = &s.last_note {
            if t == text && at.elapsed() < Duration::from_secs(30) {
                return;
            }
        }
        s.last_note = Some((text.to_string(), Instant::now()));
    }
    set(Mode::Note(text.to_string()));
}

/// A time ran out and its switch was made: "3 minutes over" with a tick in the small pill, for a moment. `worked` false:
/// the switch did not answer, so an amber "!" instead.
pub fn time_over(text: &str, worked: bool) {
    const STAYS: Duration = Duration::from_millis(3600);
    {
        let mut s = small_state().lock().unwrap();
        let text = sentence_case(text.trim());
        set_locked(&mut s, if worked { Mode::Done(text) } else { Mode::Note(text) });
        s.expires = Some(Instant::now() + if worked { STAYS } else { STAYS * 2 });
    }
    wake_window(&SMALL_HWND);
}

/// A question shown in the pill and not said out loud ("Copy “report.pdf” and 2 more?"); the next
/// words answer it.
pub fn ask(question: &str) {
    let q = question.trim().to_string();
    {
        let mut s = state().lock().unwrap();
        s.last_spoken = q.clone();
        s.voice = None;
    }
    mic_silent();
    set(Mode::Answer(q));
}

/// The question at the end of what Mimir said ("Done. Anything else?" -> "Anything else?"), else all
/// of it. A sentence ends at . ! or ? followed by a space, so "3.5" and "“a.pdf”" stay whole.
pub fn last_question(text: &str) -> String {
    let t = text.trim();
    if !t.ends_with('?') {
        return t.to_string();
    }
    let body = &t[..t.len() - 1];
    let mut start = 0;
    let mut prev_end = false;
    for (i, c) in body.char_indices() {
        if prev_end && c.is_whitespace() {
            start = i;
        }
        prev_end = matches!(c, '.' | '!' | '?');
    }
    let q = t[start..].trim();
    if q.is_empty() { t.to_string() } else { q.to_string() }
}

/// Mimir starts speaking `full_text` (kept as the question, should an answer be expected next).
pub fn speech_started(full_text: &str) {
    state().lock().unwrap().last_spoken = full_text.trim().to_string();
}

/// Sentence `i` of a reply starts playing: the pill shows the reply, scrolls to that sentence and moves with
/// its loudness.
pub fn speaking(sentences: &[String], i: usize, pcm: &[f32], sr: u32) {
    let env = envelope(pcm, sr);
    let from = sentences[..i].iter().map(|s| letters(s)).sum();
    let to = from + letters(&sentences[i]);
    {
        let mut s = state().lock().unwrap();
        s.voice = Some(Voice { env, at: Instant::now(), from, to });
        set_locked(&mut s, Mode::Speaking(sentences.join(" ").trim().to_string()));
    }
    wake();
}

/// The speech ended: the last sentence stays a moment, then the pill goes.
pub fn speech_done() {
    {
        let mut s = state().lock().unwrap();
        if !matches!(s.mode, Mode::Speaking(_)) {
            return;
        }
        s.voice = None;
        s.expires = Some(Instant::now() + Duration::from_millis(900));
    }
    wake();
}

/// The microphone chunk just recorded (16 kHz) and the room's noise level: the wave follows it.
pub fn mic_chunk(chunk: &[f32], noise: f32) {
    let mut out = [[0.0f32; 3]; 4];
    // the middle and high sounds of a voice are weaker, and so is their share of the room's noise
    let scale = [1.0 / noise.max(2e-4), 1.6 / noise.max(2e-4), 3.2 / noise.max(2e-4)];
    for (o, b) in out.iter_mut().zip(band_levels(chunk, 16000)) {
        for k in 0..3 {
            let db = 20.0 * (b[k] * scale[k]).max(1e-3).log10();
            o[k] = ((db - 4.0) / 28.0).clamp(0.0, 1.0);
        }
    }
    *MIC.lock().unwrap_or_else(|e| e.into_inner()) = (out, Some(Instant::now()));
}

/// Loudness (RMS) of the low (under 500 Hz), middle and high (over 1.8 kHz) sounds, per 20 ms.
fn band_levels(pcm: &[f32], sr: u32) -> Vec<Bands> {
    let k = |hz: f32| 1.0 - (-std::f32::consts::TAU * hz / sr.max(8000) as f32).exp();
    let (ka, kb) = (k(500.0), k(1800.0));
    let (mut a, mut b) = (0.0f32, 0.0f32);
    pcm.chunks((sr / 50).max(1) as usize)
        .map(|c| {
            let mut sum = [0.0f32; 3];
            for &x in c {
                a += ka * (x - a);
                b += kb * (x - b);
                let parts = [a, b - a, x - b];
                for i in 0..3 {
                    sum[i] += parts[i] * parts[i];
                }
            }
            sum.map(|v| (v / c.len() as f32).sqrt())
        })
        .collect()
}

fn sentence_case(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Loudness per 20 ms and band, 0..1 (square root, so quiet syllables still show).
fn envelope(pcm: &[f32], sr: u32) -> Vec<Bands> {
    if pcm.is_empty() || sr == 0 {
        return Vec::new();
    }
    let mut env = band_levels(pcm, sr);
    for k in 0..3 {
        let peak = env.iter().map(|b| b[k]).fold(0.0f32, f32::max).max(1e-4);
        for b in env.iter_mut() {
            b[k] = (b[k] / peak).sqrt().min(1.0);
        }
    }
    env
}

/// When the shown state runs out by itself (a safety limit for states that wait on something).
fn time_limit(mode: &Mode, since: Instant, expires: Option<Instant>) -> Option<Instant> {
    if let Some(e) = expires {
        return Some(e);
    }
    // a text longer than the pill gets the time to scroll through
    let more = |t: &str| (letters(t) / 50).saturating_sub(1) as u64 * (READ * 1000.0) as u64;
    let ms = match mode {
        Mode::Done(t) => 2000 + more(t),
        Mode::Note(t) => 2600 + more(t),
        Mode::Listening | Mode::Answer(_) => 25_000,
        Mode::Heard(_) | Mode::Working(_) => 60_000,
        Mode::Speaking(_) => 90_000,
        Mode::Live | Mode::Hidden => return None,
    };
    Some(since + Duration::from_millis(ms))
}

/// Leaves the pill, the numbers and Mimir's pointer out of captures while it lives, so that a screenshot and the text
/// recognition get what is under them. On the screen they stay.
pub struct OutOfCapture(Vec<isize>);

impl OutOfCapture {
    pub fn new() -> Self {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
        let hidden: Vec<isize> = [PILL_HWND.load(Ordering::Acquire), SMALL_HWND.load(Ordering::Acquire), crate::marks::window(), crate::pointer::window()]
            .into_iter()
            .filter(|h| *h != 0 && unsafe { SetWindowDisplayAffinity(*h as _, WDA_EXCLUDEFROMCAPTURE) } != 0)
            .collect();
        if !hidden.is_empty() {
            // the change shows from the next frame DWM composes
            unsafe {
                windows_sys::Win32::Graphics::Dwm::DwmFlush();
                windows_sys::Win32::Graphics::Dwm::DwmFlush();
            }
        }
        OutOfCapture(hidden)
    }
}

impl Drop for OutOfCapture {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_NONE};
        for h in &self.0 {
            unsafe { SetWindowDisplayAffinity(*h as _, WDA_NONE) };
        }
    }
}

/// Starts the pill's thread (once).
pub fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("mimir-pill".into())
        .spawn(|| unsafe { run() });
}

// ---------------------------------------------------------------- layout

/// Sizes in logical pixels (x the monitor's scale).
const MARGIN: f32 = 16.0; // room for the shadow
const H1: f32 = 42.0; // one line of text
const LINE: f32 = 19.0; // each further line
const RADIUS: f32 = 21.0;
const PAD_L: f32 = 7.0;
const ORB: f32 = 28.0;
const GAP: f32 = 10.0;
const PAD_R: f32 = 16.0;
const TEXT_MAX: f32 = 420.0;
const MIN_W: f32 = 180.0;
const ROWS: usize = 2; // lines of text at a time; more of them scroll
const MAX_LINES: usize = 120; // what is longer ends with "…"
const READ: f32 = 1.8; // seconds per line of a long text that is only shown
const TOP_GAP: f32 = 8.0; // below the top of the work area
const BELOW: f32 = 8.0; // between the pill and the small one under it
const COMES_IN: f32 = 0.42; // seconds the small pill takes to come down
const GOES_IN: f32 = 0.36; // and to go back up
const MAX_W: f32 = PAD_L + ORB + GAP + TEXT_MAX + GAP + 96.0 + PAD_R;

pub(crate) const ICE: [f32; 3] = [0.400, 0.843, 1.000];
const WARN: [f32; 3] = [1.000, 0.784, 0.380];
const OK: [f32; 3] = [0.310, 0.878, 0.690];
const VOICE: [f32; 3] = [0.725, 0.659, 1.000];
const LIVE: [f32; 3] = [1.000, 0.478, 0.576];
pub(crate) const BODY_TOP: [f32; 3] = [0.125, 0.196, 0.353];
pub(crate) const BODY_BOTTOM: [f32; 3] = [0.059, 0.102, 0.212];
const TEXT2: [f32; 3] = [0.827, 0.890, 0.980];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Right {
    None,
    Wave(f32),
    Spinner,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Glyph {
    Core,
    Tick,
    Bang,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Level {
    Mic,
    Voice,
    Calm,
}

#[derive(Clone, PartialEq, Debug)]
struct Look {
    accent: [f32; 3],
    text: String,
    dim: bool,
    right: Right,
    glyph: Glyph,
    level: Level,
}

fn look(mode: &Mode) -> Look {
    let l = |accent, text: &str, dim, right, glyph, level| Look { accent, text: text.to_string(), dim, right, glyph, level };
    match mode {
        Mode::Hidden => l(ICE, "", true, Right::None, Glyph::Core, Level::Calm),
        Mode::Listening => l(ICE, "Listening\u{2026}", true, Right::Wave(132.0), Glyph::Core, Level::Mic),
        Mode::Answer(q) => l(WARN, q, false, Right::Wave(76.0), Glyph::Core, Level::Mic),
        Mode::Heard(t) if t.is_empty() => l(ICE, "Thinking\u{2026}", true, Right::Spinner, Glyph::Core, Level::Calm),
        Mode::Heard(t) => l(ICE, &format!("\u{201C}{}\u{201D}", t), true, Right::Spinner, Glyph::Core, Level::Calm),
        Mode::Working(t) => l(ICE, t, false, Right::Spinner, Glyph::Core, Level::Calm),
        Mode::Speaking(t) => l(VOICE, t, false, Right::Wave(76.0), Glyph::Core, Level::Voice),
        Mode::Done(t) => l(OK, t, false, Right::None, Glyph::Tick, Level::Calm),
        Mode::Note(t) => l(WARN, t, false, Right::None, Glyph::Bang, Level::Calm),
        Mode::Live => l(LIVE, "Live \u{00B7} just talk, no wake word", true, Right::Wave(96.0), Glyph::Core, Level::Mic),
    }
}

/// Up to `max_lines` lines no wider than `max_w`; what does not fit ends the last line with "…".
fn wrap(text: &str, max_w: i32, max_lines: usize, measure: &dyn Fn(&str) -> i32) -> Vec<String> {
    let mut words = text.split_whitespace();
    let mut next = words.next();
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    while let Some(word) = next.filter(|_| lines.len() < max_lines) {
        let cand = if cur.is_empty() { word.to_string() } else { format!("{} {}", cur, word) };
        if measure(&cand) <= max_w {
            cur = cand;
            next = words.next();
        } else if cur.is_empty() {
            // one word wider than a line (a path, a link): it goes on in the next line
            let mut cut = 0;
            for (at, ch) in word.char_indices() {
                if cut > 0 && measure(&word[..at + ch.len_utf8()]) > max_w {
                    break;
                }
                cut = at + ch.len_utf8();
            }
            lines.push(word[..cut].to_string());
            next = if cut < word.len() { Some(&word[cut..]) } else { words.next() };
        } else {
            lines.push(std::mem::take(&mut cur));
        }
    }
    let left_over = next.is_some();
    if !cur.is_empty() {
        if lines.len() < max_lines {
            lines.push(cur);
        }
    }
    if left_over {
        if let Some(last) = lines.last_mut() {
            loop {
                let cand = format!("{}\u{2026}", last.trim_end_matches([',', '.', ';', ':', ' ']));
                if measure(&cand) <= max_w || last.is_empty() {
                    *last = cand;
                    break;
                }
                match last.rfind(' ') {
                    Some(p) => last.truncate(p),
                    None => {
                        last.pop();
                    }
                }
            }
        }
    }
    lines
}

// ---------------------------------------------------------------- drawing (premultiplied BGRA)

#[inline]
pub(crate) fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Signed distance to a rounded box centred at the origin (half sizes hw, hh, corner r).
#[inline]
pub(crate) fn sd_box(px: f32, py: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = px.abs() - (hw - r);
    let qy = py.abs() - (hh - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
pub(crate) fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (pax, pay, bax, bay) = (px - ax, py - ay, bx - ax, by - ay);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    let (dx, dy) = (pax - bax * h, pay - bay * h);
    (dx * dx + dy * dy).sqrt()
}

#[inline]
fn pack(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    c(b) | (c(g) << 8) | (c(r) << 16) | (c(a) << 24)
}

#[inline]
pub(crate) fn over(px: &mut u32, col: [f32; 3], a: f32) {
    if a <= 0.002 {
        return;
    }
    let p = *px;
    let f = |s: u32| ((p >> s) & 255) as f32 * (1.0 / 255.0);
    let ia = 1.0 - a;
    *px = pack(
        col[0] * a + f(16) * ia,
        col[1] * a + f(8) * ia,
        col[2] * a + f(0) * ia,
        a + f(24) * ia,
    );
}

/// Adds light to a premultiplied pixel (colours that overlap get brighter).
fn add(px: &mut u32, col: [f32; 3], a: f32) {
    let p = *px;
    let alpha = (p >> 24) & 255;
    let ch = |shift: u32, c: f32| -> u32 {
        let v = ((p >> shift) & 255) as f32 + c * a * 255.0;
        (v + 0.5).min(alpha as f32) as u32
    };
    *px = (alpha << 24) | (ch(16, col[0]) << 16) | (ch(8, col[1]) << 8) | ch(0, col[2]);
}

pub(crate) fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

pub(crate) struct Canvas<'a> {
    pub px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
}

impl Canvas<'_> {
    /// Calls `f(x, y, px_centre_x, px_centre_y)` for the pixels of a box, clipped to the canvas.
    pub fn each(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, mut f: impl FnMut(&mut u32, f32, f32)) {
        let xa = (x0.floor() as i32).max(0);
        let ya = (y0.floor() as i32).max(0);
        let xb = (x1.ceil() as i32).min(self.w);
        let yb = (y1.ceil() as i32).min(self.h);
        for y in ya..yb {
            let row = (y * self.w) as usize;
            for x in xa..xb {
                f(&mut self.px[row + x as usize], x as f32 + 0.5, y as f32 + 0.5);
            }
        }
    }
}

/// The pill's geometry in a frame, physical pixels.
#[derive(Clone, Copy)]
struct Geo {
    cx: f32,
    cy: f32,
    hw: f32,
    hh: f32,
    r: f32,
    s: f32,
}

impl Geo {
    fn left(&self) -> f32 {
        self.cx - self.hw
    }
    /// 1 well inside the pill, 0 outside, fading over the last few pixels (clips content to the body).
    fn inside(&self, x: f32, y: f32) -> f32 {
        let d = sd_box(x - self.cx, y - self.cy, self.hw, self.hh, self.r);
        ((-d - 2.0 * self.s) / (3.0 * self.s)).clamp(0.0, 1.0)
    }
}

/// Shadow, body (top-to-bottom gradient), 1 px edge, and `ROWS` lines of the text from `scroll` pixels down.
fn draw_static(cv: &mut Canvas, g: Geo, text: &TextMask, text_col: [f32; 3], text_a: f32, scroll: f32) {
    let shadow_dy = 3.0 * g.s;
    let blur = 13.0 * g.s;
    let lw = g.s.max(1.0);
    let top = g.cy - g.hh;
    let h = 2.0 * g.hh;
    for y in 0..cv.h {
        let fy = y as f32 + 0.5;
        let py = fy - g.cy;
        let body = mix(BODY_TOP, BODY_BOTTOM, ((fy - top) / h).clamp(0.0, 1.0));
        let row = (y * cv.w) as usize;
        for x in 0..cv.w {
            let px = x as f32 + 0.5 - g.cx;
            let d = sd_box(px, py, g.hw, g.hh, g.r);
            let ds = sd_box(px, py - shadow_dy, g.hw, g.hh, g.r);
            if ds > blur && d > 1.0 {
                continue;
            }
            let p = &mut cv.px[row + x as usize];
            let sa = 0.34 * (1.0 - smoothstep(-0.3 * blur, blur, ds));
            over(p, [0.0, 0.0, 0.0], sa);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                over(p, body, cov * 0.96);
                let edge = cov - (0.5 - (d + lw)).clamp(0.0, 1.0);
                over(p, [1.0, 1.0, 1.0], edge * 0.13);
            }
        }
    }
    if text.w > 0 {
        let tx = (g.left() + (PAD_L + ORB + GAP) * g.s).round() as i32;
        let line = text.h / text.lines.max(1) as i32;
        let view = line * text.lines.min(ROWS) as i32;
        let first = scroll.round() as i32;
        let ty = (g.cy - view as f32 / 2.0).round() as i32 - first;
        // standing still only whole lines show; between two lines they fade out at the edges
        let part = (scroll / line.max(1) as f32).fract();
        let soft = (12.0 * g.s * part.min(1.0 - part)) as i32;
        for my in (first - soft).max(0)..(first + view + soft).min(text.h) {
            let past = (first - my).max(my + 1 - first - view).max(0);
            let edge = 1.0 - past as f32 / (soft + 1) as f32;
            let y = ty + my;
            if y < 0 || y >= cv.h {
                continue;
            }
            for mx in 0..text.w {
                let x = tx + mx;
                if x < 0 || x >= cv.w {
                    continue;
                }
                let c = text.mask[(my * text.w + mx) as usize];
                if c == 0 {
                    continue;
                }
                let clip = g.inside(x as f32 + 0.5, y as f32 + 0.5);
                let a = c as f32 / 255.0 * text_a * clip * edge;
                over(&mut cv.px[(y * cv.w + x) as usize], text_col, a);
            }
        }
    }
}

/// The round badge on the left: a glow that grows with the level, a gradient body, and its glyph (`drawn`: how much of a
/// tick is there already, 0 to 1).
fn draw_orb(cv: &mut Canvas, g: Geo, accent: [f32; 3], glyph: Glyph, level: f32, t: f32, vis_core: f32, drawn: f32) {
    let s = g.s;
    let ox = g.left() + (PAD_L + ORB / 2.0) * s;
    let oy = g.cy;
    let ro = 13.0 * s;
    let rg = (ro + (1.5 + 5.0 * level) * s).min(19.5 * s);
    let ga = 0.14 + 0.32 * level;
    let light = mix(accent, [1.0, 1.0, 1.0], 0.42);
    let dark = mix(accent, [0.0, 0.0, 0.0], 0.22);
    cv.each(ox - rg - 1.0, oy - rg - 1.0, ox + rg + 1.0, oy + rg + 1.0, |p, x, y| {
        let (dx, dy) = (x - ox, y - oy);
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > ro - 0.5 {
            let a = ga * (1.0 - smoothstep(ro, rg, dist));
            over(p, accent, a);
        }
        let cov = (0.5 - (dist - ro)).clamp(0.0, 1.0);
        if cov > 0.0 {
            let tt = ((dx + dy) / (2.8 * ro) + 0.5).clamp(0.0, 1.0);
            over(p, mix(light, dark, tt), cov);
        }
    });
    let white = [1.0, 1.0, 1.0];
    match glyph {
        Glyph::Core => {
            let rc = ((3.0 + 3.2 * level) + 0.35 * (t * 3.1).sin()) * s;
            cv.each(ox - rc - 1.0, oy - rc - 1.0, ox + rc + 1.0, oy + rc + 1.0, |p, x, y| {
                let d = ((x - ox).powi(2) + (y - oy).powi(2)).sqrt() - rc;
                over(p, white, (0.5 - d).clamp(0.0, 1.0) * 0.95 * vis_core);
            });
        }
        Glyph::Tick => {
            // the short stroke is a third of the way
            let (short, long) = ((drawn * 3.0).min(1.0), ((drawn * 3.0 - 1.0) / 2.0).clamp(0.0, 1.0));
            if short <= 0.0 {
                return;
            }
            let (from, corner, to) = ((-4.6 * s, 0.2 * s), (-1.4 * s, 3.4 * s), (4.8 * s, -3.4 * s));
            let part = |a: (f32, f32), b: (f32, f32), t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
            let knee = part(from, corner, short);
            let pts = [from, knee, if long > 0.0 { part(corner, to, long) } else { part(from, corner, short * 0.98) }];
            let rad = 1.15 * s;
            cv.each(ox - 7.0 * s, oy - 6.0 * s, ox + 7.0 * s, oy + 6.0 * s, |p, x, y| {
                let (dx, dy) = (x - ox, y - oy);
                let d = sd_segment(dx, dy, pts[0].0, pts[0].1, pts[1].0, pts[1].1)
                    .min(sd_segment(dx, dy, pts[1].0, pts[1].1, pts[2].0, pts[2].1))
                    - rad;
                over(p, white, (0.5 - d).clamp(0.0, 1.0) * 0.97);
            });
        }
        Glyph::Bang => {
            let rad = 1.2 * s;
            cv.each(ox - 4.0 * s, oy - 7.0 * s, ox + 4.0 * s, oy + 7.0 * s, |p, x, y| {
                let (dx, dy) = (x - ox, y - oy);
                let bar = sd_segment(dx, dy, 0.0, -4.8 * s, 0.0, 0.9 * s) - rad;
                let dot = (dx * dx + (dy - 4.2 * s).powi(2)).sqrt() - 1.45 * s;
                over(p, white, (0.5 - bar.min(dot)).clamp(0.0, 1.0) * 0.97);
            });
        }
    }
}

// The voice wave: the "iOS 9" curves of SiriWave (https://github.com/kopiro/siriwave), MIT License,
// Copyright (c) 2020 Flavio Maria De Stefano (see THIRD_PARTY_NOTICES.md), ported to Rust and drawn pixel by
// pixel. Three colours overlap and add up to white. Each colour is a few bumps with random places, widths and
// speeds that grow, pulse and fade, so the wave never repeats. Here each colour also follows its own part of
// the voice: the low, the middle and the high sounds.

#[derive(Clone, Copy, Default)]
struct Bump {
    amp: f32,
    goal: f32,
    offset: f32,
    inv_width: f32,
    speed: f32,
    phase: f32,
    verse: f32,
}

#[derive(Clone, Copy, Default)]
struct Curve {
    bumps: [Bump; 5],
    n: usize,
    age: f32,
    life: f32,
}

struct Wave {
    curves: [Curve; 3],
    seed: u32,
}

/// 1 in the middle, falling to 0 on both sides
fn wave_fade(x: f32) -> f32 {
    let a = 4.0 / (4.0 + x * x);
    let b = a * a;
    b * b
}

impl Wave {
    fn new(seed: u32) -> Self {
        let mut w = Wave { curves: [Curve::default(); 3], seed: seed | 1 };
        for c in 0..3 {
            w.spawn(c);
            // already grown, and each at another point of its life
            let life = w.curves[c].life;
            w.curves[c].age = life * w.random(0.0, 0.7);
            for b in w.curves[c].bumps.iter_mut() {
                b.amp = b.goal;
            }
        }
        w
    }

    fn random(&mut self, lo: f32, hi: f32) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        lo + (hi - lo) * (self.seed as f32 / u32::MAX as f32)
    }

    fn spawn(&mut self, c: usize) {
        let mut curve = Curve { n: (self.random(2.0, 5.99) as usize).min(5), life: self.random(0.5, 2.0), ..Curve::default() };
        for b in curve.bumps.iter_mut() {
            *b = Bump {
                amp: 0.0,
                goal: self.random(0.3, 1.0),
                offset: self.random(-3.0, 3.0),
                inv_width: 1.0 / self.random(1.0, 3.0),
                speed: self.random(0.5, 1.0),
                phase: self.random(0.0, std::f32::consts::TAU),
                verse: self.random(-1.0, 1.0),
            };
        }
        self.curves[c] = curve;
    }

    /// Moves the wave on by `dt` seconds; a louder voice moves it faster.
    fn step(&mut self, dt: f32, level: f32) {
        for c in 0..3 {
            let curve = &mut self.curves[c];
            curve.age += dt;
            let fading = curve.age > curve.life;
            let mut left = 0.0f32;
            for b in curve.bumps[..curve.n].iter_mut() {
                b.amp = if fading { (b.amp - 1.2 * dt).max(0.0) } else { (b.amp + 1.8 * dt).min(b.goal) };
                b.phase = (b.phase + (5.0 + 7.0 * level) * b.speed * dt) % std::f32::consts::TAU;
                left = left.max(b.amp);
            }
            if fading && left <= 0.0 {
                self.spawn(c);
            }
        }
    }

    /// Height of colour `c` at `u` (-1 = left end, 1 = right end): 0 to about 1.
    fn height(&self, c: usize, u: f32) -> f32 {
        let curve = &self.curves[c];
        let i = u * 25.0;
        let mut y = 0.0;
        for (k, b) in curve.bumps[..curve.n].iter().enumerate() {
            let place = 4.0 * (2.0 * k as f32 / (curve.n - 1) as f32 - 1.0) + b.offset;
            let x = i * b.inv_width - place;
            y += (b.amp * (b.verse * x - b.phase).sin() * wave_fade(x)).abs();
        }
        y / curve.n as f32 * wave_fade(u * 2.0)
    }
}

/// The three colours of the wave: blue, teal and violet while listening, warmer ones for the other states.
fn wave_colours(accent: [f32; 3]) -> [[f32; 3]; 3] {
    if accent == WARN {
        [[1.00, 0.50, 0.08], [1.00, 0.78, 0.22], [0.98, 0.26, 0.42]]
    } else if accent == VOICE {
        [[0.42, 0.34, 1.00], [0.90, 0.30, 0.84], [0.20, 0.62, 1.00]]
    } else if accent == LIVE {
        [[1.00, 0.24, 0.42], [1.00, 0.56, 0.24], [0.72, 0.30, 1.00]]
    } else {
        [[0.10, 0.42, 1.00], [0.10, 0.90, 0.82], [0.66, 0.28, 1.00]]
    }
}

/// Draws the wave around the pill's middle line, `width` wide from `x0` (physical pixels), each colour as high
/// as its band of the voice.
fn draw_wave(cv: &mut Canvas, g: Geo, x0: f32, width: f32, accent: [f32; 3], wave: &Wave, bands: Bands) {
    let s = g.s;
    let rw = width * s;
    let half = (g.hh - 4.0 * s).min(17.0 * s);
    let colours = wave_colours(accent);
    let all = (bands[0] + bands[1] + bands[2]) / 3.0;
    // each colour moves mostly with its own band, a little with the whole voice; silence leaves a ripple
    let lift: [f32; 3] = std::array::from_fn(|c| 0.05 + 0.95 * (0.7 * bands[c] + 0.3 * all).clamp(0.0, 1.0));
    let first = x0.floor().max(0.0) as i32;
    let last = ((x0 + rw).ceil() as i32).min(cv.w);
    for x in first..last {
        let u = ((x as f32 + 0.5 - x0) / rw) * 2.0 - 1.0;
        if u.abs() >= 1.0 {
            continue;
        }
        let h: [f32; 3] = std::array::from_fn(|c| half * (1.0 - (-7.5 * wave.height(c, u) * lift[c]).exp()));
        // the thin line the wave rises from, fading towards both ends
        let line = 0.34 * (1.0 - u * u).powi(2);
        let top = h[0].max(h[1]).max(h[2]).max(0.6 * s) + 1.0;
        let ya = ((g.cy - top).floor() as i32).max(0);
        let yb = ((g.cy + top).ceil() as i32).min(cv.h);
        for y in ya..yb {
            let fy = y as f32 + 0.5;
            let d = (fy - g.cy).abs();
            let clip = g.inside(x as f32 + 0.5, fy);
            if clip <= 0.0 {
                continue;
            }
            let mut col = [line * (0.5 * s + 0.5 - d).clamp(0.0, 1.0); 3];
            for c in 0..3 {
                let cov = (h[c] - d + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    // a little brighter towards the edge, so the three shapes stay readable where they overlap
                    let a = cov * (0.52 + 0.30 * (d / h[c].max(0.5)).min(1.0));
                    for k in 0..3 {
                        col[k] += colours[c][k] * a;
                    }
                }
            }
            add(&mut cv.px[(y * cv.w + x) as usize], col, clip);
        }
    }
}

/// A ring with a fading tail, turning once every 0.9 s.
fn draw_spinner(cv: &mut Canvas, g: Geo, cx: f32, t: f32) {
    let s = g.s;
    let r = 7.5 * s;
    let th = 2.2 * s;
    let head = (t / 0.9) * std::f32::consts::TAU;
    let span = 1.45 * std::f32::consts::PI;
    cv.each(cx - r - th, g.cy - r - th, cx + r + th, g.cy + r + th, |p, x, y| {
        let (dx, dy) = (x - cx, y - g.cy);
        let ring = ((dx * dx + dy * dy).sqrt() - r).abs() - th / 2.0;
        let cov = (0.5 - ring).clamp(0.0, 1.0);
        if cov <= 0.0 {
            return;
        }
        let ang = dy.atan2(dx);
        let rel = (head - ang).rem_euclid(std::f32::consts::TAU);
        let tail = if rel < span { (1.0 - rel / span).powf(1.6) } else { 0.0 };
        let a = (0.13 + 0.82 * tail) * cov * g.inside(x, y);
        over(p, [1.0, 1.0, 1.0], a);
    });
}

// ---------------------------------------------------------------- the window

pub(crate) struct TextMask {
    pub w: i32,
    pub h: i32,
    /// Coverage per pixel, 0 to 255
    pub mask: Vec<u8>,
    lines: usize,
}

impl TextMask {
    fn empty() -> Self {
        TextMask { w: 0, h: 0, mask: Vec::new(), lines: 1 }
    }
}

/// The coverage of `lines` in `font`, `line_px` apart, each moved down by `text_dy`.
pub(crate) unsafe fn draw_text(font: HFONT, lines: &[String], line_px: i32, text_dy: i32) -> TextMask {
    let mut out = TextMask::empty();
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    let old_font = SelectObject(dc, font as _);
    let measure = |s: &str| -> i32 {
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
        sz.cx
    };
    let tw = lines.iter().map(|l| measure(l)).max().unwrap_or(0) + 2;
    let th = line_px * lines.len().max(1) as i32;
    if tw > 2 {
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = new_dib(dc, tw, th, &mut bits);
        if !bmp.is_null() && !bits.is_null() {
            let old_bmp = SelectObject(dc, bmp as _);
            SetBkMode(dc, 1); // TRANSPARENT
            SetTextColor(dc, 0x00FF_FFFF);
            for (i, l) in lines.iter().enumerate() {
                let w: Vec<u16> = l.encode_utf16().collect();
                TextOutW(dc, 0, i as i32 * line_px + text_dy, w.as_ptr(), w.len() as i32);
            }
            GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u8, (tw * th * 4) as usize);
            out = TextMask {
                w: tw,
                h: th,
                mask: px.chunks_exact(4).map(|p| p[0].max(p[1]).max(p[2])).collect(),
                lines: lines.len(),
            };
            SelectObject(dc, old_bmp);
            DeleteObject(bmp as _);
        }
    }
    SelectObject(dc, old_font);
    DeleteDC(dc);
    out
}

/// A 32-bit picture (premultiplied BGRA, top row first) that GDI and this code both draw into.
pub(crate) unsafe fn new_dib(dc: HDC, w: i32, h: i32, bits: &mut *mut core::ffi::c_void) -> HBITMAP {
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB as _,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    CreateDIBSection(dc, &info, DIB_RGB_COLORS, bits, std::ptr::null_mut(), 0)
}

/// Where the pill is, for the small one that hangs under it.
#[derive(Clone, Copy, Default)]
struct Above {
    there: bool,
    anchor: (i32, i32),
    scale: f32,
    h: f32,
}

struct Pill {
    hwnd: HWND,
    /// The second pill: it has a state of its own and hangs under the first
    small: bool,
    /// How far it is moved down now to make room for the pill above
    below: f32,
    timer: bool,
    shown: bool,
    scale: f32,
    anchor: (i32, i32),
    font: HFONT,
    line_px: i32,
    text_dy: i32,
    seq: u64,
    content: Mode,
    want: bool,
    look: Look,
    text: TextMask,
    text_dirty: bool,
    text_id: u64,
    text_alpha: f32,
    /// How many letters (spaces not counted) the text has up to the end of each line
    line_ends: Vec<usize>,
    /// When this text came into the pill
    text_at: Instant,
    /// How far the text is scrolled down, in pixels
    scroll: f32,
    vis: f32,
    w: f32,
    h: f32,
    last: Instant,
    born: Instant,
    level: f32,
    bands: Bands,
    wave: Wave,
    /// The swell with which the wave opens (1 at first, gone after half a second)
    swell: f32,
    /// Milliseconds between frames now: fewer frames while nothing moves
    pace: u32,
    voice: Option<Voice>,
    cache: Vec<u32>,
    cache_key: (i32, i32, i32, i32, u64, i32, i32),
    frame_buf: Vec<u32>,
    mem_dc: HDC,
    dib: HBITMAP,
    bits: *mut u32,
    cap: (i32, i32),
}

thread_local! {
    static PILL: RefCell<Option<Pill>> = const { RefCell::new(None) };
    static SMALL: RefCell<Option<Pill>> = const { RefCell::new(None) };
    static ABOVE: Cell<Above> = const { Cell::new(Above { there: false, anchor: (0, 0), scale: 0.0, h: 0.0 }) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn run() {
    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let hinst = GetModuleHandleW(std::ptr::null());
    let class = wide("MimirPill");
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinst;
    wc.lpszClassName = class.as_ptr();
    RegisterClassExW(&wc);
    for (small, window) in [(false, &PILL_HWND), (true, &SMALL_HWND)] {
        let hwnd = make_window(&class, hinst);
        if hwnd.is_null() {
            if small {
                continue;
            }
            return;
        }
        let which = if small { &SMALL } else { &PILL };
        which.with(|p| *p.borrow_mut() = Some(Pill { small, ..Pill::new(hwnd) }));
        window.store(hwnd as isize, Ordering::Release);
        // a state set before the window existed
        PostMessageW(hwnd, WM_PILL_WAKE, 0, 0);
    }
    let mut msg: MSG = std::mem::zeroed();
    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe fn make_window(class: &[u16], hinst: HINSTANCE) -> HWND {
    let title = wide("Mimir");
    CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        class.as_ptr(),
        title.as_ptr(),
        WS_POPUP,
        0,
        0,
        1,
        1,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        hinst,
        std::ptr::null(),
    )
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let which = if hwnd as isize == SMALL_HWND.load(Ordering::Acquire) { &SMALL } else { &PILL };
    match msg {
        WM_PILL_WAKE | WM_TIMER => {
            which.with(|p| {
                if let Ok(mut b) = p.try_borrow_mut() {
                    if let Some(pill) = b.as_mut() {
                        pill.frame();
                    }
                }
            });
            0
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            which.with(|p| {
                if let Ok(mut b) = p.try_borrow_mut() {
                    if let Some(pill) = b.as_mut() {
                        if pill.shown {
                            pill.place();
                        }
                    }
                }
            });
            0
        }
        // never take the focus, even if clicked
        WM_MOUSEACTIVATE => 3, // MA_NOACTIVATE
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl Pill {
    fn new(hwnd: HWND) -> Self {
        let now = Instant::now();
        Pill {
            hwnd,
            small: false,
            below: 0.0,
            timer: false,
            shown: false,
            scale: 0.0,
            anchor: (0, 0),
            font: std::ptr::null_mut(),
            line_px: 19,
            text_dy: 0,
            seq: u64::MAX,
            content: Mode::Hidden,
            want: false,
            look: look(&Mode::Hidden),
            text: TextMask::empty(),
            text_dirty: true,
            text_id: 0,
            text_alpha: 1.0,
            line_ends: Vec::new(),
            text_at: now,
            scroll: 0.0,
            vis: 0.0,
            w: 0.0,
            h: 0.0,
            last: now,
            born: now,
            level: 0.0,
            bands: [0.0; 3],
            wave: Wave::new(0x5EED_1234),
            swell: 0.0,
            pace: 0,
            voice: None,
            cache: Vec::new(),
            cache_key: (0, 0, 0, 0, 0, 0, 0),
            frame_buf: Vec::new(),
            mem_dc: std::ptr::null_mut(),
            dib: std::ptr::null_mut(),
            bits: std::ptr::null_mut(),
            cap: (0, 0),
        }
    }

    /// The monitor of the window in front: the pill sits centred at the top of its work area.
    unsafe fn place(&mut self) {
        let above = ABOVE.get();
        if self.small && above.there {
            self.anchor = above.anchor;
            if (above.scale - self.scale).abs() > 0.01 || self.font.is_null() {
                self.set_scale(above.scale);
            }
            return;
        }
        let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) != 0 {
            dx = 96;
        }
        let scale = (dx as f32 / 96.0).clamp(1.0, 4.0);
        let wa = mi.rcWork;
        self.anchor = ((wa.left + wa.right) / 2, wa.top + (TOP_GAP * scale).round() as i32);
        if (scale - self.scale).abs() > 0.01 || self.font.is_null() {
            self.set_scale(scale);
        }
    }

    unsafe fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        if !self.font.is_null() {
            DeleteObject(self.font as _);
        }
        self.font = make_font(scale);
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let old = SelectObject(dc, self.font as _);
        let mut tm: TEXTMETRICW = std::mem::zeroed();
        GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        DeleteDC(dc);
        self.line_px = (LINE * scale).round() as i32;
        self.text_dy = ((self.line_px - tm.tmHeight) / 2).max(0);
        self.text_dirty = true;
        let m = 2.0 * MARGIN * scale;
        let cw = (MAX_W * scale + m).ceil() as i32 + 4;
        let ch = ((H1 + LINE * (ROWS - 1) as f32) * scale + m).ceil() as i32 + 4;
        self.ensure_dib(cw, ch);
    }

    unsafe fn ensure_dib(&mut self, w: i32, h: i32) {
        if self.mem_dc.is_null() {
            self.mem_dc = CreateCompatibleDC(std::ptr::null_mut());
        }
        if !self.dib.is_null() {
            if self.cap.0 >= w && self.cap.1 >= h {
                return;
            }
            DeleteObject(self.dib as _);
            self.dib = std::ptr::null_mut();
        }
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = new_dib(self.mem_dc, w, h, &mut bits);
        if dib.is_null() || bits.is_null() {
            self.cap = (0, 0);
            return;
        }
        SelectObject(self.mem_dc, dib as _);
        self.dib = dib;
        self.bits = bits as *mut u32;
        self.cap = (w, h);
    }

    unsafe fn make_text(&mut self, text: &str) -> TextMask {
        self.line_ends.clear();
        if text.is_empty() || self.font.is_null() {
            return TextMask::empty();
        }
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let old_font = SelectObject(dc, self.font as _);
        let measure = |s: &str| -> i32 {
            let w: Vec<u16> = s.encode_utf16().collect();
            let mut sz = SIZE { cx: 0, cy: 0 };
            GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
            sz.cx
        };
        let max_w = (TEXT_MAX * self.scale) as i32;
        let lines = wrap(text, max_w, MAX_LINES, &measure);
        SelectObject(dc, old_font);
        DeleteDC(dc);
        let mut end = 0;
        for l in &lines {
            end += letters(l);
            self.line_ends.push(end);
        }
        draw_text(self.font, &lines, self.line_px, self.text_dy)
    }

    /// The line at the top of the pill: the one the voice is at, or the next one every `READ` seconds for a text
    /// that is only shown. The last lines stay.
    fn top_line(&self, now: Instant) -> usize {
        let last = self.line_ends.len().saturating_sub(ROWS);
        if last == 0 {
            return 0;
        }
        let line = match (&self.voice, &self.content) {
            (Some(v), Mode::Speaking(_)) => {
                let at = v.letter(now);
                self.line_ends.iter().take_while(|&&end| end <= at).count()
            }
            _ => (now.duration_since(self.text_at).as_secs_f32() / READ) as usize,
        };
        line.min(last)
    }

    /// The size the pill is heading to, physical pixels.
    fn target_size(&self) -> (f32, f32) {
        let s = self.scale;
        let right_w = match self.look.right {
            Right::None => 0.0,
            Right::Wave(w) => w,
            Right::Spinner => 20.0,
        };
        let text_w = self.text.w as f32 / s;
        let mut w = PAD_L + ORB + GAP + text_w + PAD_R;
        if right_w > 0.0 {
            w += GAP + right_w;
        }
        let h = H1 + LINE * (self.text.lines.clamp(1, ROWS) - 1) as f32;
        (w.max(if self.small { 0.0 } else { MIN_W }).min(MAX_W) * s, h * s)
    }

    /// How far down the small pill has to be: under the pill above, or at the top when there is none.
    fn room_above(&self) -> f32 {
        let above = ABOVE.get();
        if self.small && above.there && above.anchor == self.anchor { above.h + BELOW * self.scale } else { 0.0 }
    }

    /// How much of the tick is drawn: in the small pill it is written while the pill comes down.
    fn tick(&self, now: Instant) -> f32 {
        if self.small { smoothstep(0.22, 0.62, now.duration_since(self.text_at).as_secs_f32()) } else { 1.0 }
    }

    unsafe fn frame(&mut self) {
        let now = Instant::now();
        // the small pill's first frame is the start of its way down
        let dt = if self.small && !self.shown { 0.0 } else { now.duration_since(self.last).as_secs_f32().min(0.1) };
        self.last = now;

        // the newest state, with time limits applied
        let (seq, mode, voice) = {
            let mut s = if self.small { small_state() } else { state() }.lock().unwrap();
            if let Some(limit) = time_limit(&s.mode, s.since, s.expires) {
                if now >= limit {
                    let base = s.base.clone();
                    s.voice = None;
                    set_locked(&mut s, base);
                }
            }
            let voice = if s.seq != self.seq { s.voice.clone() } else { None };
            (s.seq, s.mode.clone(), voice)
        };
        if seq != self.seq {
            self.seq = seq;
            if matches!(mode, Mode::Speaking(_)) {
                self.voice = voice;
            }
            if mode != Mode::Hidden {
                if !self.shown {
                    self.place();
                }
                let lk = look(&mode);
                let was_listening = matches!(self.look.level, Level::Mic) && self.shown;
                if lk.text != self.look.text || lk.dim != self.look.dim || self.text_dirty {
                    self.text = self.make_text(&lk.text);
                    self.text_dirty = false;
                    self.text_id += 1;
                    self.text_alpha = if self.shown { 0.0 } else { 1.0 };
                    self.text_at = now;
                    self.scroll = 0.0;
                }
                if !self.shown {
                    self.text_at = now;
                    self.scroll = 0.0;
                }
                if lk.level != Level::Calm && !(was_listening && lk.level == Level::Mic) {
                    self.bands = [0.0; 3];
                    self.level = 0.0;
                    // it opens with a swell: "heard you, go on"
                    self.swell = if lk.level == Level::Mic { 1.0 } else { 0.0 };
                }
                self.look = lk;
                self.content = mode.clone();
            }
            self.want = mode != Mode::Hidden;
        }
        if self.cap.0 == 0 {
            return;
        }

        let (tw, th) = self.target_size();
        let room = self.room_above();
        if self.want && !self.shown {
            self.vis = 0.0;
            self.w = if self.small { tw } else { tw * 0.82 };
            self.h = th;
            self.below = room;
        }
        let k = |tau: f32| 1.0 - (-dt / tau).exp();
        let target_vis = if self.want { 1.0 } else { 0.0 };
        if self.small {
            self.vis = glide(self.vis, self.want, dt);
        } else {
            self.vis += (target_vis - self.vis) * k(if self.want { 0.055 } else { 0.07 });
        }
        self.below += (room - self.below) * k(0.09);
        if (room - self.below).abs() < 0.3 {
            self.below = room;
        }
        if (target_vis - self.vis).abs() < 0.004 {
            self.vis = target_vis;
        }
        self.w += (tw - self.w) * k(0.07);
        if (tw - self.w).abs() < 0.3 {
            self.w = tw;
        }
        self.h += (th - self.h) * k(0.07);
        if (th - self.h).abs() < 0.3 {
            self.h = th;
        }
        self.text_alpha += (1.0 - self.text_alpha) * k(0.05);
        if self.text_alpha > 0.99 {
            self.text_alpha = 1.0;
        }
        let scroll_to = (self.top_line(now) as i32 * self.line_px) as f32;
        self.scroll += (scroll_to - self.scroll) * k(0.11);
        if (scroll_to - self.scroll).abs() < 0.5 {
            self.scroll = scroll_to;
        }
        let target: Bands = match self.look.level {
            Level::Mic => {
                let (chunk, at) = *MIC.lock().unwrap_or_else(|e| e.into_inner());
                match at.map(|t| now.duration_since(t).as_millis()) {
                    Some(ms) if ms < 300 => chunk[(ms as usize / 20).min(3)],
                    _ => [0.0; 3],
                }
            }
            Level::Voice => match &self.voice {
                Some(v) => v.env.get((now.duration_since(v.at).as_millis() / 20) as usize).copied().unwrap_or([0.0; 3]),
                None => [0.0; 3],
            },
            Level::Calm => [0.0; 3],
        };
        self.swell *= (-dt / 0.20).exp();
        for c in 0..3 {
            let to = target[c].max(self.swell * [0.62, 0.55, 0.48][c]);
            self.bands[c] += (to - self.bands[c]) * k(if to > self.bands[c] { 0.028 } else { 0.13 });
        }
        self.level = self.bands[0].max(self.bands[1]).max(self.bands[2]);
        self.wave.step(dt, self.level);
        if !self.small {
            ABOVE.set(Above { there: self.want, anchor: self.anchor, scale: self.scale, h: self.h });
        }

        if !self.want && self.vis <= 0.0 {
            ShowWindow(self.hwnd, SW_HIDE);
            self.shown = false;
            if self.timer {
                KillTimer(self.hwnd, 1);
                self.timer = false;
            }
            return;
        }
        // every 15 ms while something moves, every 33 ms while it only ripples
        let moving = self.level > 0.03
            || self.vis != target_vis
            || self.w != tw
            || self.h != th
            || self.text_alpha < 1.0
            || self.scroll != scroll_to
            || self.below != room
            || self.tick(now) < 1.0
            || matches!(self.look.right, Right::Spinner);
        let pace = if moving { 15 } else { 33 };
        if !self.timer || pace != self.pace {
            SetTimer(self.hwnd, 1, pace, None);
            self.timer = true;
            self.pace = pace;
        }
        self.draw(now);
    }

    unsafe fn draw(&mut self, now: Instant) {
        let s = self.scale;
        let m = (MARGIN * s).round() as i32;
        let ww = (self.w.ceil() as i32 + 2 * m).min(self.cap.0);
        let wh = (self.h.ceil() as i32 + 2 * m).min(self.cap.1);
        if ww <= 0 || wh <= 0 {
            return;
        }
        let g = Geo {
            cx: ww as f32 / 2.0,
            cy: m as f32 + self.h / 2.0,
            hw: self.w / 2.0,
            hh: self.h / 2.0,
            r: (RADIUS * s).min(self.h / 2.0),
            s,
        };
        let n = (ww * wh) as usize;
        let scroll = self.scroll.round() as i32;
        let key = (ww, wh, (self.w * 4.0) as i32, (self.h * 4.0) as i32, self.text_id, (self.text_alpha * 48.0) as i32, scroll);
        if key != self.cache_key || self.cache.len() != n {
            self.cache_key = key;
            self.cache.clear();
            self.cache.resize(n, 0);
            let (col, a) = if self.look.dim { (TEXT2, 0.86) } else { ([1.0, 1.0, 1.0], 0.97) };
            let mut cv = Canvas { px: &mut self.cache, w: ww, h: wh };
            draw_static(&mut cv, g, &self.text, col, a * self.text_alpha, self.scroll);
        }
        self.frame_buf.clear();
        self.frame_buf.extend_from_slice(&self.cache);
        let (t, tick) = (now.duration_since(self.born).as_secs_f32(), self.tick(now));
        {
            let mut cv = Canvas { px: &mut self.frame_buf, w: ww, h: wh };
            let lvl = self.level;
            let core = if self.look.level == Level::Calm { 0.8 } else { 1.0 };
            draw_orb(&mut cv, g, self.look.accent, self.look.glyph, lvl, t, core, tick);
            let right_x = g.left() + 2.0 * g.hw - PAD_R * s;
            match self.look.right {
                Right::None => {}
                Right::Wave(w) => draw_wave(&mut cv, g, right_x - w * s, w, self.look.accent, &self.wave, self.bands),
                Right::Spinner => draw_spinner(&mut cv, g, right_x - 10.0 * s, t),
            }
        }
        // into the window's bitmap, row by row (the bitmap is as wide as the widest pill)
        let stride = self.cap.0 as usize;
        for y in 0..wh as usize {
            let src = &self.frame_buf[y * ww as usize..(y + 1) * ww as usize];
            let dst = std::slice::from_raw_parts_mut(self.bits.add(y * stride), ww as usize);
            dst.copy_from_slice(src);
        }
        GdiFlush();
        // the small pill comes all the way: from above the edge of the screen, or from behind the pill above
        let way = if self.small { self.h } else { 7.0 * s };
        let slide = (self.below - way * (1.0 - self.vis)).round() as i32;
        let pt_dst = POINT { x: self.anchor.0 - ww / 2, y: self.anchor.1 - m + slide };
        let size = SIZE { cx: ww, cy: wh };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: 0,    // AC_SRC_OVER
            BlendFlags: 0,
            SourceConstantAlpha: (self.vis.clamp(0.0, 1.0) * 255.0).round() as u8,
            AlphaFormat: 1, // AC_SRC_ALPHA
        };
        let screen = GetDC(std::ptr::null_mut());
        UpdateLayeredWindow(self.hwnd, screen, &pt_dst, &size, self.mem_dc, &pt_src, 0, &blend, ULW_ALPHA);
        ReleaseDC(std::ptr::null_mut(), screen);
        if !self.shown {
            self.shown = true;
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let behind = if self.small && ABOVE.get().there { PILL_HWND.load(Ordering::Acquire) as HWND } else { HWND_TOPMOST };
            SetWindowPos(self.hwnd, behind, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// The next step of the small pill's way, 0 (gone) to 1 (there): it slows down as it arrives and speeds up as it leaves.
fn glide(at: f32, comes: bool, dt: f32) -> f32 {
    if comes {
        1.0 - (1.0 - ((1.0 - (1.0 - at).max(0.0).cbrt()) + dt / COMES_IN).min(1.0)).powi(3)
    } else {
        (at.max(0.0).cbrt() - dt / GOES_IN).max(0.0).powi(3)
    }
}

unsafe fn make_font(scale: f32) -> HFONT {
    font_of(-((14.0 * scale).round() as i32))
}

/// The pill's typeface; `px` below zero is the height of the letters.
pub(crate) unsafe fn font_of(px: i32) -> HFONT {
    for face in ["Segoe UI Variable Text", "Segoe UI"] {
        let name = wide(face);
        // weight 600, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY (grayscale, so
        // the coverage works on any background), VARIABLE_PITCH | FF_SWISS
        let f = CreateFontW(px, 0, 0, 0, 600, 0, 0, 0, 1, 4, 0, 4, 2 | 0x20, name.as_ptr());
        if f.is_null() {
            continue;
        }
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let old = SelectObject(dc, f as _);
        let mut got = [0u16; 64];
        let n = GetTextFaceW(dc, got.len() as i32, got.as_mut_ptr());
        SelectObject(dc, old);
        DeleteDC(dc);
        let got = String::from_utf16_lossy(&got[..n.max(0) as usize]);
        if got.trim_end_matches('\0').eq_ignore_ascii_case(face) || face == "Segoe UI" {
            return f;
        }
        DeleteObject(f as _);
    }
    std::ptr::null_mut()
}

/// A pill without a window, its text laid out.
#[cfg(test)]
unsafe fn unshown(mode: &Mode, scale: f32) -> Pill {
    let mut p = Pill { shown: true, content: mode.clone(), want: true, look: look(mode), vis: 1.0, ..Pill::new(std::ptr::null_mut()) };
    p.set_scale(scale);
    p.text = p.make_text(&p.look.text.clone());
    p
}

/// Draws one frame of a state off screen (no window), for checking the look: the wave after `t` seconds, the text
/// `scroll` lines down.
#[cfg(test)]
fn render_preview(mode: &Mode, scale: f32, bands: Bands, t: f32, scroll: f32) -> (i32, i32, Vec<u32>) {
    unsafe {
        let mut p = unshown(mode, scale);
        p.bands = bands;
        p.level = bands[0].max(bands[1]).max(bands[2]);
        for _ in 0..(t / 0.015) as usize {
            p.wave.step(0.015, p.level);
        }
        let (w, h) = p.target_size();
        p.w = w;
        p.h = h;
        let s = p.scale;
        let m = (MARGIN * s).round() as i32;
        let ww = p.w.ceil() as i32 + 2 * m;
        let wh = p.h.ceil() as i32 + 2 * m;
        let g = Geo { cx: ww as f32 / 2.0, cy: m as f32 + p.h / 2.0, hw: p.w / 2.0, hh: p.h / 2.0, r: (RADIUS * s).min(p.h / 2.0), s };
        let mut buf = vec![0u32; (ww * wh) as usize];
        let (col, a) = if p.look.dim { (TEXT2, 0.86) } else { ([1.0, 1.0, 1.0], 0.97) };
        {
            let mut cv = Canvas { px: &mut buf, w: ww, h: wh };
            draw_static(&mut cv, g, &p.text, col, a, scroll * p.line_px as f32);
            draw_orb(&mut cv, g, p.look.accent, p.look.glyph, p.level, 0.4, 1.0, 1.0);
            let right_x = g.left() + 2.0 * g.hw - PAD_R * s;
            match p.look.right {
                Right::None => {}
                Right::Wave(w) => draw_wave(&mut cv, g, right_x - w * s, w, p.look.accent, &p.wave, p.bands),
                Right::Spinner => draw_spinner(&mut cv, g, right_x - 10.0 * s, 0.3),
            }
        }
        if !p.font.is_null() {
            DeleteObject(p.font as _);
        }
        if !p.dib.is_null() {
            DeleteObject(p.dib as _);
        }
        if !p.mem_dc.is_null() {
            DeleteDC(p.mem_dc);
        }
        (ww, wh, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_measure(s: &str) -> i32 {
        s.chars().count() as i32 * 10
    }

    #[test]
    fn the_pill_shows_only_the_question() {
        assert_eq!(last_question("Done, lad. Anything else?"), "Anything else?");
        assert_eq!(last_question("Set it to 3.5?"), "Set it to 3.5?");
        assert_eq!(last_question("Copy “a.pdf” and 2 more?"), "Copy “a.pdf” and 2 more?");
        assert_eq!(last_question("Opened it."), "Opened it.");
        assert_eq!(last_question("Right! Want me to play it? Or skip?"), "Or skip?");
    }

    #[test]
    fn wraps_to_two_lines_with_an_ellipsis() {
        assert_eq!(wrap("scroll down", 200, 2, &fake_measure), vec!["scroll down"]);
        let l = wrap("one two three four five six seven eight nine ten", 100, 2, &fake_measure);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], "one two");
        assert!(l[1].ends_with('\u{2026}'), "{:?}", l);
        assert!(fake_measure(&l[1]) <= 100);
        // a word wider than a line goes on in the next one, nothing is lost
        assert_eq!(wrap("see supercalifragilistic now", 80, 9, &fake_measure), vec!["see", "supercal", "ifragili", "stic now"]);
        assert!(wrap("", 100, 2, &fake_measure).is_empty());
    }

    const LONG: [&str; 3] = [
        "Cats sleep up to sixteen hours a day because hunting takes short bursts of a lot of energy.",
        "Even a cat that only hunts its food bowl keeps the habit, so it naps after every meal and before the next one.",
        "Mostly, though, they do it to remind you who works for whom in your house.",
    ];

    #[test]
    fn a_long_reply_scrolls_along_with_the_voice() {
        let said = LONG.map(String::from);
        let mut p = unsafe { unshown(&Mode::Speaking(said.join(" ")), 1.0) };
        let n = p.line_ends.len();
        assert!(n >= 4, "{n} lines");
        assert_eq!(*p.line_ends.last().unwrap(), letters(&said.join(" ")), "no letter is lost");
        let (t0, sec) = (Instant::now(), Duration::from_secs(1));
        let mut from = 0;
        let mut seen = vec![0];
        for s in &said {
            // five seconds of sound for each sentence
            p.voice = Some(Voice { env: vec![[0.5; 3]; 250], at: t0, from, to: from + letters(s) });
            for t in 0..5 {
                seen.push(p.top_line(t0 + sec * t));
            }
            from += letters(s);
        }
        assert!(seen.windows(2).all(|w| w[1] == w[0] || w[1] == w[0] + 1), "line by line, never back: {seen:?}");
        assert_eq!(*seen.last().unwrap(), n - ROWS, "ends with the last lines: {seen:?}");
        // Piper gives no sound to go by
        p.voice = Some(Voice { env: Vec::new(), at: t0, from: 0, to: from });
        assert_eq!((p.top_line(t0), p.top_line(t0 + sec * 60)), (0, n - ROWS));
        // a long question that waits for an answer goes on by itself, a short one stands still
        let asks = unsafe { unshown(&Mode::Answer(said.join(" ")), 1.0) };
        assert_eq!((asks.top_line(asks.text_at), asks.top_line(asks.text_at + sec * 2), asks.top_line(asks.text_at + sec * 60)), (0, 1, n - ROWS));
        let short = unsafe { unshown(&Mode::Answer("Say yes to press Send.".into()), 1.0) };
        assert_eq!(short.top_line(short.text_at + sec * 60), 0);
        assert!(time_limit(&Mode::Note(said.join(" ")), t0, None) > time_limit(&Mode::Note("Microphone off".into()), t0, None));
    }

    #[test]
    fn states_follow_the_status_and_run_out() {
        // the state machine only (no window in tests)
        status("listening command");
        assert_eq!(state().lock().unwrap().mode, Mode::Listening);
        heard("scroll down");
        done("scroll down");
        assert_eq!(state().lock().unwrap().mode, Mode::Done("Scroll down".into()));
        // standby does not cut a Done short
        status("listening");
        assert_eq!(state().lock().unwrap().mode, Mode::Done("Scroll down".into()));
        let since = state().lock().unwrap().since;
        assert!(time_limit(&Mode::Done("x".into()), since, None).unwrap() > since);
        // advanced mode: Live is the base
        status("advanced live");
        assert_eq!(state().lock().unwrap().base, Mode::Live);
        speech_started("That would press Send. Say yes to go ahead.");
        status("interactive listening");
        assert_eq!(state().lock().unwrap().mode, Mode::Answer("That would press Send. Say yes to go ahead.".into()));
        status("listening");
        assert_eq!(state().lock().unwrap().mode, Mode::Hidden);
        assert_eq!(sentence_case("press ctrl+t"), "Press ctrl+t");
    }

    /// "3 minutes over" has a pill of its own: what Mimir says at that moment stays where it is.
    #[test]
    fn the_small_pill_comes_and_goes() {
        // the timed switches of other tests use it too
        let _alone = crate::home::tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        time_over("3 minutes over", true);
        {
            let s = small_state().lock().unwrap();
            assert_eq!(s.mode, Mode::Done("3 minutes over".into()));
            assert_eq!(look(&s.mode).glyph, Glyph::Tick);
            let stays = time_limit(&s.mode, s.since, s.expires).unwrap().duration_since(s.since);
            assert!((3500..3800).contains(&stays.as_millis()), "{stays:?}");
            assert_eq!(s.base, Mode::Hidden);
        }
        assert_ne!(state().lock().unwrap().mode, Mode::Done("3 minutes over".into()));
        time_over("3 minutes over, but the tube light didn't go off", false);
        assert_eq!(look(&small_state().lock().unwrap().mode).glyph, Glyph::Bang);
        // its way: down without a jump, there after 0.42 seconds, and up again
        let (mut at, mut steps) = (0.0f32, 0);
        while at < 1.0 {
            let next = glide(at, true, 0.015);
            assert!(next > at && next - at < 0.12, "{at} -> {next}");
            (at, steps) = (next, steps + 1);
        }
        assert!((27..31).contains(&steps), "{steps}");
        while at > 0.0 {
            let next = glide(at, false, 0.015);
            assert!(next < at && at - next < 0.13, "{at} -> {next}");
            (at, steps) = (next, steps + 1);
        }
        assert!((50..57).contains(&steps), "{steps}");
    }

    /// The small pill on this screen, alone and then under the pill (MIMIR_PILL_LIVE=folder, as above): pictures of the
    /// top of the screen while it comes, stays and goes.
    #[test]
    #[ignore]
    fn live_time_over() {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{CAPTUREBLT, SRCCOPY};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
        let dir = std::env::var("MIMIR_PILL_LIVE").unwrap_or_else(|_| ".".into());
        start();
        std::thread::sleep(Duration::from_millis(600));
        let _real = crate::screen::PhysicalPixels::new();
        let small = || unsafe {
            let h = SMALL_HWND.load(Ordering::Acquire) as HWND;
            let mut r: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut r);
            (IsWindowVisible(h) != 0).then_some(r)
        };
        let until = |t: Instant, ms: u64| std::thread::sleep((t + Duration::from_millis(ms)).saturating_duration_since(Instant::now()));
        let mut rest = [0; 2];
        for (n, name) in ["alone", "under"].into_iter().enumerate() {
            if n == 1 {
                speaking(&["Aye, the kettle's a fine invention, lad, but I'm still a voice in a box.".to_string()], 0, &[], 0);
                std::thread::sleep(Duration::from_millis(500));
            }
            let t = Instant::now();
            time_over("3 minutes over", true);
            for ms in [90, 200, 420, 900, 3300, 3700, 3800, 4300] {
                until(t, ms);
                let r = small();
                println!("{name} {ms} ms: {:?}", r.map(|r| (r.left, r.top, r.right, r.bottom)));
                if let Some(r) = r {
                    if ms == 900 {
                        rest[n] = r.top;
                    }
                    let mid = (r.left + r.right) / 2;
                    let shot = crate::screen::capture_rect_rop(mid - 330, r.top.max(0) / 200 * 200, 660, 150, 4000, SRCCOPY | CAPTUREBLT).expect("capture");
                    std::fs::write(format!("{dir}/over_{name}_{ms:04}.jpg"), &shot.jpeg).unwrap();
                }
            }
            assert!(small().is_none(), "gone again");
        }
        speech_done();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(rest[1] >= rest[0] + 45, "under the pill, not on it: {rest:?}");
        // he starts to talk while it is there, and stops: it makes room and goes back up
        let t = Instant::now();
        time_over("3 minutes over", true);
        let mut tops = Vec::new();
        for ms in [700, 850, 1500, 1700, 3300] {
            if ms == 850 {
                speaking(&["Aye, lad.".to_string()], 0, &[], 0);
            } else if ms == 1700 {
                speech_done(); // the pill above stays 0.9 seconds more
            }
            until(t, ms);
            tops.push(small().expect("still there").top);
        }
        println!("he talks meanwhile: {tops:?}");
        assert!(tops[0] == rest[0] && tops[2] >= rest[0] + 45 && tops[4] == rest[0], "{tops:?}");
        std::thread::sleep(Duration::from_millis(900));
        assert!(small().is_none(), "gone again");
    }

    /// What the pill costs while it listens, in percent of one processor core (needs the screen).
    #[test]
    #[ignore]
    fn what_it_costs_while_listening() {
        use std::time::{Duration, Instant};
        // counted in processor cycles: Windows' own process times miss work shorter than 16 ms
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn QueryProcessCycleTime(process: isize, cycles: *mut u64) -> i32;
        }
        let cycles = || {
            let mut c = 0u64;
            unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut c) };
            c as f64
        };
        let (t0, c0) = (Instant::now(), cycles());
        while t0.elapsed() < Duration::from_millis(200) {
            std::hint::spin_loop();
        }
        let per_ms = (cycles() - c0) / t0.elapsed().as_secs_f64() / 1000.0;
        let used = || cycles() / per_ms;
        start();
        std::thread::sleep(Duration::from_millis(600));
        status("listening command");
        let (t0, c0) = (Instant::now(), used());
        for i in 0..100 {
            let v = 0.004 + 0.05 * ((i as f32) * 0.9).sin().abs();
            let chunk: Vec<f32> = (0..1280).map(|n| v * (n as f32 / 16000.0 * 180.0 * std::f32::consts::TAU).sin()).collect();
            mic_chunk(&chunk, 0.0012);
            std::thread::sleep(Duration::from_millis(80));
        }
        let (secs, ms) = (t0.elapsed().as_secs_f64(), used() - c0);
        status("listening");
        println!("{:.0} ms of processor time in {:.1} s: {:.1}% of one core", ms, secs, ms / secs / 10.0);
        std::thread::sleep(Duration::from_millis(700));
        let (t0, c0) = (Instant::now(), used());
        std::thread::sleep(Duration::from_millis(2000));
        println!("standing by: {:.2}% of one core", (used() - c0) / t0.elapsed().as_secs_f64() / 10.0);
        assert!(ms / secs / 10.0 < 12.0);
    }

    /// The real pill on this screen: each state for a moment, a picture of just the pill saved for each
    /// (MIMIR_PILL_LIVE=folder cargo test --release overlay::tests::live_on_screen -- --ignored --nocapture).
    /// Each picture is taken twice: with CAPTUREBLT (layered windows included) and plain, as screen questions
    /// take theirs, to see whether the pill would show up in what the vision model is sent.
    #[test]
    #[ignore]
    fn live_on_screen() {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{CAPTUREBLT, SRCCOPY};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
        let dir = std::env::var("MIMIR_PILL_LIVE").unwrap_or_else(|_| ".".into());
        let sleep = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
        start();
        let t0 = Instant::now();
        while PILL_HWND.load(Ordering::Acquire) == 0 && t0.elapsed() < Duration::from_secs(3) {
            sleep(20);
        }
        let hwnd = PILL_HWND.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
        assert!(!hwnd.is_null(), "the pill window was not made");
        let _real = crate::screen::PhysicalPixels::new();
        let snap = |name: &str| -> (bool, RECT) {
            let mut r: RECT = unsafe { std::mem::zeroed() };
            let visible = unsafe { IsWindowVisible(hwnd) != 0 && GetWindowRect(hwnd, &mut r) != 0 };
            if visible && r.right > r.left {
                let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                for (tag, rop) in [("with", SRCCOPY | CAPTUREBLT), ("plain", SRCCOPY)] {
                    let shot = crate::screen::capture_rect_rop(r.left, r.top, w, h, 4000, rop).expect("capture");
                    std::fs::write(format!("{}/pill_live_{}_{}.jpg", dir, name, tag), &shot.jpeg).unwrap();
                }
            }
            println!("{}: visible={} rect=({}, {}, {}, {})", name, visible, r.left, r.top, r.right, r.bottom);
            (visible, r)
        };
        let talk = |ms: u64| {
            let n = ms / 20;
            for i in 0..n {
                // a buzzy tone that gets louder and softer, 80 ms at a time like the microphone
                if i % 4 == 0 {
                    let v = 0.004 + 0.05 * ((i as f32) * 0.37).sin().abs() * ((i as f32) * 0.11).cos().abs();
                    let chunk: Vec<f32> = (0..1280)
                        .map(|n| {
                            let t = n as f32 / 16000.0 * std::f32::consts::TAU;
                            v * ((t * 180.0).sin() + 0.6 * (t * 1100.0).sin() + 0.3 * (t * 3200.0).sin())
                        })
                        .collect();
                    mic_chunk(&chunk, 0.0012);
                }
                sleep(20);
            }
        };

        status("listening command");
        talk(1200);
        let (v, r1) = snap("1_listening");
        assert!(v, "the pill shows while listening");
        status("thinking");
        heard("scroll down a bit");
        sleep(500);
        snap("2_heard");
        done("Scroll down");
        status("listening");
        sleep(500);
        assert!(snap("3_done").0, "a done tick stays after standby");
        sleep(2200);
        assert!(!snap("4_after_done").0, "and then goes");
        status("listening command");
        talk(500);
        status("thinking");
        heard("is the tube light on");
        sleep(300);
        let text = "Right, lad, the tube light's on. Anything else before I go back to sulking in this box?";
        speech_started(text);
        let pcm: Vec<f32> = (0..24000 * 2)
            .map(|i| (i as f32 * 0.07).sin() * 0.35 * ((i as f32 / 3100.0).sin().abs()))
            .collect();
        speaking(&[text.to_string()], 0, &pcm, 24000);
        sleep(700);
        snap("5_speaking");
        speech_done();
        speech_started("That would press Send in Gmail. Say yes to go ahead.");
        speech_done();
        status("interactive listening");
        talk(900);
        snap("6_answer");
        status("thinking");
        heard("yes");
        sleep(300);
        working("Looking at your screen");
        sleep(500);
        snap("7_working");
        {
            let out = OutOfCapture::new();
            assert!(!out.0.is_empty(), "the pill can be left out of captures");
            snap("7b_working_out_of_capture");
        }
        sleep(100);
        snap("7c_working_back_in_capture");
        status("advanced live");
        talk(900);
        let (v, r8) = snap("8_live");
        assert!(v, "live mode keeps the pill up");
        status("listening");
        sleep(700);
        assert!(!snap("9_standby").0, "standby hides it");
        // the window starts above the screen edge by the shadow margin; the pill body is below the edge
        assert!(r1.top > -40 && r1.top < 60 && r8.top > -40 && r8.top < 60, "at the top of the screen");
    }

    /// A long reply on this screen, with a picture twice a second (MIMIR_PILL_LIVE=folder, as above).
    #[test]
    #[ignore]
    fn live_long_reply() {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{CAPTUREBLT, SRCCOPY};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let dir = std::env::var("MIMIR_PILL_LIVE").unwrap_or_else(|_| ".".into());
        let sleep = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
        start();
        sleep(600);
        let _real = crate::screen::PhysicalPixels::new();
        let said = LONG.map(String::from);
        let mut n = 0;
        for i in 0..said.len() {
            let secs = letters(&said[i]) as f32 / 26.0;
            let pcm: Vec<f32> = (0..(24000.0 * secs) as usize)
                .map(|i| (i as f32 * 0.07).sin() * 0.35 * ((i as f32 / 3100.0).sin().abs()))
                .collect();
            let t = Instant::now();
            speaking(&said, i, &pcm, 24000);
            while t.elapsed().as_secs_f32() < secs {
                sleep(500);
                let mut r: RECT = unsafe { std::mem::zeroed() };
                unsafe { GetWindowRect(PILL_HWND.load(Ordering::Acquire) as HWND, &mut r) };
                let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                let shot = crate::screen::capture_rect_rop(r.left, r.top, w, h, 4000, SRCCOPY | CAPTUREBLT).expect("capture");
                std::fs::write(format!("{dir}/long_{n:02}.jpg"), &shot.jpeg).unwrap();
                n += 1;
            }
        }
        speech_done();
        sleep(1500);
    }

    /// Every state drawn off screen over a light and a dark backdrop, saved as one JPEG
    /// (MIMIR_PILL_PREVIEW=path cargo test --release overlay::tests::preview -- --ignored).
    #[test]
    #[ignore]
    fn preview() {
        let path = std::env::var("MIMIR_PILL_PREVIEW").unwrap_or_else(|_| "pill_preview.jpg".into());
        let scale: f32 = std::env::var("MIMIR_PILL_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1.5);
        let (speechy, soft, quiet) = ([0.95, 0.80, 0.70], [0.45, 0.30, 0.20], [0.0; 3]);
        let states: Vec<(Mode, Bands)> = vec![
            (Mode::Listening, quiet),
            (Mode::Listening, soft),
            (Mode::Listening, speechy),
            (Mode::Listening, speechy),
            (Mode::Heard("scroll down a bit".into()), quiet),
            (Mode::Heard(String::new()), quiet),
            (Mode::Working("Looking at your screen".into()), quiet),
            (Mode::Speaking("Right, lad, the tube light's on. Anything else before I go back to sulking in this box?".into()), speechy),
            (Mode::Answer("That would press the Send button in Gmail. Say yes to go ahead.".into()), speechy),
            (Mode::Done("Scroll down".into()), quiet),
            (Mode::Note("Didn't catch that".into()), quiet),
            (Mode::Live, speechy),
        ];
        let mut frames: Vec<(i32, i32, Vec<u32>)> = states.iter().enumerate().map(|(i, (m, h))| render_preview(m, scale, *h, 1.0 + 0.7 * i as f32, 0.0)).collect();
        // a long reply, scrolled down
        let long = Mode::Speaking(LONG.join(" "));
        frames.extend([0.0, 0.25, 0.5, 1.0, 3.0].map(|lines| render_preview(&long, scale, speechy, 2.0, lines)));
        let cw = frames.iter().map(|f| f.0).max().unwrap() * 2 + 30;
        let ch: i32 = frames.iter().map(|f| f.1 + 6).sum::<i32>() + 10;
        let mut rgb = vec![0u8; (cw * ch * 3) as usize];
        let half = cw / 2;
        for y in 0..ch {
            for x in 0..cw {
                let (r, g, b) = if x < half {
                    let t = y as f32 / ch as f32;
                    ((228.0 - 30.0 * t) as u8, (236.0 - 20.0 * t) as u8, 246u8)
                } else {
                    (30u8, 32u8, 38u8)
                };
                let i = ((y * cw + x) * 3) as usize;
                rgb[i] = r;
                rgb[i + 1] = g;
                rgb[i + 2] = b;
            }
        }
        let mut oy = 6;
        for (w, h, buf) in &frames {
            for side in 0..2 {
                let ox = side * half + (half - w) / 2;
                for y in 0..*h {
                    for x in 0..*w {
                        let p = buf[(y * w + x) as usize];
                        let a = ((p >> 24) & 255) as f32 / 255.0;
                        let i = (((oy + y) * cw + ox + x) * 3) as usize;
                        let comp = |src: u32, dst: u8| ((src & 255) as f32 + dst as f32 * (1.0 - a)).round().min(255.0) as u8;
                        rgb[i] = comp(p >> 16, rgb[i]);
                        rgb[i + 1] = comp(p >> 8, rgb[i + 1]);
                        rgb[i + 2] = comp(p, rgb[i + 2]);
                    }
                }
            }
            oy += h + 6;
        }
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 92)
            .encode(&rgb, cw as u16, ch as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        std::fs::write(&path, out).unwrap();
    }

    #[test]
    fn voice_envelope_is_per_20_ms() {
        let pcm: Vec<f32> = (0..24000).map(|i| if i < 12000 { 0.5 } else { 0.0 }).collect();
        let env = envelope(&pcm, 24000);
        assert_eq!(env.len(), 50);
        assert!(env[20][0] > 0.9 && env[49][0] < 0.05, "{:?} {:?}", env[20], env[49]);
    }
}
