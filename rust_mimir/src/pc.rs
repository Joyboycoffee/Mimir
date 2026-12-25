//! Safe native Windows PC control actions for Mimir: games/apps, sound devices,
//! Bluetooth, Wi-Fi, HID peripherals, window/UI transparency, power, and full stats.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::media::{Cmd, Kind};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    KEY_SET_VALUE, REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Shutdown::LockWorkStation;
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, GetSystemTimes, OpenProcess,
    QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, mouse_event, GetLastInputInfo, MapVirtualKeyW, SendInput, VkKeyScanW, INPUT, INPUT_0,
    INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    LASTINPUTINFO, MAPVK_VK_TO_VSC, MOUSEEVENTF_MOVE, VK_CONTROL, VK_LWIN, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK, VK_MENU, VK_RETURN, VK_SHIFT, VK_SNAPSHOT, VK_VOLUME_MUTE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow,
    GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, PostMessageW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongW, SetWindowPos, ShowWindow, SwitchToThisWindow,
    ASFW_ANY, GA_ROOTOWNER, GWL_EXSTYLE, HWND_BROADCAST, HWND_NOTOPMOST, HWND_TOPMOST, LWA_ALPHA,
    SC_MONITORPOWER, SM_CXSCREEN, SM_CYSCREEN, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_CLOSE, WM_SETTINGCHANGE, WM_SYSCOMMAND,
    WS_EX_LAYERED, WS_EX_TOPMOST,
};

const CREATE_NO_WINDOW: u32 = 0x08000000;

struct TelemetryCache {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    last_cpu_pct: i64,
    last_gpu_fetch: Option<Instant>,
    gpu_power_w: f64,
    gpu_temp_c: f64,
    gpu_usage: i64,
}

static TELEMETRY_CACHE: OnceLock<Mutex<TelemetryCache>> = OnceLock::new();

fn telemetry_lock() -> &'static Mutex<TelemetryCache> {
    TELEMETRY_CACHE.get_or_init(|| {
        Mutex::new(TelemetryCache {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            last_cpu_pct: 0,
            last_gpu_fetch: None,
            gpu_power_w: 0.0,
            gpu_temp_c: 0.0,
            gpu_usage: 0,
        })
    })
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn filetime_to_u64(ft: &windows_sys::Win32::Foundation::FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn shell_open(target: &str, args: Option<&str>) -> Result<(), String> {
    let op = to_wide("open");
    let file = to_wide(target);
    let parms = args.map(to_wide);
    let p_ptr = parms.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
    let ret = unsafe {
        ShellExecuteW(
            0 as HWND,
            op.as_ptr(),
            file.as_ptr(),
            p_ptr,
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if ret <= 32 {
        Err(format!("ShellExecuteW failed ({}) for {}", ret, target))
    } else {
        Ok(())
    }
}

/// `text` as a PowerShell string that is only text: in single quotes nothing in it runs, and PowerShell takes the
/// curly quotes for quotes too.
fn ps_text(text: &str) -> String {
    let mut out = String::from("'");
    for c in text.chars().filter(|c| !c.is_control()) {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

fn ps_encoded(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64_encode(&utf16)
}

fn run_ps(script: &str) -> Result<String, String> {
    // Pass UTF-16LE base64 -EncodedCommand to avoid any escaping/quoting bugs
    // Its answers in UTF-8: in the old code page a curly quote in a name came back as a plain one and broke the JSON
    let b64 = ps_encoded(&format!("try {{ [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false }} catch {{}}\n{}", script));
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &b64])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed spawning powershell: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else if !stdout.is_empty() {
        Ok(stdout)
    } else {
        Err(if stderr.is_empty() {
            format!("PowerShell exited with {}", out.status)
        } else {
            stderr
        })
    }
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for ch in data.chunks(3) {
        let b0 = ch[0] as u32;
        let b1 = if ch.len() > 1 { ch[1] as u32 } else { 0 };
        let b2 = if ch.len() > 2 { ch[2] as u32 } else { 0 };
        let v = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((v >> 18) & 0x3F) as usize] as char);
        out.push(TBL[((v >> 12) & 0x3F) as usize] as char);
        out.push(if ch.len() > 1 { TBL[((v >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if ch.len() > 2 { TBL[(v & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn tap_vk(vk: u16, count: usize) {
    if cfg!(test) {
        return; // tests must not toggle the user's music or mute
    }
    for _ in 0..count {
        unsafe {
            keybd_event(vk as u8, 0, 0, 0);
            keybd_event(vk as u8, 0, KEYEVENTF_KEYUP, 0);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The key for it on the keyboard, for a player that does not answer Windows.
pub(crate) fn tap_media(cmd: Cmd) {
    let vk = match cmd {
        Cmd::Next => VK_MEDIA_NEXT_TRACK,
        Cmd::Previous => VK_MEDIA_PREV_TRACK,
        _ => VK_MEDIA_PLAY_PAUSE,
    };
    tap_vk(vk, 1);
}

pub(crate) fn vlc_in_front() -> bool {
    exe_of(unsafe { GetForegroundWindow() } as isize).eq_ignore_ascii_case("vlc.exe")
}

/// Next, previous, pause or play, and what came of it: "result" is the sentence for it.
fn player(act: &str, cmd: Cmd, what: &str) -> Value {
    let what = what.to_ascii_lowercase();
    let kind = if ["video", "youtube", "browser", "movie"].iter().any(|w| what.contains(w)) {
        Some(Kind::Video)
    } else if ["music", "song", "spotify", "track"].iter().any(|w| what.contains(w)) {
        Some(Kind::Music)
    } else {
        None
    };
    let mut out = crate::media::run(cmd, kind);
    if out.no_player && matches!(cmd, Cmd::Play | Cmd::Toggle) {
        spawn_spotify_resume(false); // nothing has played yet: music means Spotify
        out.ok = true;
        out.said = "Starting Spotify, lad.".into();
    }
    json!({"ok": out.ok, "action": act, "result": out.said, "now_playing": out.now})
}

/// `player` for a request: the words to answer with.
fn player_reply(cmd: Cmd, kind: Option<Kind>) -> String {
    let act = match cmd {
        Cmd::Next => "media_next",
        Cmd::Previous => "media_prev",
        Cmd::Pause => "media_pause",
        Cmd::Play => "media_resume",
        Cmd::Toggle => "media_play_pause",
    };
    let what = kind.map(|k| if k == Kind::Music { "music" } else { "video" });
    let res = execute_pc_action(act, what, None);
    res["result"].as_str().unwrap_or("The player isn't answering, lad.").to_string()
}

/// "Resume Spotify": on its own player when it has one (never a video in the browser), else Spotify is started.
fn resume_spotify() -> String {
    match crate::media::spotify_play() {
        Some(out) => out.said,
        None => {
            spawn_spotify_resume(false);
            "Resuming Spotify.".to_string()
        }
    }
}

fn tap_win_combo(key: u8) {
    unsafe {
        keybd_event(VK_LWIN as u8, 0, 0, 0);
        keybd_event(key, 0, 0, 0);
        keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// A web address as one argument for the browser: with a space or a quote in it, the rest would be read as options.
fn one_argument(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.trim().chars() {
        match c {
            '"' => out.push_str("%22"),
            c if c.is_whitespace() || c.is_control() => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

fn open_url_in_brave(url: &str) -> Result<(), String> {
    let url: &str = &one_argument(url);
    let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let brave = PathBuf::from(local_app).join(r"BraveSoftware\Brave-Browser\Application\brave.exe");
    if brave.exists() {
        let hint = FocusHint { exe: Some("brave.exe".into()), title: None };
        launch_foreground(&brave.to_string_lossy(), Some(url), hint)
    } else {
        launch_foreground(url, None, FocusHint::default())
    }
}

fn shared_media_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .resolver(crate::brain::resolve_ipv4_first)
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .build()
    })
}

pub fn extract_first_youtube_video_id(html: &str) -> Option<String> {
    const MARKER: &str = "\"videoRenderer\":{\"videoId\":\"";
    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find(MARKER) {
        let id_start = search_from + rel + MARKER.len();
        if let Some(cand) = html.get(id_start..id_start + 11) {
            if cand.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return Some(cand.to_string());
            }
        }
        search_from = id_start;
    }
    None
}

pub fn resolve_youtube_top_video_url_http(query: &str) -> (String, bool) {
    let search_url = format!("https://www.youtube.com/results?search_query={}", url_encode(query));
    let Ok(resp) = shared_media_agent()
        .get(&search_url)
        .set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .set("Accept-Language", "en-US,en;q=0.9")
        .timeout(Duration::from_secs(4))
        .call()
    else {
        return (search_url, false);
    };

    let mut reader = resp.into_reader();
    // YouTube places ytInitialData ("videoRenderer") around 850 KB - 1.3 MB into the HTML
    let mut buf = Vec::with_capacity(1200 * 1024);
    let mut chunk = [0u8; 32 * 1024];
    while buf.len() < 2_500_000 {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let scan_from = buf.len().saturating_sub(96);
                buf.extend_from_slice(&chunk[..n]);
                let tail = String::from_utf8_lossy(&buf[scan_from..]);
                if let Some(vid) = extract_first_youtube_video_id(&tail) {
                    return (format!("https://www.youtube.com/watch?v={}", vid), true);
                }
            }
        }
    }
    (search_url, false)
}

pub fn resolve_youtube_top_video_url(query: &str) -> (String, bool) {
    if cfg!(test) {
        return (
            format!("https://www.youtube.com/results?search_query={}", url_encode(query)),
            false,
        );
    }
    resolve_youtube_top_video_url_http(query)
}

fn find_spotify_hwnd() -> Option<isize> {
    enumerate_visible_windows()
        .into_iter()
        .find(|w| w.exe.eq_ignore_ascii_case("Spotify.exe"))
        .map(|w| w.hwnd)
}

fn attach_and_focus_hwnd(hwnd_val: isize) {
    unsafe {
        let hwnd = hwnd_val as HWND;
        // SW_RESTORE on a maximized (non-minimized) window would un-maximize it
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let mut fg_tid = 0u32;
        if !fg.is_null() {
            fg_tid = GetWindowThreadProcessId(fg, std::ptr::null_mut());
        }
        let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        if attached {
            AttachThreadInput(cur_tid, fg_tid, 0);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Foreground launching: Mimir runs in the background, so Windows' foreground lock normally leaves
// apps it starts behind the current window with a flashing taskbar button. Launches below watch for
// the app's window and force it to the front.
// ---------------------------------------------------------------------------------------------

/// Which window belongs to a launched app: its process image name and/or a title fragment.
#[derive(Clone, Debug, Default)]
struct FocusHint {
    exe: Option<String>,
    title: Option<String>,
}

impl FocusHint {
    fn matches(&self, w: &WinInfo) -> bool {
        self.exe.as_ref().is_some_and(|e| w.exe.eq_ignore_ascii_case(e))
            || self
                .title
                .as_ref()
                .is_some_and(|t| !t.is_empty() && w.title.to_ascii_lowercase().contains(t.as_str()))
    }
}

static PENDING_FOCUS: OnceLock<Mutex<Option<std::thread::JoinHandle<()>>>> = OnceLock::new();

fn pending_focus_slot() -> &'static Mutex<Option<std::thread::JoinHandle<()>>> {
    PENDING_FOCUS.get_or_init(|| Mutex::new(None))
}

/// How the most recent foreground launch ended, so "type ..." never types into the wrong window.
#[derive(Clone, Copy, Debug)]
struct FocusOutcome {
    at: Instant,
    /// The launched app's window reached the front.
    focused: bool,
    /// It was a brand-new window (cold start), whose text box needs a moment before it takes keys.
    fresh: bool,
}

static LAST_FOCUS: OnceLock<Mutex<Option<FocusOutcome>>> = OnceLock::new();

fn last_focus_slot() -> &'static Mutex<Option<FocusOutcome>> {
    LAST_FOCUS.get_or_init(|| Mutex::new(None))
}

/// Block until the most recently launched app has been brought to the front (or `max` passes).
/// Chained voice commands call this between steps so "open Claude and then type ..." types into Claude.
pub fn wait_pending_focus(max: Duration) {
    let handle = pending_focus_slot().lock().unwrap().take();
    if let Some(h) = handle {
        let t0 = Instant::now();
        while !h.is_finished() && t0.elapsed() < max {
            std::thread::sleep(Duration::from_millis(40));
        }
        if h.is_finished() {
            let _ = h.join();
        }
    }
}

fn is_foreground(hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        !fg.is_null() && (fg == hwnd || GetAncestor(fg, GA_ROOTOWNER) == GetAncestor(hwnd, GA_ROOTOWNER))
    }
}

/// Bring a top-level window to the front from a background process, escalating through the
/// usual foreground-lock workarounds until Windows actually activates it.
fn force_foreground(hwnd_val: isize) -> bool {
    let hwnd = hwnd_val as HWND;
    unsafe {
        if IsWindow(hwnd) == 0 {
            return false;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
    }
    // 1. Join the foreground thread's input queue and ask politely
    attach_and_focus_hwnd(hwnd_val);
    if is_foreground(hwnd) {
        return true;
    }
    // 2. A synthetic Alt tap makes Mimir the last process that received input, which lifts the lock
    unsafe {
        keybd_event(VK_MENU as u8, 0, KEYEVENTF_EXTENDEDKEY, 0);
        keybd_event(VK_MENU as u8, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, 0);
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
    }
    std::thread::sleep(Duration::from_millis(60));
    if is_foreground(hwnd) {
        return true;
    }
    // 3. The Alt+Tab switch path
    unsafe {
        SwitchToThisWindow(hwnd, 1);
    }
    std::thread::sleep(Duration::from_millis(90));
    if is_foreground(hwnd) {
        return true;
    }
    // 4. Last resort: at least lift it above everything else
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        SetForegroundWindow(hwnd);
    }
    std::thread::sleep(Duration::from_millis(60));
    is_foreground(hwnd)
}

/// Launch `target` (exe, URI or shell: path) and, in the background, bring the window it opens to the
/// front. A brand-new window is preferred; if the app was already running and only re-activated an
/// existing window, the existing window matching `hint` is focused instead. Gives up if the user
/// switches to another window meanwhile.
fn launch_foreground(target: &str, args: Option<&str>, hint: FocusHint) -> Result<(), String> {
    if cfg!(test) {
        // Unit tests exercise the intent routing only: never pop real apps open on the desktop
        let _ = (target, args, hint);
        return Ok(());
    }
    launch_foreground_now(target, args, hint)
}

fn launch_foreground_now(target: &str, args: Option<&str>, hint: FocusHint) -> Result<(), String> {
    let before: HashSet<isize> = enumerate_visible_windows().iter().map(|w| w.hwnd).collect();
    let fg_before = unsafe { GetForegroundWindow() } as isize;
    unsafe {
        AllowSetForegroundWindow(ASFW_ANY);
    }
    shell_open(target, args)?;
    let handle = std::thread::spawn(move || {
        let (focused, fresh) = focus_launched_window(before, fg_before, hint);
        *last_focus_slot().lock().unwrap() = Some(FocusOutcome { at: Instant::now(), focused, fresh });
    });
    *pending_focus_slot().lock().unwrap() = Some(handle);
    Ok(())
}

/// Returns (reached the front, was a brand-new window).
fn focus_launched_window(before: HashSet<isize>, fg_before: isize, hint: FocusHint) -> (bool, bool) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(12) {
        std::thread::sleep(Duration::from_millis(150));
        let fg_now = unsafe { GetForegroundWindow() } as isize;
        if fg_now != fg_before && fg_now != 0 && before.contains(&fg_now) {
            // Another existing window came forward meanwhile: either the app re-activated its own
            // window by itself, or the user moved on. Leave it be in both cases.
            let own = enumerate_visible_windows().iter().any(|w| w.hwnd == fg_now && hint.matches(w));
            return (own, false);
        }
        let wins = enumerate_visible_windows();
        let fresh: Vec<&WinInfo> = wins.iter().filter(|w| !before.contains(&w.hwnd)).collect();
        let elapsed = t0.elapsed();
        let fresh_pick = fresh
            .iter()
            .find(|w| hint.matches(w))
            .or_else(|| if elapsed > Duration::from_millis(1400) { fresh.first() } else { None })
            .map(|w| w.hwnd);
        let is_fresh = fresh_pick.is_some();
        let pick = fresh_pick.or_else(|| {
            // Single-instance apps that were already open just re-activate their old window
            if elapsed > Duration::from_millis(1600) {
                wins.iter().find(|w| hint.matches(w)).map(|w| w.hwnd)
            } else {
                None
            }
        });
        let Some(hwnd) = pick else {
            continue;
        };
        if is_foreground(hwnd as HWND) {
            return (true, is_fresh);
        }
        // Freshly created windows sometimes refuse activation for a few frames: retry briefly
        for _ in 0..4 {
            if force_foreground(hwnd) {
                return (true, is_fresh);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        return (false, is_fresh);
    }
    (false, false)
}

/// Which window to look for after launching an app (process image name / title fragment).
fn focus_hint_for(name: &str, exe: &str, args: Option<&str>) -> FocusHint {
    let n = name.to_ascii_lowercase();
    let exe_l = exe.to_ascii_lowercase();
    let file = Path::new(&exe_l).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let apps_folder = args.is_some_and(|a| a.to_ascii_lowercase().starts_with("shell:appsfolder"));
    let by_title = |t: &str| FocusHint { exe: None, title: Some(t.to_string()) };
    if n == "calculator" || n == "calc" {
        by_title("calculator") // UWP: the frame window belongs to ApplicationFrameHost.exe
    } else if n == "settings" {
        by_title("settings")
    } else if n == "task manager" || n == "taskmgr" {
        FocusHint { exe: Some("Taskmgr.exe".into()), title: Some("task manager".into()) }
    } else if CLAUDE_ALIASES.contains(&n.as_str()) {
        FocusHint { exe: Some("claude.exe".into()), title: Some("claude".into()) }
    } else if apps_folder || exe_l.starts_with("steam://") {
        by_title(&n)
    } else if file.ends_with(".exe") {
        FocusHint { exe: Some(file), title: None }
    } else if exe_l.starts_with("http") {
        FocusHint { exe: Some("brave.exe".into()), title: None }
    } else {
        by_title(&n)
    }
}

/// Speech-to-text hears "Claude" as "cloud" surprisingly often; there is no "cloud" app installed.
const CLAUDE_ALIASES: [&str; 6] = ["claude", "cloud", "claude app", "claude desktop", "clod", "claude ai"];
/// Package family name of the Claude desktop app (stable across updates from the same publisher).
const CLAUDE_APP_ID: &str = "Claude_pzs8sxrjxfjjc!Claude";

fn tap_vk_with_scan(vk: u16) {
    unsafe {
        let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u8;
        keybd_event(vk as u8, scan, 0, 0);
        std::thread::sleep(Duration::from_millis(18));
        keybd_event(vk as u8, scan, KEYEVENTF_KEYUP, 0);
    }
}

fn tap_ctrl_key(vk: u16) {
    unsafe {
        let ctrl_scan = MapVirtualKeyW(VK_CONTROL as u32, MAPVK_VK_TO_VSC) as u8;
        let key_scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u8;
        keybd_event(VK_CONTROL as u8, ctrl_scan, 0, 0);
        keybd_event(vk as u8, key_scan, 0, 0);
        std::thread::sleep(Duration::from_millis(18));
        keybd_event(vk as u8, key_scan, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_CONTROL as u8, ctrl_scan, KEYEVENTF_KEYUP, 0);
    }
}

fn send_keyboard_text(text: &str) {
    for code_unit in text.encode_utf16() {
        let mapped = unsafe { VkKeyScanW(code_unit) };
        if mapped != -1 {
            let vk = (mapped & 0xFF) as u8;
            let shift = (mapped >> 8) & 0xFF;
            if (shift & 6) == 0 {
                unsafe {
                    let shift_scan = MapVirtualKeyW(VK_SHIFT as u32, MAPVK_VK_TO_VSC) as u8;
                    let key_scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u8;
                    if (shift & 1) != 0 {
                        keybd_event(VK_SHIFT as u8, shift_scan, 0, 0);
                    }
                    keybd_event(vk, key_scan, 0, 0);
                    std::thread::sleep(Duration::from_millis(10));
                    keybd_event(vk, key_scan, KEYEVENTF_KEYUP, 0);
                    if (shift & 1) != 0 {
                        keybd_event(VK_SHIFT as u8, shift_scan, KEYEVENTF_KEYUP, 0);
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
        }
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn ensure_spotify_page_playing(hwnd_val: isize, query: &str, before_status: &str, before_track: &str) {
    // song names come from Spotify and the request: text only, never code
    let (q_esc, b_st, b_tr) = (ps_text(query), ps_text(before_status), ps_text(before_track));
    let script = format!(
        r#"
$HwndVal = [long]{hwnd}
$Query = {query}
$BeforeStatus = {b_st}
$BeforeTrack = {b_tr}

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Runtime.WindowsRuntime
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class SpPlayClick {{
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int X, int Y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint dwFlags, int dx, int dy, uint dwData, UIntPtr dwExtraInfo);
    public static void LeftClick(int x, int y) {{
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(40);
        mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(30);
        mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
    }}
}}
"@

$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]
function AwaitOp($op, $t) {{ $asTaskGeneric.MakeGenericMethod($t).Invoke($null, @($op)).GetAwaiter().GetResult() }}
$null = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType=WindowsRuntime]

function Get-SpotifyPlayback {{
    try {{
        $mgr = AwaitOp ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager]::RequestAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager])
        foreach ($s in $mgr.GetSessions()) {{
            if ($s.SourceAppUserModelId -match "Spotify") {{
                $pb = $s.GetPlaybackInfo()
                $mp = AwaitOp ($s.TryGetMediaPropertiesAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties])
                return @($pb.PlaybackStatus.ToString(), "$($mp.Artist) - $($mp.Title)")
            }}
        }}
    }} catch {{}}
    return @("NONE", "")
}}

$cur = Get-SpotifyPlayback
if ($cur[0] -eq "Playing" -and (($cur[1] -ne $BeforeTrack) -or ($BeforeStatus -ne "Playing"))) {{
    Write-Output ("ALREADY_PLAYING|" + $cur[1])
    exit 0
}}

$el = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]$HwndVal)
if (-not $el) {{ exit 1 }}
$winRect = $el.Current.BoundingRectangle
$condBtn = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
$qLow = $Query.Trim().ToLowerInvariant()

for ($attempt = 0; $attempt -lt 6; $attempt++) {{
    $btns = $el.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condBtn)
    $best = $null
    $bestScore = -1
    foreach ($b in $btns) {{
        $name = [string]$b.Current.Name
        if ([string]::IsNullOrWhiteSpace($name)) {{ continue }}
        $r = $b.Current.BoundingRectangle
        if ($r.IsEmpty -or $r.Width -lt 16 -or $r.Height -lt 16) {{ continue }}
        # Exclude top window/search header and bottom player transport bar (avoid resuming old queue track!)
        if ($r.Top -lt ($winRect.Top + 70)) {{ continue }}
        if ($r.Bottom -gt ($winRect.Bottom - 125)) {{ continue }}
        $low = $name.Trim().ToLowerInvariant()
        if ($low -eq "play" -or $low.StartsWith("play ")) {{
            if ($low.Contains("shuffle") -or $low.Contains("video") -or $low.Contains("device")) {{ continue }}
            $score = 10
            if (-not [string]::IsNullOrWhiteSpace($qLow) -and $low.Contains($qLow)) {{
                $score = 100
            }} elseif ($low -eq "play") {{
                $score = 60
            }}
            if ($score -gt $bestScore) {{
                $bestScore = $score
                $best = $b
                if ($score -eq 100) {{ break }}
            }}
        }}
    }}
    if ($best) {{
        $invObj = $null
        if ($best.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$invObj)) {{
            $invObj.Invoke()
            Start-Sleep -Milliseconds 350
            $after = Get-SpotifyPlayback
            if ($after[0] -eq "Playing" -and (($after[1] -ne $BeforeTrack) -or ($BeforeStatus -ne "Playing"))) {{
                Write-Output ("UIA_INVOKED|" + $best.Current.Name)
                exit 0
            }}
        }}
        $rc = $best.Current.BoundingRectangle
        [SpPlayClick]::LeftClick([int]($rc.Left + $rc.Width / 2), [int]($rc.Top + $rc.Height / 2))
        Write-Output ("UIA_CLICKED|" + $best.Current.Name)
        exit 0
    }}
    Start-Sleep -Milliseconds 320
}}
exit 2
"#,
        hwnd = hwnd_val,
        query = q_esc,
        b_st = b_st,
        b_tr = b_tr,
    );
    let _ = run_ps(&script);
}

/// Spotify's search page for `query`: its window and the rows on it.
pub(crate) fn spotify_search(query: &str) -> (Option<isize>, Vec<crate::spotify::Row>) {
    // "lost in time by tala anjum": "by" is no word of the title or the artist
    let words = query.trim().rsplit_once(" by ").map_or(query.trim().to_string(), |(t, a)| format!("{} {}", t, a));
    let before = find_spotify_hwnd();
    let rows_before = before.map(crate::spotify::read).unwrap_or_default();
    // the rows on the page may be those of an older search, unless it was this very one
    static LAST: Mutex<String> = Mutex::new(String::new());
    let again = std::mem::replace(&mut *LAST.lock().unwrap(), words.clone()) == words;
    if shell_open(&format!("spotify:search:{}", url_encode(&words).replace('+', "%20")), None).is_err() {
        return (before, Vec::new());
    }
    let limit = Duration::from_secs(if before.is_some() { 7 } else { 20 });
    let same = if again { Duration::from_millis(2500) } else { limit };
    let rows = crate::spotify::wait_for_rows(find_spotify_hwnd, &rows_before, same, limit);
    // still the old page, and nothing on it is what he said (22 Dec: a mood played the search before it)
    let old = !again && !rows.is_empty() && crate::spotify::same_rows(&rows, &rows_before);
    let rows = if old && !crate::spotify::fits(&rows, query) { Vec::new() } else { rows };
    (find_spotify_hwnd(), rows)
}

/// Plays the row that fits and writes down what Spotify plays then. False: nothing was pressed.
pub(crate) fn spotify_play_from_search(query: &str) -> bool {
    let t0 = Instant::now();
    let (_, track_before) = crate::media::spotify_state();
    let (Some(h), rows) = spotify_search(query) else { return false };
    let row = match crate::spotify::play(h, &rows, query) {
        Ok(r) => r,
        Err(e) => {
            crate::log(&format!("Spotify search for \"{}\": {}; using quick search", query, e));
            return false;
        }
    };
    let took = t0.elapsed().as_secs_f32();
    // it plays, and it is another song than before (a row that already played stays)
    let plays = |wait: Duration| {
        let t = Instant::now();
        loop {
            let (status, track) = crate::media::spotify_state();
            let new = row.playing || track != track_before || crate::spotify::is_track(&row, &track);
            if (status == "Playing" && new) || t.elapsed() >= wait {
                return (status == "Playing" && new, status, track);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    let (mut ok, mut status, mut track) = plays(Duration::from_millis(3500));
    if !ok {
        // the press went nowhere, or the song is loaded and stands still
        crate::log(&format!("Spotify: \"{}\" does not play yet ({}: {}), trying again", row.title, status, track));
        if status != "Playing" && (track != track_before || crate::spotify::is_track(&row, &track)) {
            let _ = crate::media::spotify_play();
        } else {
            let _ = crate::spotify::play(h, &crate::spotify::read(h), query);
        }
        (ok, status, track) = plays(Duration::from_millis(3500));
    }
    crate::log(&format!(
        "Spotify: asked \"{}\" -> {} \"{}\" by {} ({} rows, {:.1}s); now {}: {}",
        query, row.kind, row.title, row.by.join(", "), rows.len(), took, status, track
    ));
    if !ok {
        crate::media::say_later(&format!("Spotify didn't start {}, lad. It's open on your screen.", query.trim()));
    }
    true
}

fn spawn_spotify_search_and_play(query: String) {
    if cfg!(test) || query.trim().is_empty() {
        return;
    }
    std::thread::spawn(move || {
        if spotify_play_from_search(&query) {
            return;
        }
        // the search page could not be read: Spotify's quick search and its first hit
        let (before_status, before_track) = crate::media::spotify_state();
        let roam_app = std::env::var("APPDATA").unwrap_or_default();
        let spot_exe = PathBuf::from(&roam_app).join(r"Spotify\Spotify.exe");
        let launch_target = if spot_exe.exists() {
            spot_exe.to_string_lossy().into_owned()
        } else {
            "spotify:".to_string()
        };
        let was_visible = find_spotify_hwnd().is_some();
        let _ = shell_open(&launch_target, None);

        let mut hwnd = None;
        for _ in 0..36 {
            if let Some(h) = find_spotify_hwnd() {
                hwnd = Some(h);
                break;
            }
            std::thread::sleep(Duration::from_millis(220));
        }
        let Some(h) = hwnd else {
            return;
        };
        // Allow Chromium/React UI & shortcuts to finish mounting on cold launch
        std::thread::sleep(Duration::from_millis(if was_visible { 350 } else { 3500 }));
        attach_and_focus_hwnd(h);
        if unsafe { GetForegroundWindow() } != h as HWND {
            std::thread::sleep(Duration::from_millis(200));
            attach_and_focus_hwnd(h);
        }
        std::thread::sleep(Duration::from_millis(250));
        // Spotify Desktop Ctrl+K focuses Quick Search; wait for modal input, type hardware VKs + Enter
        tap_ctrl_key(0x4B); // 'K'
        std::thread::sleep(Duration::from_millis(550));
        send_keyboard_text(query.trim());
        std::thread::sleep(Duration::from_millis(1350));
        tap_vk_with_scan(VK_RETURN);
        // Wait for track autoplay OR Artist/Album page render; if still paused/unchanged, click the page's Play button
        std::thread::sleep(Duration::from_millis(1200));
        ensure_spotify_page_playing(h, query.trim(), &before_status, &before_track);
    });
}

/// "Resume Spotify": start it if needed, then play through its media session. With `focus` (the user
/// said "open Spotify ...") its window comes to the front; otherwise the window that is in front
/// stays there, so "open Antigravity and resume Spotify" leaves Antigravity on top.
fn spawn_spotify_resume(focus: bool) {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        let fg_before = unsafe { GetForegroundWindow() } as isize;
        let roam_app = std::env::var("APPDATA").unwrap_or_default();
        let spot_exe = PathBuf::from(&roam_app).join(r"Spotify\Spotify.exe");
        let target = if spot_exe.exists() { spot_exe.to_string_lossy().into_owned() } else { "spotify:".to_string() };
        let running = find_spotify_hwnd();
        match (running, focus) {
            (Some(h), true) => {
                force_foreground(h);
            }
            (Some(_), false) => {}
            (None, true) => {
                let _ = launch_foreground(&target, None, FocusHint { exe: Some("Spotify.exe".into()), title: None });
            }
            (None, false) => {
                let _ = shell_open(&target, None);
            }
        }
        if running.is_none() {
            let mut spot = None;
            for _ in 0..50 {
                spot = find_spotify_hwnd();
                if spot.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            std::thread::sleep(Duration::from_millis(1500));
            if let (false, Some(h)) = (focus, spot) {
                // a cold Spotify start pops its window over the user's app: hand the front back
                if fg_before != 0 && unsafe { GetForegroundWindow() } as isize == h {
                    force_foreground(fg_before);
                }
            }
        }
        for _ in 0..6 {
            match crate::media::spotify_play() {
                Some(out) if out.ok => return,
                Some(_) => break,
                None => std::thread::sleep(Duration::from_millis(900)),
            }
        }
        // freshly started, Spotify has no player for Windows until something plays: its own Play button starts it (23 Dec),
        // else the play key, which another program may take
        let plays = |ms: u64| {
            (0..ms / 250).any(|_| {
                std::thread::sleep(Duration::from_millis(250));
                crate::media::spotify_state().0 == "Playing"
            })
        };
        for i in 0..5 {
            if i > 0 && plays(750) {
                return;
            }
            if find_spotify_hwnd().is_some_and(|h| crate::spotify::play_on(h).is_ok()) {
                if plays(3000) {
                    return;
                }
                break;
            }
        }
        if crate::media::spotify_state().0 == "NONE" {
            tap_vk(VK_MEDIA_PLAY_PAUSE, 1);
        }
        if !plays(2500) {
            crate::media::say_later("Spotify is open, lad, but it won't start playing. Press play there once.");
        }
    });
}

pub fn url_encode(q: &str) -> String {
    let mut out = String::with_capacity(q.len() * 2);
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn parse_vdf_quoted_strings(line: &str) -> Vec<String> {
    let mut res = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut s = String::new();
            while let Some(nc) = chars.next() {
                if nc == '\\' {
                    if let Some(esc) = chars.next() {
                        s.push(esc);
                    }
                } else if nc == '"' {
                    break;
                } else {
                    s.push(nc);
                }
            }
            res.push(s);
        }
    }
    res
}

fn collect_steam_games(out: &mut BTreeMap<String, (String, Option<String>)>) {
    let vdf_path = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\libraryfolders.vdf");
    let mut lib_paths = vec![PathBuf::from(r"C:\Program Files (x86)\Steam")];
    if let Ok(txt) = std::fs::read_to_string(&vdf_path) {
        for line in txt.lines() {
            let qs = parse_vdf_quoted_strings(line);
            if qs.len() == 2 && qs[0] == "path" {
                let p = PathBuf::from(qs[1].replace("\\\\", "\\"));
                if !lib_paths.contains(&p) {
                    lib_paths.push(p);
                }
            }
        }
    }
    for lib in lib_paths {
        let steamapps = lib.join("steamapps");
        if let Ok(rd) = std::fs::read_dir(steamapps) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                    if fname.starts_with("appmanifest_") && fname.ends_with(".acf") {
                        if let Ok(txt) = std::fs::read_to_string(&p) {
                            let mut appid = String::new();
                            let mut name = String::new();
                            for line in txt.lines() {
                                let qs = parse_vdf_quoted_strings(line);
                                if qs.len() == 2 {
                                    if qs[0] == "appid" {
                                        appid = qs[1].clone();
                                    } else if qs[0] == "name" {
                                        name = qs[1].clone();
                                    }
                                }
                            }
                            if !appid.is_empty() && !name.is_empty() && !name.contains("Redistributable") {
                                out.insert(
                                    name.to_ascii_lowercase(),
                                    (format!("steam://rungameid/{}", appid), None),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A list that takes seconds to make: the games are on a hard disk that sleeps, the Start menu comes from PowerShell
/// (22 Dec: "open Claude" took 3.5 s). The last one is used at once, and an old one is made anew in the background.
struct Kept<T>(Mutex<Option<(Instant, Arc<T>)>>, AtomicBool);

impl<T: Send + Sync + 'static> Kept<T> {
    const fn new() -> Self {
        Kept(Mutex::new(None), AtomicBool::new(false))
    }

    fn get(&'static self, make: fn() -> Option<T>, good_for: Duration) -> Option<Arc<T>> {
        let have = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some((made, list)) = have else {
            let list = Arc::new(make()?);
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), list.clone()));
            return Some(list);
        };
        if made.elapsed() > good_for && !self.1.swap(true, Ordering::AcqRel) {
            std::thread::spawn(move || {
                if let Some(new) = make() {
                    *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), Arc::new(new)));
                }
                self.1.store(false, Ordering::Release);
            });
        }
        Some(list)
    }
}

static CURATED_APPS: Kept<BTreeMap<String, (String, Option<String>)>> = Kept::new();
static START_APPS: Kept<String> = Kept::new();
const LISTS_ARE_GOOD_FOR: Duration = Duration::from_secs(1800);

/// The apps, games, folders and sites Mimir opens by name.
fn collect_curated_apps() -> Arc<BTreeMap<String, (String, Option<String>)>> {
    CURATED_APPS.get(|| Some(look_up_curated_apps()), LISTS_ARE_GOOD_FOR).unwrap_or_default()
}

/// `Get-StartApps` output ("Name\tAppID" lines).
fn start_apps_listing() -> Option<Arc<String>> {
    START_APPS.get(look_up_start_apps, LISTS_ARE_GOOD_FOR)
}

/// Makes both lists before the first "open ...", and again when something was asked for that is in neither.
pub fn look_up_apps_soon() {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(|| {
        let fresh = Duration::from_secs(60);
        CURATED_APPS.get(|| Some(look_up_curated_apps()), fresh);
        START_APPS.get(look_up_start_apps, fresh);
    });
}

fn look_up_curated_apps() -> BTreeMap<String, (String, Option<String>)> {
    let mut map = BTreeMap::new();
    let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let roam_app = std::env::var("APPDATA").unwrap_or_default();
    let user_prof = std::env::var("USERPROFILE").unwrap_or_default();

    let insert = |m: &mut BTreeMap<String, (String, Option<String>)>, k: &str, exe: String, args: Option<String>| {
        m.insert(k.to_string(), (exe, args));
    };

    let brave = PathBuf::from(&local_app).join(r"BraveSoftware\Brave-Browser\Application\brave.exe");
    let brave_exe = if brave.exists() { brave.to_string_lossy().into_owned() } else { "brave.exe".into() };
    insert(&mut map, "brave", brave_exe.clone(), None);
    insert(&mut map, "browser", brave_exe.clone(), None);
    insert(&mut map, "default browser", brave_exe.clone(), None);
    insert(&mut map, "my browser", brave_exe.clone(), None);
    insert(&mut map, "my default browser", brave_exe.clone(), None);
    insert(&mut map, "chrome", "chrome.exe".into(), None);
    insert(&mut map, "youtube", brave_exe.clone(), Some("https://www.youtube.com".into()));
    insert(&mut map, "youtube.com", brave_exe.clone(), Some("https://www.youtube.com".into()));
    insert(&mut map, "youtube music", brave_exe.clone(), Some("https://music.youtube.com".into()));
    insert(&mut map, "yt music", brave_exe.clone(), Some("https://music.youtube.com".into()));
    insert(&mut map, "google", brave_exe.clone(), Some("https://www.google.com".into()));
    insert(&mut map, "github", brave_exe.clone(), Some("https://github.com".into()));
    insert(&mut map, "reddit", brave_exe.clone(), Some("https://reddit.com".into()));
    insert(&mut map, "twitch", brave_exe, Some("https://twitch.tv".into()));

    let disc = PathBuf::from(&local_app).join(r"Discord\Update.exe");
    if disc.exists() {
        insert(&mut map, "discord", disc.to_string_lossy().into_owned(), Some("--processStart Discord.exe".into()));
    } else {
        insert(&mut map, "discord", "discord:".into(), None);
    }

    let spot = PathBuf::from(&roam_app).join(r"Spotify\Spotify.exe");
    insert(&mut map, "spotify", if spot.exists() { spot.to_string_lossy().into_owned() } else { "spotify:".into() }, None);
    insert(&mut map, "steam", "steam://open/main".into(), None);

    let vlc = PathBuf::from(r"C:\Program Files\VideoLAN\VLC\vlc.exe");
    insert(&mut map, "vlc", if vlc.exists() { vlc.to_string_lossy().into_owned() } else { "vlc.exe".into() }, None);

    let ins_code = PathBuf::from(&local_app).join(r"Programs\Microsoft VS Code Insiders\Code - Insiders.exe");
    let std_code = PathBuf::from(&local_app).join(r"Programs\Microsoft VS Code\Code.exe");
    let code_exe = if ins_code.exists() {
        ins_code.to_string_lossy().into_owned()
    } else if std_code.exists() {
        std_code.to_string_lossy().into_owned()
    } else {
        "code".into()
    };
    insert(&mut map, "vscode", code_exe.clone(), None);
    insert(&mut map, "vs code", code_exe.clone(), None);
    insert(&mut map, "code", code_exe, None);

    let genshin = PathBuf::from(r"E:\Games\HoYoPlay\games\Genshin Impact game\GenshinImpact.exe");
    if genshin.exists() {
        let g_exe = genshin.to_string_lossy().into_owned();
        insert(&mut map, "genshin impact", g_exe.clone(), None);
        insert(&mut map, "genshin", g_exe, None);
    }
    let riot = PathBuf::from(r"C:\Riot Games\Riot Client\RiotClientServices.exe");
    if riot.exists() {
        insert(&mut map, "valorant", riot.to_string_lossy().into_owned(), Some("--launch-product=valorant --launch-patchline=live".into()));
        insert(&mut map, "riot client", riot.to_string_lossy().into_owned(), None);
    }
    let nfc_deck = crate::personal::user_dir().join(r"Documents\GitHub\NFC-Command-Deck\app\NFC_Command_Deck.exe").to_string_lossy().into_owned();
    for (name, p) in [
        ("among us", r"E:\Games\Among Us\Among Us.exe"),
        ("big walk", r"E:\Games\Big Walk\Big Walk.exe"),
        ("nfc command deck", nfc_deck.as_str()),
    ] {
        if Path::new(p).exists() {
            insert(&mut map, name, p.to_string(), None);
        }
    }

    let antigravity = PathBuf::from(&local_app).join(r"Programs\Antigravity\Antigravity.exe");
    if antigravity.exists() {
        let ag = antigravity.to_string_lossy().into_owned();
        for k in ["antigravity", "anti gravity", "antigality", "antigravity ide"] {
            insert(&mut map, k, ag.clone(), None);
        }
    }
    for k in CLAUDE_ALIASES {
        insert(&mut map, k, "explorer.exe".into(), Some(format!("shell:AppsFolder\\{}", CLAUDE_APP_ID)));
    }

    insert(&mut map, "terminal", "wt.exe".into(), None);
    insert(&mut map, "powershell", "powershell.exe".into(), None);
    for k in ["explorer", "files", "file explorer", "file manager", "my files", "windows explorer", "folders"] {
        insert(&mut map, k, "explorer.exe".into(), None);
    }
    for k in ["this pc", "my computer", "this computer", "my pc"] {
        insert(&mut map, k, "explorer.exe".into(), Some("shell:MyComputerFolder".into()));
    }
    insert(&mut map, "downloads", "explorer.exe".into(), Some(PathBuf::from(&user_prof).join("Downloads").to_string_lossy().into_owned()));
    insert(&mut map, "documents", "explorer.exe".into(), Some(PathBuf::from(&user_prof).join("Documents").to_string_lossy().into_owned()));
    insert(&mut map, "notepad", "notepad.exe".into(), None);
    insert(&mut map, "calculator", "calc.exe".into(), None);
    insert(&mut map, "calc", "calc.exe".into(), None);
    insert(&mut map, "task manager", "taskmgr.exe".into(), None);
    insert(&mut map, "taskmgr", "taskmgr.exe".into(), None);
    insert(&mut map, "settings", "ms-settings:".into(), None);
    insert(&mut map, "screenshot", "ms-screenclip:".into(), None);
    insert(&mut map, "home assistant", crate::personal::ha_url(), None);
    insert(&mut map, "camera feed", format!("{}/camera-feed", crate::personal::ha_url()), None);

    collect_steam_games(&mut map);
    map
}

fn look_up_start_apps() -> Option<String> {
    let script = r#"
Get-StartApps | ForEach-Object {
    "$($_.Name)`t$($_.AppID)"
}
"#;
    run_ps(script).ok().filter(|l| !l.trim().is_empty())
}

/// Whether `name` is an app, a site or a folder Mimir opens by that name.
pub fn knows_app(name: &str) -> bool {
    let name = as_installed(name);
    collect_curated_apps().contains_key(name)
        || known_site(name).is_some()
        || start_apps_listing().is_some_and(|l| {
            l.lines().filter_map(|l| l.split('\t').next()).any(|n| same_app(n, name))
        })
}

/// The name an app has on this PC, for one that is called something else out loud.
fn as_installed(name: &str) -> &str {
    match name {
        "epic game store" | "epic games store" | "epic store" | "epic game" | "epic games" | "epic game launcher" => "epic games launcher",
        "revo" | "revo uninstall" => "revo uninstaller",
        n if n.starts_with("rev") && n.ends_with("uninstaller") => "revo uninstaller",
        "gmail app" | "google mail" | "g mail" | "my gmail" | "my mail" | "my email" | "my emails" | "email" | "emails" => "gmail",
        other => other,
    }
}

/// "RevoUnin" is the Revo Uninstaller: the same name, or the start of it when that is long enough.
fn same_app(installed: &str, name: &str) -> bool {
    let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let (a, b) = (plain(installed), plain(name));
    a == b || (a.len() >= 6 && b.len() >= 6 && b.starts_with(&a) && !name.to_lowercase().starts_with(&installed.trim().to_lowercase()))
}

/// A page of the house ("open Immich"), from personal.json.
fn own_site(name: &str) -> Option<(&'static str, &'static str)> {
    let found = crate::personal::get().sites.iter().find(|(n, url)| n.eq_ignore_ascii_case(name) && url.starts_with("http"))?;
    Some((found.0.as_str(), found.1.as_str()))
}

/// Sites with no app on this PC (he asked to open Gmail, and the chat model said it had).
fn known_site(name: &str) -> Option<(&'static str, &'static str)> {
    if let Some(own) = own_site(name) {
        return Some(own);
    }
    Some(match name {
        "gmail" => ("Gmail", "https://mail.google.com"),
        "google maps" | "maps" => ("Google Maps", "https://maps.google.com"),
        "google drive" => ("Google Drive", "https://drive.google.com"),
        "google photos" => ("Google Photos", "https://photos.google.com"),
        "google calendar" => ("Google Calendar", "https://calendar.google.com"),
        "google translate" => ("Google Translate", "https://translate.google.com"),
        "google docs" => ("Google Docs", "https://docs.google.com"),
        "google sheets" => ("Google Sheets", "https://sheets.google.com"),
        "whatsapp web" | "whatsapp" => ("WhatsApp Web", "https://web.whatsapp.com"),
        "instagram" | "insta" => ("Instagram", "https://www.instagram.com"),
        "facebook" => ("Facebook", "https://www.facebook.com"),
        "twitter" => ("X", "https://x.com"),
        "linkedin" => ("LinkedIn", "https://www.linkedin.com"),
        "netflix" => ("Netflix", "https://www.netflix.com"),
        "prime video" | "amazon prime" => ("Prime Video", "https://www.primevideo.com"),
        "hotstar" | "jio hotstar" | "disney hotstar" => ("Hotstar", "https://www.hotstar.com"),
        "amazon" => ("Amazon", "https://www.amazon.in"),
        "flipkart" => ("Flipkart", "https://www.flipkart.com"),
        "chatgpt" | "chat gpt" => ("ChatGPT", "https://chatgpt.com"),
        "gemini" | "google gemini" => ("Gemini", "https://gemini.google.com"),
        "wikipedia" => ("Wikipedia", "https://www.wikipedia.org"),
        _ => return None,
    })
}

fn find_start_app(query: &str) -> Option<(String, String)> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    let out = start_apps_listing()?;
    let mut best: Option<(usize, String, String)> = None;
    for line in out.lines() {
        if let Some((name, appid)) = line.split_once('\t') {
            let nl = name.trim().to_ascii_lowercase();
            if same_app(name, &q) {
                return Some((name.trim().to_string(), appid.trim().to_string()));
            }
            if nl.contains(&q) && !nl.contains("uninstall") && !nl.contains("help") && !nl.contains("manual") {
                let score = nl.len();
                if best.as_ref().map_or(true, |(bs, _, _)| score < *bs) {
                    best = Some((score, name.trim().to_string(), appid.trim().to_string()));
                }
            }
        }
    }
    best.map(|(_, n, id)| (n, id))
}

/// A new File Explorer window showing `target` (a path such as "E:\\", or a Shell name), in front.
pub fn open_in_explorer(target: &str) -> Result<(), String> {
    launch_foreground("explorer.exe", Some(target), focus_hint_for("file explorer", "explorer.exe", Some(target)))
}

/// "file:///E:/", "file:///C:/My%20Files", "E:\\", "e:": the local path, which File Explorer shows (21 Dec:
/// the chat model opened the E drive as a web page in Brave).
pub(crate) fn local_path(url: &str) -> Option<String> {
    let u = url.trim();
    let rest = match u.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("file:") => u[5..].trim_start_matches('/'),
        _ => u,
    };
    let b = rest.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' || (b.len() > 2 && b[2] != b'/' && b[2] != b'\\') {
        return None;
    }
    let mut bytes = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                bytes.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        bytes.push(b[i]);
        i += 1;
    }
    let mut path = String::from_utf8_lossy(&bytes).replace('/', "\\");
    if path.len() == 2 {
        path.push('\\');
    }
    Some(path)
}

fn launch_start_appid(appid: &str, name: &str) -> Result<(), String> {
    if appid.starts_with("steam://") || appid.starts_with("http://") || appid.starts_with("https://") {
        return launch_foreground(appid, None, focus_hint_for(name, appid, None));
    }
    if Path::new(appid).exists() {
        return launch_foreground(appid, None, focus_hint_for(name, appid, None));
    }
    let args = format!("shell:AppsFolder\\{}", appid);
    let hint = focus_hint_for(name, "explorer.exe", Some(&args));
    launch_foreground("explorer.exe", Some(&args), hint)
}

const CORE_AUDIO_PS_HEADER: &str = r#"
Add-Type -Language CSharp -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class MimirAudio {
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumerator {}
    [Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceEnumerator {
        int EnumAudioEndpoints(int dataFlow, int dwStateMask, out IMMDeviceCollection ppDevices);
        int GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDevice ppEndpoint);
    }
    [Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceCollection {
        int GetCount(out uint pcDevices);
        int Item(uint nDevice, out IMMDevice ppDevice);
    }
    [Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDevice {
        int Activate(ref Guid iid, uint dwClsCtx, IntPtr pActivationParams, [MarshalAs(UnmanagedType.IUnknown)] out object ppInterface);
        int OpenPropertyStore(uint stgmAccess, out IntPtr ppProperties);
        int GetId([MarshalAs(UnmanagedType.LPWStr)] out string ppstrId);
    }
    [Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioEndpointVolume {
        int RegisterControlChangeNotify(IntPtr pNotify);
        int UnregisterControlChangeNotify(IntPtr pNotify);
        int GetChannelCount(out uint pnChannelCount);
        int SetMasterVolumeLevel(float fLevelDB, Guid pguidEventContext);
        int SetMasterVolumeLevelScalar(float fLevel, Guid pguidEventContext);
        int GetMasterVolumeLevel(out float pfLevelDB);
        int GetMasterVolumeLevelScalar(out float pfLevel);
        int SetChannelVolumeLevel(uint nChannel, float fLevelDB, Guid pguidEventContext);
        int SetChannelVolumeLevelScalar(uint nChannel, float fLevel, Guid pguidEventContext);
        int GetChannelVolumeLevel(uint nChannel, out float pfLevelDB);
        int GetChannelVolumeLevelScalar(uint nChannel, out float pfLevel);
        int SetMute([MarshalAs(UnmanagedType.Bool)] bool bMute, Guid pguidEventContext);
        int GetMute(out bool pbMute);
    }
    [ComImport, Guid("870af99c-171d-4f9e-af0d-e63df40c2bc9")] class PolicyConfigClient {}
    [Guid("f8679f50-850a-41cf-9c72-430f290290c8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IPolicyConfig {
        int GetMixFormat(string a, IntPtr b);
        int GetDeviceFormat(string a, int b, IntPtr c);
        int ResetDeviceFormat(string a);
        int SetDeviceFormat(string a, IntPtr b, IntPtr c);
        int GetProcessingPeriod(string a, int b, IntPtr c, IntPtr d);
        int SetProcessingPeriod(string a, IntPtr b);
        int GetShareMode(string a, IntPtr b);
        int SetShareMode(string a, IntPtr b);
        int GetPropertyValue(string a, int b, IntPtr c, IntPtr d);
        int SetPropertyValue(string a, int b, IntPtr c, IntPtr d);
        int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string wszDeviceId, int eRole);
        int SetEndpointVisibility(string a, int b);
    }
    static IAudioEndpointVolume GetVol() {
        var en = (IMMDeviceEnumerator)(new MMDeviceEnumerator());
        IMMDevice def; en.GetDefaultAudioEndpoint(0, 1, out def);
        Guid iid = new Guid("5CDF2C82-841E-4546-9722-0CF74078229A");
        object o; def.Activate(ref iid, 1, IntPtr.Zero, out o);
        return (IAudioEndpointVolume)o;
    }
    public static string GetDefaultId() {
        var en = (IMMDeviceEnumerator)(new MMDeviceEnumerator());
        IMMDevice def; en.GetDefaultAudioEndpoint(0, 1, out def);
        string id; def.GetId(out id);
        return id;
    }
    public static void SetDefault(string id) {
        var pc = (IPolicyConfig)(new PolicyConfigClient());
        pc.SetDefaultEndpoint(id, 0);
        pc.SetDefaultEndpoint(id, 1);
        pc.SetDefaultEndpoint(id, 2);
    }
    public static int GetVolumePct() {
        float lvl; GetVol().GetMasterVolumeLevelScalar(out lvl);
        return (int)Math.Round(lvl * 100.0f);
    }
    public static bool GetMute() {
        bool m; GetVol().GetMute(out m); return m;
    }
    public static void SetVolumePct(int pct) {
        float f = Math.Max(0.0f, Math.Min(1.0f, pct / 100.0f));
        GetVol().SetMasterVolumeLevelScalar(f, Guid.Empty);
    }
    public static void SetMute(bool m) {
        GetVol().SetMute(m, Guid.Empty);
    }
}
"@
"#;

fn audio_status() -> Value {
    let script = format!(
        r#"{}
$defId = [MimirAudio]::GetDefaultId().ToLower()
$vol = [MimirAudio]::GetVolumePct()
$muted = [MimirAudio]::GetMute()
$devs = Get-PnpDevice -Class AudioEndpoint -Status OK -ErrorAction SilentlyContinue | ForEach-Object {{
    $mmId = ($_.InstanceId -replace '^SWD\\MMDEVAPI\\','').ToLower()
    [PSCustomObject]@{{
        name = $_.FriendlyName
        id = $mmId
        is_default = ($mmId -eq $defId)
        type = if ($mmId -match '\{{0\.0\.1\.') {{ 'input' }} else {{ 'output' }}
    }}
}}
[PSCustomObject]@{{
    ok = $true
    volume_pct = $vol
    muted = $muted
    default_id = $defId
    devices = @($devs)
}} | ConvertTo-Json -Depth 4 -Compress
"#,
        CORE_AUDIO_PS_HEADER
    );
    match run_ps(&script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

fn set_audio_device(query: &str) -> Value {
    let q = query.trim();
    if q.is_empty() {
        return json!({"ok": false, "error": "Specify which sound device to switch to."});
    }
    let script = format!(
        r#"{}
$q = {}
$eps = Get-PnpDevice -Class AudioEndpoint -Status OK -ErrorAction SilentlyContinue | Where-Object {{ $_.InstanceId -match '\\{{0\.0\.0\.' -and $_.FriendlyName.ToLower().Contains($q.ToLower()) }}
if (-not $eps) {{
    @{{ ok = $false; error = "No active playback device matching '$q'" }} | ConvertTo-Json -Compress
}} else {{
    $chosen = $eps | Select-Object -First 1
    $mmId = $chosen.InstanceId -replace '^SWD\\MMDEVAPI\\',''
    [MimirAudio]::SetDefault($mmId)
    @{{ ok = $true; switched_to = $chosen.FriendlyName; id = $mmId }} | ConvertTo-Json -Compress
}}
"#,
        CORE_AUDIO_PS_HEADER,
        ps_text(q)
    );
    match run_ps(&script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

/// How loud the PC is, in percent, and whether it is muted.
pub fn volume_now() -> Option<(i32, bool)> {
    if cfg!(test) {
        return Some((TEST_VOLUME_PCT, false));
    }
    // on a thread of its own: this one may have set up COM in another way
    let look = || {
        use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
        use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let speakers = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eMultimedia))
                .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
                .ok()?;
            let level = speakers.GetMasterVolumeLevelScalar().ok()?;
            Some(((level * 100.0).round() as i32, speakers.GetMute().ok()?.as_bool()))
        }
    };
    std::thread::spawn(look).join().ok().flatten()
}

/// "Mute it", "unmute": the key only flips it, so an "unmute" while there was sound took it away.
pub fn mute(quiet: bool) -> String {
    match volume_now() {
        Some((_, true)) if quiet => "It's muted already, lad.".to_string(),
        Some((now, false)) if !quiet => format!("It isn't muted, lad. The volume's at {} percent.", now),
        _ => {
            let _ = execute_pc_action("volume_mute", None, None);
            if quiet { "Muted, lad." } else { "The sound's back, lad." }.to_string()
        }
    }
}

/// Volume the unit tests pretend the PC is at, so they never touch the real mixer.
const TEST_VOLUME_PCT: i32 = 15;
/// "Turn the volume up" with no amount moves it this many percentage points.
pub const DEFAULT_VOLUME_STEP: i32 = 10;

/// Type `text` into the window in front. Right after Mimir opened an app this waits for that app to
/// reach the front, and refuses (rather than typing into whatever else is focused) if it never did.
fn type_text_into_front(text: &str, press_enter: bool) -> Value {
    let text = text.trim();
    if text.is_empty() {
        return json!({"ok": false, "error": "Nothing to type."});
    }
    let chars = text.chars().count();
    if cfg!(test) {
        return json!({"ok": true, "action": "type_text", "chars": chars, "enter": press_enter, "simulated": true});
    }
    wait_pending_focus(Duration::from_secs(12));
    let outcome = last_focus_slot().lock().unwrap().take();
    if let Some(o) = outcome.filter(|o| o.at.elapsed() < Duration::from_secs(20)) {
        if !o.focused {
            return json!({"ok": false, "error": "The app I opened did not come to the front, so I typed nothing."});
        }
        // A cold-started app shows its window before its text box is ready for keys
        let settle = Duration::from_millis(if o.fresh { 2600 } else { 700 });
        let waited = o.at.elapsed();
        if waited < settle {
            std::thread::sleep(settle - waited);
        }
    }
    send_keyboard_text(text);
    if press_enter {
        std::thread::sleep(Duration::from_millis(120));
        tap_vk_with_scan(VK_RETURN);
    }
    json!({"ok": true, "action": "type_text", "chars": chars, "enter": press_enter})
}

fn set_volume_pct(pct: i32) -> Value {
    let clamped = pct.clamp(0, 100);
    if cfg!(test) {
        return json!({"ok": true, "volume_pct": clamped, "muted": false, "simulated": true});
    }
    let script = format!(
        r#"{}
[MimirAudio]::SetVolumePct({})
[MimirAudio]::SetMute($false)
@{{ ok = $true; volume_pct = [MimirAudio]::GetVolumePct(); muted = [MimirAudio]::GetMute() }} | ConvertTo-Json -Compress
"#,
        CORE_AUDIO_PS_HEADER, clamped
    );
    match run_ps(&script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

/// Move the master volume `delta` percentage points from where it is now ("increase the volume by 5%"
/// at 15% gives 20%). Reads and writes in one PowerShell call; raising the volume also unmutes.
fn adjust_volume_pct(delta: i32) -> Value {
    let delta = delta.clamp(-100, 100);
    if cfg!(test) {
        let prev = TEST_VOLUME_PCT;
        let new = (prev + delta).clamp(0, 100);
        return json!({"ok": true, "action": "change_volume", "previous_pct": prev, "volume_pct": new, "delta": delta, "muted": false, "simulated": true});
    }
    let script = format!(
        r#"{}
$prev = [MimirAudio]::GetVolumePct()
$new = [Math]::Max(0, [Math]::Min(100, $prev + ({})))
[MimirAudio]::SetVolumePct($new)
if ({} -gt 0) {{ [MimirAudio]::SetMute($false) }}
@{{ ok = $true; action = "change_volume"; previous_pct = $prev; volume_pct = [MimirAudio]::GetVolumePct(); delta = {}; muted = [MimirAudio]::GetMute() }} | ConvertTo-Json -Compress
"#,
        CORE_AUDIO_PS_HEADER, delta, delta, delta
    );
    match run_ps(&script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

fn bluetooth_status() -> Value {
    let script = r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
$null = [Windows.Devices.Radios.Radio, Windows.System.Devices, ContentType=WindowsRuntime]
$op = [Windows.Devices.Radios.Radio]::GetRadiosAsync()
$radios = $asTask.MakeGenericMethod([System.Collections.Generic.IReadOnlyList[Windows.Devices.Radios.Radio]]).Invoke($null, @($op)).GetAwaiter().GetResult()
$bt = $radios | Where-Object { $_.Kind -eq 'Bluetooth' } | Select-Object -First 1
$devs = Get-PnpDevice -Class Bluetooth -Status OK -ErrorAction SilentlyContinue | Where-Object { $_.FriendlyName -notmatch 'Generic|Enumerator|Protocol|Attribute|Information|Adapter|RFCOMM|Service' } | Select-Object -ExpandProperty FriendlyName -Unique
[PSCustomObject]@{
    ok = $true
    radio_state = if ($bt) { $bt.State.ToString() } else { "Unknown" }
    devices = @($devs)
} | ConvertTo-Json -Compress
"#;
    match run_ps(script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

fn toggle_radio(kind: &str, enable: bool) -> Value {
    let desired = if enable { "On" } else { "Off" };
    let script = format!(
        r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]
$null = [Windows.Devices.Radios.Radio, Windows.System.Devices, ContentType=WindowsRuntime]
$op = [Windows.Devices.Radios.Radio]::GetRadiosAsync()
$radios = $asTask.MakeGenericMethod([System.Collections.Generic.IReadOnlyList[Windows.Devices.Radios.Radio]]).Invoke($null, @($op)).GetAwaiter().GetResult()
$r = $radios | Where-Object {{ $_.Kind -eq '{}' }} | Select-Object -First 1
if (-not $r) {{
    @{{ ok = $false; error = "No {} radio found" }} | ConvertTo-Json -Compress
}} else {{
    $op2 = $r.SetStateAsync([Windows.Devices.Radios.RadioState]::"{}")
    $res = $asTask.MakeGenericMethod([Windows.Devices.Radios.RadioAccessStatus]).Invoke($null, @($op2)).GetAwaiter().GetResult()
    @{{ ok = ($res.ToString() -eq 'Allowed'); kind = "{}"; state = "{}"; status = $res.ToString() }} | ConvertTo-Json -Compress
}}
"#,
        kind, kind, desired, kind, desired
    );
    match run_ps(&script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

fn wifi_status() -> Value {
    let wlan_raw = Command::new("netsh")
        .args(["wlan", "show", "interfaces"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let prof_raw = Command::new("netsh")
        .args(["wlan", "show", "profiles"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let mut state = String::from("disconnected");
    let mut ssid = String::new();
    let mut signal = String::new();
    for line in wlan_raw.lines() {
        let t = line.trim();
        if let Some((k, v)) = t.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if kl == "state" {
                state = val.to_string();
            } else if kl == "ssid" && !val.is_empty() {
                ssid = val.to_string();
            } else if kl == "signal" {
                signal = val.to_string();
            }
        }
    }
    let nets_raw = Command::new("netsh")
        .args(["wlan", "show", "networks", "mode=bssid"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let mut nearby_ssids: Vec<String> = Vec::new();
    for line in nets_raw.lines() {
        let t = line.trim();
        if t.starts_with("SSID ") {
            if let Some((_, val)) = t.split_once(':') {
                let s = val.trim();
                nearby_ssids.push(if s.is_empty() { "<Hidden>".into() } else { s.to_string() });
            }
        }
    }

    let profiles: Vec<String> = prof_raw
        .lines()
        .filter_map(|l| l.split_once("All User Profile").and_then(|(_, r)| r.split_once(':')).map(|(_, n)| n.trim().to_string()))
        .collect();

    let adapters = run_ps("Get-NetAdapter | Where-Object { $_.Status -eq 'Up' } | Select-Object Name, InterfaceDescription, LinkSpeed | ConvertTo-Json -Compress")
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(json!([]));

    json!({
        "ok": true,
        "wifi_state": state,
        "wifi_ssid": ssid,
        "wifi_signal": signal,
        "nearby_network_count": nearby_ssids.len(),
        "nearby_networks": nearby_ssids,
        "saved_profiles": profiles,
        "active_adapters": adapters,
    })
}

fn hid_status() -> Value {
    let script = r#"
$hid = Get-PnpDevice -Class HIDClass,Keyboard,Mouse,XboxComposite,Ports -Status OK -ErrorAction SilentlyContinue |
    Where-Object { $_.FriendlyName -notmatch '^Microsoft Input Configuration' } |
    Select-Object Class, FriendlyName, InstanceId |
    Select-Object -First 30
@($hid) | ConvertTo-Json -Compress
"#;
    match run_ps(script).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
        Ok(arr) => json!({"ok": true, "devices": arr}),
        Err(e) => json!({"ok": false, "error": e}),
    }
}

#[derive(Clone)]
struct WinInfo {
    hwnd: isize,
    title: String,
    exe: String,
    /// Where the program is: a game is known by it.
    path: String,
    topmost: bool,
}

/// The program a window belongs to ("brave.exe"), empty when Windows does not say.
pub fn exe_of(hwnd: isize) -> String {
    read_window_info(hwnd as HWND, false).map(|w| w.exe).unwrap_or_default()
}

fn read_window_info(hwnd: HWND, require_visible: bool) -> Option<WinInfo> {
    unsafe {
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return None;
        }
        if require_visible && IsWindowVisible(hwnd) == 0 {
            return None;
        }
        let mut title_buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = if n > 0 {
            String::from_utf16_lossy(&title_buf[..n as usize]).trim().to_string()
        } else {
            String::new()
        };
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let mut exe = String::new();
        let mut path = String::new();
        if pid != 0 {
            let hp = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !hp.is_null() {
                let mut pbuf = [0u16; 512];
                let mut plen = pbuf.len() as u32;
                if QueryFullProcessImageNameW(hp, 0, pbuf.as_mut_ptr(), &mut plen) != 0 {
                    let full = String::from_utf16_lossy(&pbuf[..plen as usize]);
                    if let Some(base) = Path::new(&full).file_name().and_then(|s| s.to_str()) {
                        exe = base.to_string();
                    }
                    path = full;
                }
                windows_sys::Win32::Foundation::CloseHandle(hp);
            }
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        Some(WinInfo {
            hwnd: hwnd as isize,
            title,
            exe,
            path,
            topmost: (ex & WS_EX_TOPMOST) != 0,
        })
    }
}

unsafe extern "system" fn enum_win_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if let Some(info) = read_window_info(hwnd, true) {
        if !info.title.is_empty() && info.title != "Program Manager" {
            let list = &mut *(lparam as *mut Vec<WinInfo>);
            list.push(info);
        }
    }
    1
}

/// Foreground context captured when the PC is idle and quiet for a spontaneous Mimir check-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdleCheckinContext {
    pub idle_secs: u64,
    pub fg_exe: String,
    pub fg_title: String,
}

static SCREEN_OFF_ACTIVE: AtomicBool = AtomicBool::new(false);
static SCREEN_OFF_INPUT_DW: AtomicU32 = AtomicU32::new(0);

fn current_last_input_dwtime() -> Option<u32> {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii) == 0 {
            None
        } else {
            Some(lii.dwTime)
        }
    }
}

fn mark_screen_turned_off() {
    if let Some(dw) = current_last_input_dwtime() {
        SCREEN_OFF_INPUT_DW.store(dw, Ordering::SeqCst);
        SCREEN_OFF_ACTIVE.store(true, Ordering::SeqCst);
    }
}

/// True while the screen was turned off via Mimir and no mouse/keyboard activity has occurred since.
fn is_screen_intentionally_off() -> bool {
    if !SCREEN_OFF_ACTIVE.load(Ordering::SeqCst) {
        return false;
    }
    if let Some(now_dw) = current_last_input_dwtime() {
        if now_dw != SCREEN_OFF_INPUT_DW.load(Ordering::SeqCst) {
            SCREEN_OFF_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        }
    }
    true
}

/// Seconds elapsed since the user's last mouse or keyboard input on Windows.
pub fn pc_idle_secs() -> u64 {
    let Some(dw) = current_last_input_dwtime() else {
        return 0;
    };
    let now_ms = unsafe { GetTickCount64() } as u32;
    (now_ms.wrapping_sub(dw) / 1000) as u64
}

fn is_foreground_fullscreen(hwnd: HWND) -> bool {
    unsafe {
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut rc) == 0 {
            return false;
        }
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        sw > 0 && sh > 0 && rc.left <= 0 && rc.top <= 0 && rc.right >= sw && rc.bottom >= sh
    }
}

/// A game is the window in front: the screen agent never clicks or types in one.
pub fn foreground_is_game() -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return false;
    }
    let Some(info) = read_window_info(hwnd, false) else { return false };
    let (el, tl) = (info.exe.to_ascii_lowercase(), info.title.to_ascii_lowercase());
    GAME_HITS.iter().any(|g| el.contains(g) || tl.contains(g))
}

const GAME_HITS: &[&str] = &[
    "valorant", "riotclient", "genshinimpact", "among us", "big walk", "cs2.exe", "dota2.exe", "fortnite",
    "league of legends", "minecraft", "gtav", "cyberpunk",
];

fn should_skip_foreground_for_idle(exe: &str, title: &str, is_fullscreen: bool) -> bool {
    let el = exe.to_ascii_lowercase();
    let tl = title.to_ascii_lowercase();
    if el == "lockapp.exe" || el == "logonui.exe" || el.ends_with(".scr") {
        return true;
    }
    if GAME_HITS.iter().any(|g| el.contains(g) || tl.contains(g)) {
        return true;
    }
    let call_hits = ["google meet", "zoom meeting", "microsoft teams", "discord"];
    if call_hits.iter().any(|c| tl.contains(c) || el.contains(c))
        || (tl.contains("whatsapp") && tl.contains("call"))
    {
        return true;
    }
    // Fullscreen apps (movies, games, presentations) shouldn't be interrupted unless it's just the desktop shell
    if is_fullscreen && el != "explorer.exe" && !el.is_empty() {
        return true;
    }
    false
}

/// True if any Windows GSMTC media session (Spotify, Brave/YouTube, VLC, etc.) is actively playing.
pub fn is_media_session_playing() -> bool {
    crate::media::is_playing()
}

/// Return foreground info if input has been idle within `[min_idle_secs, max_idle_secs]` and no
/// game, fullscreen video, call, lockscreen, or media playback is active.
pub fn check_idle_quiet_context(min_idle_secs: u64, max_idle_secs: u64) -> Option<IdleCheckinContext> {
    if is_screen_intentionally_off() {
        return None;
    }
    let idle_secs = pc_idle_secs();
    if idle_secs < min_idle_secs || idle_secs > max_idle_secs {
        return None;
    }
    let fg = unsafe { GetForegroundWindow() };
    let (fg_exe, fg_title, is_fs) = if let Some(info) = read_window_info(fg, false) {
        (info.exe, info.title, is_foreground_fullscreen(fg))
    } else {
        (String::new(), String::new(), false)
    };
    if should_skip_foreground_for_idle(&fg_exe, &fg_title, is_fs) {
        return None;
    }
    if is_media_session_playing() {
        return None;
    }
    Some(IdleCheckinContext {
        idle_secs,
        fg_exe,
        fg_title,
    })
}

fn enumerate_visible_windows() -> Vec<WinInfo> {
    let mut list: Vec<WinInfo> = Vec::new();
    unsafe {
        EnumWindows(Some(enum_win_cb), &mut list as *mut Vec<WinInfo> as LPARAM);
    }
    list
}

fn find_target_hwnd(target: &str) -> Option<WinInfo> {
    let t = target.trim().to_ascii_lowercase();
    if t.is_empty() || t == "foreground" || t == "active" || t == "current" || t == "this" {
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_null() {
            let wins = enumerate_visible_windows();
            if let Some(w) = wins.into_iter().find(|w| w.hwnd == fg as isize) {
                return Some(w);
            }
            return Some(WinInfo {
                hwnd: fg as isize,
                title: "Active Window".into(),
                exe: String::new(),
                path: String::new(),
                topmost: false,
            });
        }
    }
    let wins = enumerate_visible_windows();
    wins.into_iter().find(|w| {
        w.title.to_ascii_lowercase().contains(&t) || w.exe.to_ascii_lowercase().contains(&t)
    })
}

fn set_window_opacity(target: &str, percent: u8) -> Value {
    let pct = percent.clamp(15, 100);
    let Some(w) = find_target_hwnd(target) else {
        return json!({"ok": false, "error": format!("No visible window matching '{}'", target)});
    };
    let hwnd = w.hwnd as HWND;
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if pct >= 100 {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_LAYERED as i32));
        } else {
            let alpha = ((pct as f32 / 100.0) * 255.0).round() as u8;
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex | (WS_EX_LAYERED as i32));
            SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        }
    }
    json!({"ok": true, "window": w.title, "exe": w.exe, "opacity_pct": pct})
}

fn set_system_transparency(enable: bool) -> Value {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val_name = to_wide("EnableTransparency");
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
    if status != 0 {
        return json!({"ok": false, "error": format!("RegOpenKeyExW error {}", status)});
    }
    let dword: u32 = if enable { 1 } else { 0 };
    let rc = unsafe {
        RegSetValueExW(
            hkey,
            val_name.as_ptr(),
            0,
            REG_DWORD,
            &dword as *const u32 as *const u8,
            4,
        )
    };
    unsafe { RegCloseKey(hkey) };
    let theme_msg = to_wide("ImmersiveColorSet");
    unsafe {
        PostMessageW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, theme_msg.as_ptr() as LPARAM);
    }
    json!({"ok": rc == 0, "system_transparency": enable})
}

pub fn get_telemetry_snapshot(mimir_running: bool, mic_name: &str, last_backend: &str) -> Value {
    let mut cache = telemetry_lock().lock().unwrap();

    // Update CPU delta via Win32 GetSystemTimes
    let mut ft_idle = windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut ft_kernel = windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut ft_user = windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    if unsafe { GetSystemTimes(&mut ft_idle, &mut ft_kernel, &mut ft_user) } != 0 {
        let idle = filetime_to_u64(&ft_idle);
        let kernel = filetime_to_u64(&ft_kernel);
        let user = filetime_to_u64(&ft_user);
        if cache.prev_kernel != 0 {
            let d_idle = idle.saturating_sub(cache.prev_idle);
            let d_total = kernel.saturating_sub(cache.prev_kernel) + user.saturating_sub(cache.prev_user);
            if d_total > 0 && d_total >= d_idle {
                cache.last_cpu_pct = (((d_total - d_idle) * 100) / d_total) as i64;
            }
        }
        cache.prev_idle = idle;
        cache.prev_kernel = kernel;
        cache.prev_user = user;
    }

    // Refresh GPU stats asynchronously every 30 seconds so HTTP /status stays cool and never stalls
    let need_gpu = cache
        .last_gpu_fetch
        .map_or(true, |t| t.elapsed() >= Duration::from_secs(30));
    if need_gpu {
        cache.last_gpu_fetch = Some(Instant::now());
        std::thread::spawn(|| {
            if let Ok(out) = Command::new("nvidia-smi")
                .args([
                    "--query-gpu=power.draw,temperature.gpu,utilization.gpu",
                    "--format=csv,noheader,nounits",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if out.status.success() {
                    let s = String::from_utf8_lossy(&out.stdout);
                    let parts: Vec<&str> = s.trim().split(',').map(|x| x.trim()).collect();
                    if parts.len() >= 3 {
                        if let Ok(mut c) = telemetry_lock().lock() {
                            c.gpu_power_w = parts[0].parse().unwrap_or(c.gpu_power_w);
                            c.gpu_temp_c = parts[1].parse().unwrap_or(c.gpu_temp_c);
                            c.gpu_usage = parts[2].parse().unwrap_or(c.gpu_usage);
                        }
                    }
                }
            }
        });
    }

    let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let mem_ok = unsafe { GlobalMemoryStatusEx(&mut mem) } != 0;
    let total_gb = if mem_ok { mem.ullTotalPhys as f64 / 1073741824.0 } else { 0.0 };
    let free_gb = if mem_ok { mem.ullAvailPhys as f64 / 1073741824.0 } else { 0.0 };
    let used_gb = (total_gb - free_gb).max(0.0);
    let ram_pct = if mem_ok { mem.dwMemoryLoad } else { 0 };

    let up_sec = unsafe { GetTickCount64() } / 1000;
    let days = up_sec / 86400;
    let hours = (up_sec % 86400) / 3600;
    let mins = (up_sec % 3600) / 60;
    let uptime = if days > 0 {
        format!("{}d {}h {}m", days, hours, mins)
    } else {
        format!("{}h {}m", hours, mins)
    };

    json!({
        "ok": true,
        "online": true,
        "assistant": "Mimir",
        "wake_word": "Hey Mimir",
        "engine": "rust-vosk",
        "host": crate::personal::get().pc_name,
        "cpu_usage": cache.last_cpu_pct,
        "ram_usage": ram_pct,
        "ram_used_gb": (used_gb * 100.0).round() / 100.0,
        "ram_free_gb": (free_gb * 100.0).round() / 100.0,
        "ram_total_gb": (total_gb * 100.0).round() / 100.0,
        "gpu_power_w": (cache.gpu_power_w * 10.0).round() / 10.0,
        "gpu_temp_c": (cache.gpu_temp_c * 10.0).round() / 10.0,
        "gpu_usage": cache.gpu_usage,
        "mimir_voice": mimir_running,
        "last_backend": last_backend,
        "mic": mic_name,
        "uptime": uptime,
    })
}

/// The programs closed by their file name, by the name he says. Any other one is asked to close through its windows.
fn closable(name: &str) -> Option<&'static str> {
    Some(match name {
        "brave" | "browser" | "brave_browser" => "brave.exe",
        "chrome" | "google_chrome" => "chrome.exe",
        "discord" => "Discord.exe",
        "spotify" => "Spotify.exe",
        "vlc" => "vlc.exe",
        "notepad" => "notepad.exe",
        "calculator" | "calc" => "CalculatorApp.exe",
        "paint" => "mspaint.exe",
        _ => return None,
    })
}

/// "Close Spotify.", "quit the browser please", "you can close Antigravity": the program, when the whole sentence is that.
/// The chat model answered "Understood." and closed nothing (22 Dec). `norm` is lower case without punctuation.
fn close_request(norm: &str) -> Option<String> {
    let mut w: Vec<&str> = norm.split_whitespace().collect();
    if matches!(w[..], ["i", "told" | "asked" | "want" | "need", "you", "to", ..]) {
        w.drain(..4);
    }
    while matches!(
        w.first(),
        Some(&("please" | "can" | "could" | "would" | "you" | "hey" | "mimir" | "just" | "now" | "okay" | "ok" | "and" | "also" | "then" | "may" | "should"))
    ) {
        w.remove(0);
    }
    match w[..] {
        ["close" | "quit" | "exit" | "kill", ..] => w.remove(0),
        ["shut", "down", _, ..] => {
            w.remove(0);
            w.remove(0)
        }
        _ => return None,
    };
    while matches!(w.first(), Some(&("the" | "my" | "down"))) {
        w.remove(0);
    }
    while matches!(
        w.last(),
        Some(&("please" | "now" | "app" | "application" | "completely" | "fully" | "entirely" | "properly" | "down" | "for" | "me" | "bro" | "man" | "lad"))
    ) {
        w.pop();
    }
    if closable(&w.join("_")).is_some() {
        return Some(w.join(" "));
    }
    // other things one closes, and "shut down the computer"
    const NOT_APPS: &[&str] = &[
        "door", "doors", "window", "windows", "tab", "tabs", "eyes", "light", "lights", "it", "this", "that", "everything", "all", "menu",
        "popup", "curtain", "curtains", "gate", "mouth", "file", "files", "folder", "folders", "pc", "computer", "system", "server",
        "laptop", "one", "them", "account", "session", "mimir", "mode", "game", "games", "apps", "app",
    ];
    if w.is_empty() || w.len() > 4 || w.iter().any(|x| NOT_APPS.contains(x)) && !is_explorer_name(&w.join(" ")) {
        return None;
    }
    let name = w.join(" ");
    let known = !windows_of(&name).is_empty() || knows_app(&name);
    known.then_some(name)
}

fn is_explorer_name(name: &str) -> bool {
    matches!(name, "explorer" | "file explorer" | "file manager" | "windows explorer" | "the file explorer")
}

/// The windows of the program called `name`: by its file ("Antigravity.exe") or by what its title ends with ("notes -
/// Antigravity"), which a browser page about it does not.
fn windows_of(name: &str) -> Vec<WinInfo> {
    let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let name = match as_installed(name) {
        "terminal" => "windows terminal",
        n if CLAUDE_ALIASES.contains(&n) => "claude",
        n => n,
    };
    let asked = plain(name);
    if asked.len() < 3 || cfg!(test) && !name.starts_with("live ") {
        return Vec::new();
    }
    let (name, asked) = if cfg!(test) { (&name[5..], plain(&name[5..])) } else { (name, asked) };
    let file = |p: &str| Path::new(p).file_name().and_then(|f| f.to_str()).map(str::to_lowercase).unwrap_or_default();
    // "vs code" is "Code.exe"; a site ("youtube") is a page in the browser, not the browser
    let curated = collect_curated_apps();
    let its_file = curated.get(name).filter(|(_, args)| args.is_none()).map(|(exe, _)| file(exe)).filter(|f| f.ends_with(".exe") && f != "explorer.exe");
    enumerate_visible_windows()
        .into_iter()
        .filter(|w| {
            let exe = w.exe.to_lowercase();
            if is_explorer_name(name) {
                return class_of(w.hwnd) == "CabinetWClass";
            }
            if exe.starts_with("mimir") || exe == "explorer.exe" {
                return false;
            }
            let ends_with = w.title.rsplit(" - ").next().map(plain).unwrap_or_default();
            its_file.as_deref() == Some(exe.as_str()) || plain(exe.trim_end_matches(".exe")) == asked || ends_with == asked
        })
        .collect()
}

/// "Switch to Claude": its window in front, or the app opened when it has none and he can have meant nothing else
/// (`sure`). What to say, and whether to say it aloud; None when there is no such window or app.
pub fn switch_to(name: &str, sure: bool) -> Option<(String, bool)> {
    let low = name.to_lowercase();
    let name = crate::speech::canonical_app_name(&low).unwrap_or(&low);
    if let Some(w) = windows_of(name).first() {
        to_the_front(w);
        return Some((format!("Switched to {}", display_app_name(name)), false));
    }
    if !sure || !knows_app(name) {
        return None;
    }
    let res = execute_pc_action("open_app", Some(name), None);
    (res["ok"].as_bool() == Some(true)).then(|| (format!("Opening {} on your PC.", display_app_name(res["launched"].as_str().unwrap_or(name))), true))
}

fn to_the_front(w: &WinInfo) -> bool {
    let there = force_foreground(w.hwnd);
    crate::log(&format!("Window \u{201c}{}\u{201d} to the front: {}", w.title.chars().take(60).collect::<String>(), if there { "done" } else { "Windows did not let it" }));
    there
}

/// "... in the Claude app": a window of that program in front, before something in it is pressed. Whether one is; None
/// when it has no window.
pub fn bring_to_front(name: &str) -> Option<bool> {
    let low = name.to_lowercase();
    let windows = windows_of(crate::speech::canonical_app_name(&low).unwrap_or(&low));
    let first = windows.first()?;
    if windows.iter().any(|w| is_foreground(w.hwnd as HWND)) {
        return Some(true);
    }
    let there = to_the_front(first);
    if there {
        // time to draw itself, and to tell Windows what is on it
        std::thread::sleep(Duration::from_millis(350));
    }
    Some(there)
}

/// The windows of a program that is open while a test runs, and their titles.
#[cfg(test)]
pub fn windows_called(name: &str) -> Vec<(isize, String)> {
    windows_of(&format!("live {}", name)).into_iter().map(|w| (w.hwnd, w.title)).collect()
}

fn class_of(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd as HWND, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A game by where it is installed, by the engine its window comes from, or by name.
fn is_game(path: &str, class: &str, title: &str) -> bool {
    const PLACES: &[&str] = &[
        "\\steamapps\\common\\", "\\riot games\\", "\\xboxgames\\", "\\gog games\\", "\\gog galaxy\\games\\", "\\ea games\\",
        "\\origin games\\", "\\rockstar games\\", "\\ubisoft game launcher\\games\\", "\\hoyoplay\\", "\\games\\",
    ];
    let (p, t) = (path.to_lowercase(), title.to_lowercase());
    PLACES.iter().any(|g| p.contains(g))
        || (p.contains("\\epic games\\") && !p.contains("\\launcher\\"))
        || ["unrealwindow", "unitywndclass", "valve001", "sdl_app"].contains(&class.to_lowercase().as_str())
        || GAME_HITS.iter().any(|g| p.contains(g) || t.starts_with(g.trim_end_matches(".exe")))
}

/// The list Windows keeps of the games it has seen here, wherever they are: one sat in its maker's folder under Program
/// Files, emulators under Downloads. The file name decides, as some games get a new folder with every update.
fn windows_lists_as_game(path: &str) -> bool {
    let file = |p: &str| p.rsplit('\\').next().unwrap_or(p).to_lowercase();
    !path.is_empty() && games_seen_by_windows().iter().any(|g| file(g) == file(path))
}

fn games_seen_by_windows() -> Vec<String> {
    use std::ptr::{null, null_mut};
    let (list, value) = (to_wide(r"System\GameConfigStore\Children"), to_wide("MatchedExeFullPath"));
    let mut found = Vec::new();
    let mut key: HKEY = null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, list.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
        return found;
    }
    for i in 0..2000 {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        if unsafe { RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut()) } != 0 {
            break;
        }
        let mut path = [0u16; 1024];
        let mut bytes = std::mem::size_of_val(&path) as u32;
        let got = unsafe { RegGetValueW(key, name.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), path.as_mut_ptr().cast(), &mut bytes) };
        if got == 0 {
            found.push(String::from_utf16_lossy(&path[..path.iter().position(|c| *c == 0).unwrap_or(path.len())]));
        }
    }
    unsafe { RegCloseKey(key) };
    found
}

/// "Close YouTube": a page in a browser, so its tab is closed, if it is the one in front. None: no site.
fn close_page(name: &str) -> Option<Value> {
    let in_browser = |a: &Option<String>| a.as_deref().is_some_and(|a| a.starts_with("http"));
    let shown = known_site(name).map(|(shown, _)| shown.trim_end_matches(" Web").to_string());
    if shown.is_none() && !collect_curated_apps().get(name).is_some_and(|(_, args)| in_browser(args)) {
        return None;
    }
    let front = read_window_info(unsafe { GetForegroundWindow() }, false);
    if !front.is_some_and(|w| shows_page(&w.exe, &w.title, name, shown.as_deref())) {
        return Some(json!({"ok": false, "not_in_front": true, "error": "Its page is not the tab in front, and only that one can be closed."}));
    }
    Some(match crate::keys::combo_from_spec("ctrl+w") {
        Ok(c) => {
            crate::keys::press_combo(&c);
            json!({"ok": true, "closed": name, "tab": true})
        }
        Err(e) => json!({"ok": false, "error": e}),
    })
}

const BROWSERS: &[&str] = &["brave.exe", "chrome.exe", "msedge.exe", "firefox.exe", "opera.exe", "vivaldi.exe"];

/// The window is a browser with the page called `name` (or as the site calls itself) in front.
fn shows_page(exe: &str, title: &str, name: &str, shown: Option<&str>) -> bool {
    let words = |s: &str| {
        let w: Vec<String> = s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect();
        format!(" {} ", w.join(" "))
    };
    let title = words(title);
    BROWSERS.contains(&exe.to_lowercase().as_str()) && (title.contains(&words(name)) || shown.is_some_and(|s| title.contains(&words(s))))
}

/// Asks the windows of a program to close, as with the X in their corner, so it can still offer to save. Never a game:
/// the user's rule.
fn close_windows_of(name: &str) -> Value {
    let game = json!({"ok": false, "game": true, "error": "That is a game, and games are never closed."});
    if GAME_HITS.iter().any(|g| g.trim_end_matches(".exe") == name.to_lowercase()) || is_listed_game(name) {
        return game;
    }
    if cfg!(test) && !name.starts_with("live ") {
        return json!({"ok": knows_app(name), "closed": name, "simulated": true});
    }
    let wins = windows_of(name);
    // a program Windows tells nothing about guards itself, as games with an anti-cheat do
    if wins.iter().any(|w| w.path.is_empty() || is_game(&w.path, &class_of(w.hwnd), &w.title) || windows_lists_as_game(&w.path)) {
        return game;
    }
    if wins.is_empty() {
        return close_page(name).unwrap_or_else(|| json!({"ok": false, "not_running": true, "error": format!("{} has no window open.", name)}));
    }
    ask_to_close(&wins, name)
}

/// As with the X in their corner, and whether they went.
fn ask_to_close(wins: &[WinInfo], name: &str) -> Value {
    for w in wins {
        unsafe { PostMessageW(w.hwnd as HWND, WM_CLOSE, 0, 0) };
    }
    let open = |w: &WinInfo| unsafe { IsWindow(w.hwnd as HWND) != 0 && IsWindowVisible(w.hwnd as HWND) != 0 };
    let t0 = Instant::now();
    while wins.iter().any(open) && t0.elapsed() < Duration::from_millis(2500) {
        std::thread::sleep(Duration::from_millis(60));
    }
    let asks = wins.iter().any(open);
    crate::log(&format!("Asked {} window(s) of {} to close{}", wins.len(), name, if asks { ", still open" } else { "" }));
    json!({"ok": !asks, "closed": name, "asks": asks, "error": if asks { "It is still open; it may be asking something first, such as whether to save." } else { "" }})
}

/// "Close this window": the one in front. `tab`: only "this" was said, and in a browser that is the page, not all of them.
/// Never a game, and nothing of Windows' own (the desktop, the taskbar, the start menu).
fn close_front(tab: bool) -> Value {
    const WINDOWS_OWN: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Windows.UI.Core.CoreWindow", "XamlExplorerHostIslandWindow"];
    let front = read_window_info(unsafe { GetForegroundWindow() }, true).filter(|w| {
        !WINDOWS_OWN.contains(&class_of(w.hwnd).as_str()) && !w.exe.to_lowercase().starts_with("mimir")
    });
    let Some(w) = front else { return json!({"ok": false, "nothing": true, "error": "No window is in front."}) };
    let name = crate::screen::app_label(&w.title);
    if w.path.is_empty() || is_game(&w.path, &class_of(w.hwnd), &w.title) || windows_lists_as_game(&w.path) {
        return json!({"ok": false, "game": true, "closed": name, "error": "That is a game, and games are never closed."});
    }
    if tab && BROWSERS.contains(&w.exe.to_lowercase().as_str()) {
        return match crate::keys::combo_from_spec("ctrl+w") {
            Ok(c) => {
                crate::keys::press_combo(&c);
                json!({"ok": true, "closed": "the tab", "tab": true})
            }
            Err(e) => json!({"ok": false, "closed": name, "error": e}),
        };
    }
    ask_to_close(&[w], &name)
}

/// Win+Print Screen: Windows takes the picture and saves it. That it did shows in the folder, where a new file lies then.
fn screenshot() -> Value {
    let newest = || {
        let files = std::fs::read_dir(crate::files::screenshots_folder().ok()?).ok()?;
        files.flatten().filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path()))).max()
    };
    let before = newest();
    let _no_pill = crate::overlay::OutOfCapture::new();
    unsafe {
        keybd_event(VK_LWIN as u8, 0, 0, 0);
        keybd_event(VK_SNAPSHOT as u8, 0, KEYEVENTF_EXTENDEDKEY, 0);
        keybd_event(VK_SNAPSHOT as u8, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN as u8, 0, KEYEVENTF_KEYUP, 0);
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(100));
        if let Some((_, file)) = newest().filter(|n| before.as_ref() != Some(n)) {
            return json!({"ok": true, "action": "screenshot", "saved": file.to_string_lossy()});
        }
    }
    json!({"ok": false, "error": "Windows saved no new picture in the Screenshots folder."})
}

/// Sleep and log-out wait until Mimir has said so; "cancel" meanwhile counts this up.
static LEAVING: AtomicU32 = AtomicU32::new(0);

fn leave_soon(action: &str, go: impl FnOnce() + Send + 'static) -> Value {
    const AFTER: Duration = Duration::from_secs(6);
    let mine = LEAVING.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(AFTER);
        if LEAVING.load(Ordering::SeqCst) == mine {
            go();
        }
    });
    json!({"ok": true, "action": action, "delay_seconds": AFTER.as_secs()})
}

/// Windows' own call to sleep: (hibernate, force, no wake-ups).
type Suspend = unsafe extern "system" fn(u8, u8, u8) -> u8;

fn suspend_call() -> Option<Suspend> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let dll = LoadLibraryW(to_wide("powrprof.dll").as_ptr());
        if dll.is_null() {
            return None;
        }
        GetProcAddress(dll, c"SetSuspendState".as_ptr() as *const u8).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Suspend>(f))
    }
}

/// `name` is a Steam game or one of the games in the list of apps.
fn is_listed_game(name: &str) -> bool {
    let name = name.to_lowercase();
    collect_curated_apps()
        .get(&name)
        .is_some_and(|(exe, args)| exe.starts_with("steam://rungameid") || (args.is_none() && is_game(exe, "", "")))
}

/// Tests do nothing to this PC: what would be done is noted here, and what nothing else holds back is answered.
#[cfg(test)]
pub(crate) mod in_tests {
    use serde_json::{json, Value};
    use std::cell::RefCell;

    thread_local!(static DONE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });

    pub fn instead(act: &str, tgt: &str, val: &str) -> Option<Value> {
        DONE.with(|d| d.borrow_mut().push([act, tgt, val].join(" ").trim().to_string()));
        const REAL: &[&str] = &[
            "show_desktop", "minimize_all", "lock_screen", "lock_pc", "lock", "shutdown", "restart", "cancel_shutdown",
            "abort_shutdown", "bluetooth_on", "bluetooth_enable", "bluetooth_off", "bluetooth_disable", "wifi_on",
            "wifi_enable", "wifi_off", "wifi_disable", "wifi_connect", "wifi_disconnect", "set_audio_device",
            "switch_audio_device", "set_window_transparency", "system_transparency", "pin_window", "always_on_top",
            "focus_window", "minimize_window", "maximize_window", "create_restore_point", "make_restore_point",
            "restore_point", "sleep_pc", "log_out", "close_front", "screenshot",
        ];
        REAL.contains(&act).then(|| json!({"ok": true, "action": act, "simulated": true}))
    }

    /// What was asked of the PC since the last call.
    pub fn take() -> Vec<String> {
        DONE.with(|d| d.take())
    }
}

pub fn execute_pc_action(action: &str, target: Option<&str>, value: Option<&str>) -> Value {
    let act = action.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let tgt = target.unwrap_or("").trim();
    let val = value.unwrap_or("").trim();
    #[cfg(test)]
    if let Some(done) = in_tests::instead(&act, tgt, val) {
        return done;
    }

    match act.as_str() {
        "list_apps" => {
            let curated = collect_curated_apps();
            let mut names: Vec<String> = curated.keys().cloned().collect();
            if let Ok(out) = run_ps("Get-StartApps | Select-Object -ExpandProperty Name") {
                for line in out.lines().take(50) {
                    let s = line.trim();
                    if !s.is_empty() && !s.to_ascii_lowercase().contains("uninstall") {
                        names.push(s.to_string());
                    }
                }
            }
            names.truncate(65);
            json!({"ok": true, "apps_and_games": names})
        }
        "open_app" => {
            if tgt.is_empty() {
                return json!({"ok": false, "error": "Specify which app or game to open."});
            }
            // a misheard name ("anti-revity", "spotty") opens the app it stands for
            let tgt = crate::speech::canonical_app_name(tgt).unwrap_or(tgt);
            let norm = tgt.to_ascii_lowercase();
            let tgt = if as_installed(&norm) == norm { tgt } else { as_installed(&norm) };
            let norm = tgt.to_ascii_lowercase();
            let curated = collect_curated_apps();

            let is_resume = val == "resume" || val == "play";
            if norm == "spotify" && is_resume {
                // Opens (or fronts) Spotify and plays through its media session, never toggling a pause
                spawn_spotify_resume(true);
                return json!({"ok": true, "action": "open_app", "launched": "spotify", "resume": true});
            }

            // a page or a file to open with it, never an option for the program
            let one = one_argument(val);
            let app_arg = if !val.is_empty()
                && (val.starts_with("http") || val.contains('.'))
                && !val.starts_with(['-', '/'])
                && !local_path(val).is_some_and(|p| crate::files::runs_code(&p))
                && !is_resume
            {
                Some(one.as_str())
            } else {
                None
            };

            // before an app of nearly that name: the Jellyfin server has an icon of its own
            if let Some((name, url)) = own_site(&norm).filter(|_| app_arg.is_none()) {
                return match open_url_in_brave(url) {
                    Ok(()) => json!({"ok": true, "action": "open_app", "launched": name, "url": url}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            if let Some((exe, default_args)) = curated.get(&norm) {
                let args_to_pass = app_arg.or(default_args.as_deref());
                let hint = focus_hint_for(&norm, exe, args_to_pass);
                return match launch_foreground(exe, args_to_pass, hint) {
                    Ok(()) => json!({"ok": true, "action": "open_app", "launched": tgt}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            let installed = |l: Arc<String>| l.lines().filter_map(|l| l.split('\t').next()).any(|n| same_app(n, &norm));
            if let Some((name, url)) = known_site(&norm).filter(|_| !start_apps_listing().is_some_and(installed)) {
                return match open_url_in_brave(url) {
                    Ok(()) => json!({"ok": true, "action": "open_app", "launched": name, "url": url}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            if let Some((name, (exe, default_args))) = curated.iter().find(|(k, _)| k.contains(&norm)) {
                let args_to_pass = app_arg.or(default_args.as_deref());
                let hint = focus_hint_for(name, exe, args_to_pass);
                return match launch_foreground(exe, args_to_pass, hint) {
                    Ok(()) => json!({"ok": true, "action": "open_app", "launched": name}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            if let Some((name, appid)) = find_start_app(tgt) {
                return match launch_start_appid(&appid, &name) {
                    Ok(()) => json!({"ok": true, "action": "open_app", "launched": name}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            if tgt.contains('.') || tgt.starts_with("http") {
                let mut url = tgt.to_string();
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    url = format!("https://{}", url);
                }
                return match open_url_in_brave(&url) {
                    Ok(()) => json!({"ok": true, "action": "open_url", "url": url}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            // installed since the lists were made? The next try finds it
            look_up_apps_soon();
            json!({"ok": false, "error": format!("No installed game or app matching '{}' found.", tgt)})
        }
        "close_app" => {
            // User rule: NEVER close games!
            let tgt = crate::speech::canonical_app_name(tgt).unwrap_or(tgt);
            let norm = tgt.to_ascii_lowercase().replace(['-', ' '], "_");
            let Some(proc_name) = closable(&norm) else {
                return close_windows_of(&norm.replace('_', " "));
            };
            if cfg!(test) {
                return json!({"ok": true, "closed": proc_name, "simulated": true});
            }
            // Spotify and Discord only hide when their window is closed, and the calculator has nothing to lose. The
            // others are asked to close, as with the X: Notepad and Paint can still offer to save.
            let force = matches!(proc_name, "Spotify.exe" | "Discord.exe" | "CalculatorApp.exe");
            let mut cmd = Command::new("taskkill");
            cmd.args(["/IM", proc_name]);
            if force {
                cmd.arg("/F");
            }
            match cmd.creation_flags(CREATE_NO_WINDOW).output() {
                // the browsers' helper processes have no window and say no, which does not matter
                Ok(o) if o.status.success() || String::from_utf8_lossy(&o.stdout).contains("SUCCESS") => {
                    json!({"ok": true, "closed": proc_name})
                }
                Ok(o) if o.status.code() == Some(128) => json!({"ok": false, "not_running": true, "error": format!("{} isn't running.", tgt)}),
                Ok(o) => json!({"ok": false, "error": String::from_utf8_lossy(&o.stderr).trim().to_string()}),
                Err(e) => json!({"ok": false, "error": e.to_string()}),
            }
        }
        "open_url" => {
            if let Some(path) = local_path(tgt) {
                if crate::files::runs_code(&path) {
                    return json!({"ok": false, "error": "That is a program, not a page or a folder. Mimir only starts installed apps, by name."});
                }
                return match open_in_explorer(&path) {
                    Ok(()) => json!({"ok": true, "action": "open_folder", "path": path}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
            }
            let mut url = tgt.to_string();
            if !url.starts_with("http://") && !url.starts_with("https://") {
                url = format!("https://{}", url);
            }
            let res = open_url_in_brave(&url);
            if val == "play" || val == "resume" {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(2500));
                    tap_vk(VK_MEDIA_PLAY_PAUSE, 1);
                });
            }
            match res {
                Ok(()) => json!({"ok": true, "action": "open_url", "url": url}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        "web_search" | "google_search" => {
            if tgt.is_empty() {
                return json!({"ok": false, "error": "Empty search query."});
            }
            let url = format!("https://www.google.com/search?q={}", url_encode(tgt));
            match open_url_in_brave(&url) {
                Ok(()) => json!({"ok": true, "action": "web_search", "query": tgt}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        "youtube_search" => {
            if tgt.is_empty() {
                return json!({"ok": false, "error": "Empty YouTube query."});
            }
            let url = format!("https://www.youtube.com/results?search_query={}", url_encode(tgt));
            let res = open_url_in_brave(&url);
            if val == "play" || val == "resume" {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(2500));
                    tap_vk(VK_MEDIA_PLAY_PAUSE, 1);
                });
            }
            match res {
                Ok(()) => json!({"ok": true, "action": "youtube_search", "query": tgt, "url": url}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        "youtube_play" => {
            if tgt.is_empty() {
                return json!({"ok": false, "error": "Empty YouTube song or video query."});
            }
            let (url, direct_watch) = resolve_youtube_top_video_url(tgt);
            let res = if cfg!(test) { Ok(()) } else { open_url_in_brave(&url) };
            match res {
                Ok(()) => json!({"ok": true, "action": "youtube_play", "query": tgt, "url": url, "direct_watch": direct_watch}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        "spotify_play" => {
            if tgt.is_empty() {
                return json!({"ok": false, "error": "Empty Spotify song query."});
            }
            spawn_spotify_search_and_play(tgt.to_string());
            json!({"ok": true, "action": "spotify_play", "query": tgt})
        }
        "audio_status" | "list_audio_devices" => audio_status(),
        "set_audio_device" | "switch_audio_device" => {
            let dev = if !tgt.is_empty() { tgt } else { val };
            set_audio_device(dev)
        }
        "set_volume" => {
            let num_str = if !val.is_empty() { val } else { tgt };
            let pct: i32 = num_str.trim_end_matches('%').trim().parse().unwrap_or(-1);
            if !(0..=100).contains(&pct) {
                return json!({"ok": false, "error": "Specify volume percentage from 0 to 100."});
            }
            set_volume_pct(pct)
        }
        "volume_mute" | "mute" | "unmute" => {
            tap_vk(VK_VOLUME_MUTE, 1);
            json!({"ok": true, "action": "volume_mute"})
        }
        // Relative changes in percentage points of the current level: "up by 5" at 15% gives 20%
        "volume_up" | "volume_down" | "change_volume" => {
            let num_str = if !val.is_empty() { val } else { tgt };
            let parsed: Option<i32> = num_str.trim_end_matches('%').trim().parse().ok();
            let delta = match act.as_str() {
                "volume_up" => parsed.map_or(DEFAULT_VOLUME_STEP, |d| d.abs()),
                "volume_down" => -parsed.map_or(DEFAULT_VOLUME_STEP, |d| d.abs()),
                _ => match parsed {
                    Some(d) if d != 0 => d,
                    _ => return json!({"ok": false, "error": "Give the change in percentage points, like +5 or -10."}),
                },
            };
            adjust_volume_pct(delta)
        }
        "type_text" => {
            // target = the text; value "enter" also presses Enter afterwards
            if !tgt.is_empty() {
                let enter = matches!(val.to_ascii_lowercase().as_str(), "enter" | "send" | "true" | "yes");
                type_text_into_front(tgt, enter)
            } else {
                type_text_into_front(val, false)
            }
        }
        "press_enter" => {
            if !cfg!(test) {
                tap_vk_with_scan(VK_RETURN);
            }
            json!({"ok": true, "action": "press_enter"})
        }
        "media_play_pause" | "play_pause" => player(&act, Cmd::Toggle, tgt),
        "media_resume" | "media_play" => player(&act, Cmd::Play, tgt),
        "media_pause" | "media_stop" => player(&act, Cmd::Pause, tgt),
        "media_next" | "next_track" => player(&act, Cmd::Next, tgt),
        "media_prev" | "previous_track" => player(&act, Cmd::Previous, tgt),
        "bluetooth_status" => bluetooth_status(),
        "bluetooth_on" | "bluetooth_enable" => toggle_radio("Bluetooth", true),
        "bluetooth_off" | "bluetooth_disable" => toggle_radio("Bluetooth", false),
        "wifi_status" => wifi_status(),
        "wifi_on" | "wifi_enable" => toggle_radio("WiFi", true),
        "wifi_off" | "wifi_disable" => toggle_radio("WiFi", false),
        "wifi_connect" => {
            let ssid = if !tgt.is_empty() { tgt } else { val };
            if ssid.is_empty() {
                return json!({"ok": false, "error": "Specify saved Wi-Fi SSID."});
            }
            match Command::new("netsh")
                .args(["wlan", "connect", &format!("name={}", ssid)])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                Ok(o) => json!({"ok": o.status.success(), "output": String::from_utf8_lossy(&o.stdout).trim()}),
                Err(e) => json!({"ok": false, "error": e.to_string()}),
            }
        }
        "wifi_disconnect" => {
            match Command::new("netsh")
                .args(["wlan", "disconnect"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                Ok(o) => json!({"ok": o.status.success(), "output": String::from_utf8_lossy(&o.stdout).trim()}),
                Err(e) => json!({"ok": false, "error": e.to_string()}),
            }
        }
        "hid_status" | "usb_devices" => hid_status(),
        "list_windows" => {
            let list: Vec<Value> = enumerate_visible_windows()
                .into_iter()
                .take(25)
                .map(|w| json!({"title": w.title, "exe": w.exe, "topmost": w.topmost}))
                .collect();
            json!({"ok": true, "windows": list})
        }
        "set_window_transparency" => {
            let pct: u8 = if !val.is_empty() { val } else { "75" }
                .trim_end_matches('%')
                .trim()
                .parse()
                .unwrap_or(75);
            set_window_opacity(if tgt.is_empty() { "foreground" } else { tgt }, pct)
        }
        "system_transparency" => {
            let on = !matches!(val.to_ascii_lowercase().as_str(), "off" | "false" | "0" | "disable");
            set_system_transparency(on)
        }
        "pin_window" | "always_on_top" => {
            let Some(w) = find_target_hwnd(tgt) else {
                return json!({"ok": false, "error": format!("No window matching '{}'", tgt)});
            };
            let enable = !matches!(val.to_ascii_lowercase().as_str(), "off" | "false" | "0" | "unpin");
            unsafe {
                SetWindowPos(
                    w.hwnd as HWND,
                    if enable { HWND_TOPMOST } else { HWND_NOTOPMOST },
                    0, 0, 0, 0,
                    SWP_NOMOVE | SWP_NOSIZE,
                );
            }
            json!({"ok": true, "window": w.title, "always_on_top": enable})
        }
        "focus_window" => {
            let Some(w) = find_target_hwnd(tgt) else {
                return json!({"ok": false, "error": format!("No window matching '{}'", tgt)});
            };
            unsafe {
                ShowWindow(w.hwnd as HWND, SW_RESTORE);
                SetForegroundWindow(w.hwnd as HWND);
            }
            json!({"ok": true, "focused": w.title})
        }
        "minimize_window" => {
            let Some(w) = find_target_hwnd(tgt) else {
                return json!({"ok": false, "error": format!("No window matching '{}'", tgt)});
            };
            unsafe { ShowWindow(w.hwnd as HWND, SW_MINIMIZE) };
            json!({"ok": true, "minimized": w.title})
        }
        "maximize_window" => {
            let Some(w) = find_target_hwnd(tgt) else {
                return json!({"ok": false, "error": format!("No window matching '{}'", tgt)});
            };
            unsafe { ShowWindow(w.hwnd as HWND, SW_MAXIMIZE) };
            json!({"ok": true, "maximized": w.title})
        }
        "show_desktop" | "minimize_all" => {
            tap_win_combo(b'D');
            json!({"ok": true, "action": "show_desktop"})
        }
        "lock_screen" | "lock_pc" | "lock" => {
            let ok = unsafe { LockWorkStation() } != 0;
            json!({"ok": ok, "action": "lock_screen"})
        }
        "screen_off" | "monitor_off" | "display_off" => {
            if !cfg!(test) {
                mark_screen_turned_off();
                // Wait briefly so trailing speech/status updates settle before DPMS puts the display to sleep;
                // Windows automatically wakes the monitor on the next mouse movement or key press.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(300));
                    unsafe {
                        PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2);
                    }
                });
            }
            json!({"ok": true, "action": "screen_off"})
        }
        "screen_on" | "monitor_on" | "display_on" => {
            if !cfg!(test) {
                // a nudge of the mouse is what wakes it, as by hand
                unsafe {
                    mouse_event(MOUSEEVENTF_MOVE, 1, 0, 0, 0);
                    std::thread::sleep(Duration::from_millis(30));
                    mouse_event(MOUSEEVENTF_MOVE, -1, 0, 0, 0);
                }
            }
            json!({"ok": true, "action": "screen_on"})
        }
        "shutdown" => {
            let _ = Command::new("shutdown.exe")
                .args(["/s", "/t", "30", "/c", "Mimir scheduled PC shutdown in 30 seconds."])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            json!({"ok": true, "action": "shutdown", "delay_seconds": 30})
        }
        "restart" => {
            let _ = Command::new("shutdown.exe")
                .args(["/r", "/t", "30", "/c", "Mimir scheduled PC restart in 30 seconds."])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            json!({"ok": true, "action": "restart", "delay_seconds": 30})
        }
        // not hibernation, nothing forced, and the network may still wake it
        "sleep_pc" => match suspend_call() {
            Some(sleep) => leave_soon("sleep_pc", move || {
                unsafe { sleep(0, 0, 0) };
            }),
            None => json!({"ok": false, "error": "Windows' call for sleep is missing."}),
        },
        "log_out" => leave_soon("log_out", || {
            let _ = Command::new("shutdown.exe").arg("/l").creation_flags(CREATE_NO_WINDOW).spawn();
        }),
        "close_front" => close_front(tgt == "tab"),
        "screenshot" => screenshot(),
        "cancel_shutdown" | "abort_shutdown" => {
            LEAVING.fetch_add(1, Ordering::SeqCst);
            let ok = Command::new("shutdown.exe")
                .args(["/a"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            json!({"ok": ok, "action": "cancel_shutdown"})
        }
        "pc_stats" | "system_stats" => {
            let mut base = get_telemetry_snapshot(true, "", "");
            if let Ok(disks_json) = run_ps("Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Used -ne $null } | Select-Object Name, @{n='free_gb';e={[math]::Round($_.Free/1GB,1)}}, @{n='used_gb';e={[math]::Round($_.Used/1GB,1)}} | ConvertTo-Json -Compress") {
                if let Ok(dv) = serde_json::from_str::<Value>(&disks_json) {
                    base["disks"] = dv;
                }
            }
            base
        }
        "create_restore_point" | "make_restore_point" | "restore_point" => {
            create_windows_restore_point()
        }
        _ => json!({"ok": false, "error": format!("Unsupported pc_control action '{}'", action)}),
    }
}

pub fn create_windows_restore_point() -> Value {
    let ts_full = crate::ha::HaClient::now_ist_string();
    let desc = if let Some(rest) = tgt_override_clean(&ts_full) {
        format!("Reminder {}", rest)
    } else {
        format!("Reminder {}", ts_full)
    };
    let tmp = std::env::temp_dir();
    let status_path = tmp.join("mimir_create_restore_status.txt");
    let _ = std::fs::remove_file(&status_path);

    let safe_desc = desc.replace('\'', "''");
    let safe_status = status_path.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'Stop'\ntry {{\n  Enable-ComputerRestore -Drive 'C:\\' -ErrorAction SilentlyContinue\n  Checkpoint-Computer -Description '{d}' -RestorePointType 'MODIFY_SETTINGS'\n  Set-Content -Path '{s}' -Value 'OK'\n}} catch {{\n  Set-Content -Path '{s}' -Value ('ERR: ' + $_.Exception.Message)\n}}\n",
        d = safe_desc,
        s = safe_status
    );
    // Handed over as text, not as a file in the temp folder: another program could change the file before it runs
    // with administrator rights.
    let encoded = ps_encoded(&script);

    let is_admin = run_ps("([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)")
        .map(|s| s.trim().eq_ignore_ascii_case("True"))
        .unwrap_or(false);

    let run_res = if is_admin {
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|s| s.success())
            .map_err(|e| e.to_string())
    } else {
        let elev_cmd = format!(
            "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile -EncodedCommand {}'",
            encoded
        );
        run_ps(&elev_cmd).map(|_| true)
    };

    if let Err(e) = run_res {
        return json!({"ok": false, "description": desc, "error": format!("Administrator approval needed to create restore point: {}", e)});
    }
    let st = std::fs::read_to_string(&status_path).unwrap_or_default();
    let trimmed = st.trim();
    if trimmed == "OK" {
        json!({"ok": true, "action": "create_restore_point", "description": desc})
    } else {
        json!({
            "ok": false,
            "description": desc,
            "error": if trimmed.is_empty() { "Restore point creation did not complete or was cancelled." } else { trimmed }
        })
    }
}

fn tgt_override_clean(ts: &str) -> Option<String> {
    let s = ts.replace(':', "-").trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// A countdown to show in the browser.
#[derive(Clone, Debug)]
pub struct TimerPage {
    pub secs: u64,
    pub label: String,
    /// The same timer with more time: the page before it must not ring
    pub instead: bool,
}

pub fn open_brave_timer(base_dir: &Path, page: &TimerPage) {
    let secs = page.secs;
    let html = base_dir.join("timer_ui.html");
    let url = if html.exists() {
        let p_str = html.to_string_lossy().replace('\\', "/");
        format!("file:///{}?secs={}&label={}{}", p_str, secs, url_encode(&page.label), if page.instead { "&instead=1" } else { "" })
    } else {
        format!("https://www.google.com/search?q=timer+{}+seconds", secs)
    };
    let _ = execute_pc_action("open_url", Some(&url), None);
}

fn clean_conversational_phrase(norm: &str) -> String {
    let mut cur = crate::brain::strip_wake_prefix(norm).to_ascii_lowercase();
    for _ in 0..3 {
        let prev_len = cur.len();
        cur = crate::brain::strip_wake_prefix(&cur).to_ascii_lowercase();
        let mut clean = cur.trim();
        for prefix in [
            "um ",
            "umm ",
            "uh ",
            "uhh ",
            "uhm ",
            "hmm ",
            "er ",
            "ah ",
            "oh ",
            "can you please ",
            "could you please ",
            "would you please ",
            "can you ",
            "could you ",
            "would you ",
            "will you ",
            "please ",
            "hey mimir please ",
            "hey mimir ",
            "mimir please ",
            "mimir ",
            "you can ",
            "i want you to ",
            "i told you to ",
            "i asked you to ",
            "i need you to ",
            "i would like you to ",
            "i said ",
            "go ahead and ",
            "hey ",
            "hi ",
            "hello ",
            "yo ",
            "and also ",
            "and then ",
            "also ",
            "then ",
            "and ",
        ] {
            if let Some(rest) = clean.strip_prefix(prefix) {
                clean = rest.trim();
            }
        }
        for suffix in [
            " please",
            " for me",
            " there",
            " on my pc",
            " right now",
            " now",
        ] {
            if let Some(rest) = clean.strip_suffix(suffix) {
                clean = rest.trim();
            }
        }
        cur = clean.to_string();
        if cur.len() == prev_len {
            break;
        }
    }
    cur
}

fn normalize_song_query(raw: &str) -> &str {
    let mut q = raw.trim();
    for tail in [
        " that i usually listen to", " that i always listen to", " that i listen to", " i usually listen to", " i always listen to",
        " i listen to", " that i like", " that i love", " which i like",
    ] {
        q = q.strip_suffix(tail).unwrap_or(q).trim();
    }
    for lead in ["the song ", "song ", "the track ", "track ", "some "] {
        if let Some(rest) = q.strip_prefix(lead) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                q = trimmed;
                break;
            }
        }
    }
    q
}

fn is_generic_resume_media_query(q: &str) -> bool {
    matches!(
        q.trim(),
        "" | "music"
            | "song"
            | "songs"
            | "some music"
            | "my music"
            | "a song"
            | "track"
            | "tracks"
            | "playback"
            | "audio"
            | "it"
            | "this"
            | "that"
            | "again"
            | "resume"
            | "playing"
            | "spotify"
    )
}

enum BrowserIntent {
    OpenUrl { url: String, reply: String },
    YoutubePlay { query: String, reply: String },
}

fn extract_browser_intent(norm: &str) -> Option<BrowserIntent> {
    let clean_owned = clean_conversational_phrase(norm);
    let clean = clean_owned.as_str();

    let is_yt = clean.contains("youtube") || clean.contains("youtube.com");

    // 1. YouTube Music / Personalized Music Section
    if is_yt {
        let is_personalized_music = clean.contains("some music")
            || clean.contains("personalized music")
            || clean.contains("personalized")
            || clean.contains("music section")
            || clean.contains("my music")
            || clean == "open youtube music"
            || clean == "play music on youtube"
            || clean == "open youtube and play music"
            || clean == "open youtube and play some music"
            || clean.starts_with("open youtube and play some music")
            || clean.starts_with("open youtube and play music from the music section")
            || clean.starts_with("play some music on youtube")
            || clean.starts_with("play music on youtube");

        if is_personalized_music {
            return Some(BrowserIntent::OpenUrl {
                url: "https://music.youtube.com".to_string(),
                reply: "Opening YouTube Music and starting your personalized music section now.".to_string(),
            });
        }
    }

    // 2. YouTube Search or Direct Video/Song Play
    let mut yt_query = None;
    let mut is_play_action = false;

    if clean.starts_with("open youtube and search for ") {
        yt_query = Some(clean["open youtube and search for ".len()..].trim());
    } else if clean.starts_with("open youtube and search a video for ") {
        yt_query = Some(clean["open youtube and search a video for ".len()..].trim());
    } else if clean.starts_with("open youtube and search video for ") {
        yt_query = Some(clean["open youtube and search video for ".len()..].trim());
    } else if clean.starts_with("open youtube and search a video of ") {
        yt_query = Some(clean["open youtube and search a video of ".len()..].trim());
    } else if clean.starts_with("open youtube and search ") {
        yt_query = Some(clean["open youtube and search ".len()..].trim());
    } else if clean.starts_with("search a video for ") {
        let q = clean["search a video for ".len()..].trim();
        yt_query = Some(q.strip_suffix(" on youtube").unwrap_or(q).trim());
    } else if clean.starts_with("search a video of ") {
        let q = clean["search a video of ".len()..].trim();
        yt_query = Some(q.strip_suffix(" on youtube").unwrap_or(q).trim());
    } else if clean.starts_with("search video for ") {
        let q = clean["search video for ".len()..].trim();
        yt_query = Some(q.strip_suffix(" on youtube").unwrap_or(q).trim());
    } else if clean.starts_with("search youtube for ") {
        yt_query = Some(clean["search youtube for ".len()..].trim());
    } else if clean.starts_with("search on youtube for ") {
        yt_query = Some(clean["search on youtube for ".len()..].trim());
    } else if clean.starts_with("search for ") && clean.ends_with(" on youtube") {
        let q = &clean["search for ".len()..clean.len() - " on youtube".len()];
        yt_query = Some(q.trim());
    } else if clean.starts_with("search ") && clean.ends_with(" on youtube") {
        let q = &clean["search ".len()..clean.len() - " on youtube".len()];
        yt_query = Some(q.trim());
    } else if let Some(rest) = clean.strip_prefix("play ") {
        for pat in [" on youtube", " in youtube", " from youtube", " at youtube"] {
            if let Some(q) = rest.strip_suffix(pat) {
                is_play_action = true;
                yt_query = Some(normalize_song_query(q));
                break;
            }
        }
    } else if let Some(q) = clean.strip_prefix("open youtube and play ") {
        let q = normalize_song_query(q);
        if q != "music" && q != "some music" && q != "my music" {
            is_play_action = true;
            yt_query = Some(q);
        }
    } else if let Some(q) = clean.strip_prefix("on youtube play ").or_else(|| clean.strip_prefix("youtube play ")) {
        let q = normalize_song_query(q);
        if !q.is_empty() && q != "music" && q != "some music" {
            is_play_action = true;
            yt_query = Some(q);
        }
    }

    if let Some(q) = yt_query {
        let trimmed_q = q.trim();
        if trimmed_q.is_empty() || trimmed_q == "this" {
            return Some(BrowserIntent::OpenUrl {
                url: "https://www.youtube.com".to_string(),
                reply: "Opening YouTube for your search now.".to_string(),
            });
        }
        if is_play_action {
            return Some(BrowserIntent::YoutubePlay {
                query: trimmed_q.to_string(),
                reply: format!("Playing {} on YouTube now.", trimmed_q),
            });
        }
        let url = format!("https://www.youtube.com/results?search_query={}", url_encode(trimmed_q));
        return Some(BrowserIntent::OpenUrl {
            url,
            reply: format!("Searching YouTube for {} now.", trimmed_q),
        });
    }

    // "search online for a video of ...", "search for Discord on Google"
    if let Some((what, video)) = web_search_ask(clean) {
        let (site, url) = if video {
            ("YouTube", format!("https://www.youtube.com/results?search_query={}", url_encode(&what)))
        } else {
            ("Google", format!("https://www.google.com/search?q={}", url_encode(&what)))
        };
        return Some(BrowserIntent::OpenUrl { url, reply: format!("Searching {} for {} now.", site, what) });
    }

    // 3. Google Web Search
    if clean.starts_with("search google for ") {
        let q = clean["search google for ".len()..].trim();
        if !q.is_empty() {
            let url = format!("https://www.google.com/search?q={}", url_encode(q));
            return Some(BrowserIntent::OpenUrl {
                url,
                reply: format!("Searching Google for {} now.", q),
            });
        }
    } else if clean.starts_with("google ") {
        let q = clean["google ".len()..].trim();
        if !q.is_empty() && q != "chrome" {
            let url = format!("https://www.google.com/search?q={}", url_encode(q));
            return Some(BrowserIntent::OpenUrl {
                url,
                reply: format!("Searching Google for {} now.", q),
            });
        }
    }

    None
}

/// What to look up on the web, and whether it is a video: "search for discord on google", "search online video for best
/// screwdrivers", "look up air purifiers online". The chat model answered these with "done" and searched nothing.
fn web_search_ask(clean: &str) -> Option<(String, bool)> {
    let rest = ["search ", "look up ", "look ", "find me ", "find ", "google search "].iter().find_map(|v| clean.strip_prefix(v))?;
    const WHERE: &[&str] = &["on google", "in google", "on the internet", "on the web", "on the net", "online", "on internet", "on brave", "in brave",
        "on the browser", "in the browser", "on chrome", "in chrome", "the web", "the internet", "google", "on my browser", "in my browser"];
    let mut rest = rest.trim();
    let mut web = clean.starts_with("google search ");
    for place in WHERE {
        if let Some(r) = rest.strip_prefix(place).filter(|r| r.starts_with(' ')) {
            (rest, web) = (r.trim(), true);
            break;
        }
    }
    for place in WHERE {
        if let Some(r) = rest.strip_suffix(place).filter(|r| r.ends_with(' ')) {
            (rest, web) = (r.trim(), true);
            break;
        }
    }
    if !web {
        return None;
    }
    let mut video = false;
    for lead in ["for ", "up ", "about "] {
        rest = rest.strip_prefix(lead).unwrap_or(rest).trim();
    }
    for lead in ["a video ", "videos ", "video ", "some videos ", "the video "] {
        if let Some(r) = rest.strip_prefix(lead) {
            (rest, video) = (r.trim(), true);
            break;
        }
    }
    if video {
        for lead in ["for ", "of ", "on ", "about "] {
            rest = rest.strip_prefix(lead).unwrap_or(rest).trim();
        }
    }
    let nothing = matches!(rest, "" | "something" | "anything" | "it" | "this" | "that" | "for" | "stuff" | "things" | "some things");
    (!nothing).then(|| (rest.to_string(), video))
}

/// "Search for something on Brave", "search something online": no word for what.
pub fn search_for_what(text: &str) -> bool {
    let clean = clean_conversational_phrase(&norm_request(text));
    let clean = clean.as_str();
    let Some(rest) = ["search ", "look up ", "google "].iter().find_map(|v| clean.strip_prefix(v)) else {
        return matches!(clean, "search" | "google search" | "search google" | "search online" | "search the web");
    };
    let rest = rest.strip_prefix("for ").unwrap_or(rest);
    let what = [" on ", " in ", " online"].iter().filter_map(|p| rest.find(p)).min().map_or(rest, |i| &rest[..i]);
    matches!(what.trim(), "something" | "anything" | "some things" | "some stuff") && rest.split_whitespace().count() <= 5
}

/// "Open...", "launch": and nothing after it.
pub fn opens_what(text: &str) -> bool {
    matches!(clean_conversational_phrase(&norm_request(text)).as_str(), "open" | "open up" | "launch" | "open the" | "open the app" | "open an app" | "open app")
}

fn extract_spotify_song_query(clean: &str) -> Option<String> {
    let explicit_prefix = clean
        .strip_prefix("open spotify and play ")
        .or_else(|| clean.strip_prefix("launch spotify and play "))
        .or_else(|| clean.strip_prefix("start spotify and play "))
        .or_else(|| clean.strip_prefix("open spotify play "))
        .or_else(|| clean.strip_prefix("on spotify play "))
        .or_else(|| clean.strip_prefix("spotify play "));
    let candidate = if let Some(q) = explicit_prefix {
        normalize_song_query(q)
    } else {
        let rest = clean
            .strip_prefix("play ")
            .or_else(|| clean.find(" play ").map(|i| clean[i + 6..].trim()))?;
        let mut found = None;
        for pat in [" on spotify", " in spotify", " from spotify", " at spotify", " on the spotify"] {
            if let Some(q) = rest.strip_suffix(pat) {
                found = Some(normalize_song_query(q));
                break;
            }
        }
        found?
    };

    if is_generic_resume_media_query(candidate) {
        None
    } else {
        Some(candidate.to_string())
    }
}

/// A spoken volume request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeCmd {
    /// Go to this level, 0..=100 ("volume to 30").
    Set(i32),
    /// Move this many percentage points from the current level ("increase the volume by 5%").
    Change(i32),
}

fn number_word_value(w: &str) -> Option<i32> {
    Some(match w {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        "twenty" => 20,
        "thirty" => 30,
        "forty" | "fourty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        "hundred" => 100,
        _ => return None,
    })
}

/// A number starting at `words[i]`: "25", "25%", "twenty five", "one hundred".
fn read_spoken_number(words: &[&str], i: usize) -> Option<i32> {
    let w = words[i].trim_end_matches('%');
    if let Ok(n) = w.parse::<i32>() {
        return Some(n);
    }
    let v = number_word_value(w)?;
    let next = words.get(i + 1).and_then(|n| number_word_value(n));
    if v == 1 && next == Some(100) {
        return Some(100);
    }
    if (20..=90).contains(&v) && v % 10 == 0 {
        if let Some(u) = next.filter(|u| (1..=9).contains(u)) {
            return Some(v + u);
        }
    }
    Some(v)
}

/// Understand a volume request. "by N" is relative to the current level, "to N" is absolute, and a bare
/// "turn it up" moves [`DEFAULT_VOLUME_STEP`] points.
pub fn parse_volume_command(text: &str) -> Option<VolumeCmd> {
    let cleaned: String = text
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '%' { c } else { ' ' })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    // a long talk with "more" and "sound" in it asks for nothing
    if words.is_empty() || (words.len() > 16 && !words.contains(&"volume")) {
        return None;
    }
    let padded = format!(" {} ", words.join(" "));
    let has = |p: &str| padded.contains(p);

    // Where each direction is first asked for ("lower" vs "louder" when both appear: first one wins)
    let first_pos = |keys: &[&str]| keys.iter().filter_map(|k| padded.find(k)).min();
    let up_at = first_pos(&[
        " increase ", " raise ", " up ", " louder ", " boost ", " higher ", " pump ", " crank ", " more ",
    ]);
    let down_at = first_pos(&[
        " decrease ", " lower ", " reduce ", " down ", " quieter ", " softer ", " less ", " drop ", " lessen ",
    ]);
    let dir: Option<i32> = match (up_at, down_at) {
        (Some(u), Some(d)) => Some(if u < d { 1 } else { -1 }),
        (Some(_), None) => Some(1),
        (None, Some(_)) => Some(-1),
        (None, None) => None,
    };

    let about_level = has(" volume ")
        || has(" louder ")
        || has(" quieter ")
        || has(" softer ")
        || has(" turn it up ")
        || has(" turn it down ")
        || has(" crank it up ")
        || ((has(" sound ") || has(" audio ")) && dir.is_some());
    // Sound settings, output devices and microphones are other features
    if !about_level
        || has(" settings ")
        || has(" setting ")
        || has(" device ")
        || has(" output ")
        || has(" input ")
        || has(" mic ")
        || has(" microphone ")
    {
        return None;
    }

    let mut by_num = None;
    let mut to_num = None;
    let mut bare_num = None;
    for i in 0..words.len() {
        let Some(n) = read_spoken_number(&words, i) else { continue };
        // Skip the second word of "twenty five" / "one hundred"
        if i > 0 && read_spoken_number(&words, i - 1).is_some() && number_word_value(words[i]).is_some() {
            continue;
        }
        let prev = words[..i]
            .iter()
            .rev()
            .find(|w| !matches!(**w, "a" | "about" | "around" | "like" | "just" | "only" | "another" | "extra"))
            .copied()
            .unwrap_or("");
        match prev {
            "by" => {
                by_num.get_or_insert(n);
            }
            "to" | "at" | "till" | "until" => {
                to_num.get_or_insert(n);
            }
            _ => {
                bare_num.get_or_insert(n);
            }
        }
    }

    if let Some(n) = by_num {
        let d = dir?;
        return (1..=100).contains(&n).then_some(VolumeCmd::Change(d * n));
    }
    if let Some(n) = to_num {
        return (0..=100).contains(&n).then_some(VolumeCmd::Set(n));
    }
    if let Some(n) = bare_num {
        return match dir {
            Some(d) => (1..=100).contains(&n).then_some(VolumeCmd::Change(d * n)), // "turn it up 5 more"
            None if has(" volume ") => (0..=100).contains(&n).then_some(VolumeCmd::Set(n)), // "volume 30"
            None => None,
        };
    }
    if has(" max ") || has(" maximum ") || has(" full ") || has(" all the way up ") {
        return Some(VolumeCmd::Set(100));
    }
    if has(" half ") {
        return Some(VolumeCmd::Set(50));
    }
    dir.map(|d| VolumeCmd::Change(d * DEFAULT_VOLUME_STEP))
}

/// "The volume by five percent", "it is the volume by twenty percent": by how much, but up or down was lost on the way.
pub fn volume_without_direction(text: &str) -> Option<i32> {
    if parse_volume_command(text).is_some() {
        return None;
    }
    let low: String = text.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '%' { c } else { ' ' }).collect();
    let words: Vec<&str> = low.split_whitespace().collect();
    const ELSEWHERE: &[&str] = &["phone", "tv", "mic", "microphone", "what"];
    if words.len() > 9 || !words.contains(&"volume") || words[0] == "is" || words.iter().any(|w| ELSEWHERE.contains(w)) {
        return None;
    }
    let by = words.iter().position(|w| *w == "by")?;
    let at = by + 1 + usize::from(words.get(by + 1) == Some(&"about"));
    words.get(at)?;
    read_spoken_number(&words, at).filter(|n| (1..=100).contains(n))
}

/// Carry out a volume request and say what happened, e.g. "Volume raised from 15 to 20 percent."
pub fn handle_volume_intent(text: &str) -> Option<String> {
    let cmd = parse_volume_command(text)?;
    let res = match cmd {
        VolumeCmd::Set(p) => execute_pc_action("set_volume", Some(&p.to_string()), None),
        VolumeCmd::Change(d) => execute_pc_action("change_volume", None, Some(&d.to_string())),
    };
    if res["ok"].as_bool() != Some(true) {
        let err = res["error"].as_str().unwrap_or("the volume control did not respond");
        return Some(format!("I couldn't change the volume: {}", err));
    }
    let now = res["volume_pct"].as_i64().unwrap_or(0);
    Some(match cmd {
        VolumeCmd::Set(_) => format!("Volume set to {} percent.", now),
        VolumeCmd::Change(d) => {
            let prev = res["previous_pct"].as_i64().unwrap_or(now);
            if now == prev {
                if d > 0 {
                    format!("Volume is already at the maximum, {} percent.", now)
                } else {
                    format!("Volume is already at {} percent.", now)
                }
            } else if d > 0 {
                format!("Volume raised from {} to {} percent.", prev, now)
            } else {
                format!("Volume lowered from {} to {} percent.", prev, now)
            }
        }
    })
}

/// Strip leading words that are not part of the request, matching case-insensitively but slicing the
/// original text (ASCII lowercasing keeps byte offsets).
fn strip_leading_phrases<'a>(mut s: &'a str, phrases: &[&str]) -> &'a str {
    loop {
        let low = s.to_ascii_lowercase();
        match phrases.iter().find(|p| low.starts_with(*p)) {
            Some(p) => s = s[p.len()..].trim_start(),
            None => return s,
        }
    }
}

/// What to type for "type hello world", "write this prompt: ...", "dictate ...": the text as it was
/// transcribed (case and punctuation kept) and whether to press Enter after it. An empty text means the
/// user named no text yet ("... and then write this prompt"), so Mimir should ask for it.
/// `after_open`: an app was just opened in the same request, so a bare "write ..." also means typing
/// (on its own, "write a poem about rain" is a request to compose, not to type).
pub fn extract_type_payload(text: &str, after_open: bool) -> Option<(String, bool)> {
    let unwoken = crate::brain::strip_wake_prefix(text);
    let s = strip_leading_phrases(
        unwoken.trim().trim_start_matches([',', '.', ' ']),
        &[
            "can you please ", "could you please ", "would you please ", "can you ", "could you ", "would you ",
            "will you ", "please ", "and then ", "then ", "and also ", "and ", "also ", "now ", "just ",
            "go ahead and ", "i want you to ", "okay ", "ok ", "so ",
        ],
    );
    let low = s.to_ascii_lowercase();
    let verbs: [(&str, bool); 9] = [
        ("type out ", false),
        ("type in ", false),
        ("type ", false),
        ("dictate ", false),
        ("write down ", false),
        ("write out ", false),
        ("write ", true),
        ("enter the text ", false),
        ("input the text ", false),
    ];
    let (verb, loose) = verbs.iter().find(|(v, _)| low.starts_with(v) || low == v.trim_end())?;
    let mut rest = s.get(verb.len()..).unwrap_or("").trim();

    // "this prompt, Hello Claude" / "the following: ..." / "this: ..." -> the words after it
    const ALWAYS_OBJECTS: &[&str] = &[
        "the following prompt", "the following message", "the following text", "the following", "this prompt",
        "the prompt", "a prompt", "prompt",
    ];
    const SEPARATED_OBJECTS: &[&str] = &[
        "this message", "the message", "a message", "this text", "the text", "this sentence", "these words",
        "this", "that", "message", "text",
    ];
    const SEPARATORS: &[&str] = &[":", ",", "-", "that says ", "which says ", "saying ", "as follows", "that reads "];
    let mut named_object = false;
    let rest_low = rest.to_ascii_lowercase();
    for obj in ALWAYS_OBJECTS.iter().chain(SEPARATED_OBJECTS) {
        let whole_word = rest_low
            .strip_prefix(obj)
            .is_some_and(|after| !after.starts_with(|c: char| c.is_ascii_alphanumeric()));
        if !whole_word {
            continue;
        }
        let after = rest[obj.len()..].trim_start();
        let after_low = after.to_ascii_lowercase();
        let sep = SEPARATORS.iter().find(|p| after_low.starts_with(*p));
        let always = ALWAYS_OBJECTS.contains(obj);
        if let Some(sep) = sep {
            rest = after[sep.len()..].trim();
        } else if after.is_empty() || always {
            rest = after;
        } else {
            continue; // "type this is a test": "this" is part of the text
        }
        named_object = true;
        break;
    }
    if *loose && !named_object {
        // "write a poem about rain" / "write me an email" ask Mimir to compose something, not to type it
        let r = rest.to_ascii_lowercase();
        let composing = ["me ", "a ", "an ", "some ", "about "].iter().any(|p| r.starts_with(p));
        if !after_open || composing {
            return None;
        }
    }

    let mut payload = rest.trim().trim_matches(|c: char| c == '"' || c == '\u{201c}' || c == '\u{201d}').trim().to_string();
    let mut enter = false;
    loop {
        let low_p = payload.to_ascii_lowercase();
        let trimmed_low = low_p.trim_end_matches(['.', '!', ' ']);
        let suffix = [
            "and press enter", "and hit enter", "then press enter", "and press return", "and then press enter",
            "and send it", "and send", "then send it", "and submit it", "and submit", "press enter",
        ]
        .iter()
        .find(|suf| trimmed_low.ends_with(*suf) && (trimmed_low.len() == suf.len() || {
            let b = trimmed_low.as_bytes()[trimmed_low.len() - suf.len() - 1];
            !b.is_ascii_alphanumeric()
        }));
        let Some(suf) = suffix else { break };
        enter = true;
        payload = payload[..trimmed_low.len() - suf.len()]
            .trim_end_matches(|c: char| c.is_whitespace() || c == ',')
            .to_string();
    }
    Some((payload, enter))
}

/// How to say an app's name in a reply ("cloud" was the speech-to-text spelling of Claude).
fn display_app_name(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    if CLAUDE_ALIASES.contains(&n.as_str()) {
        "Claude".into()
    } else if matches!(n.as_str(), "antigravity" | "anti gravity" | "antigality" | "antigravity ide") {
        "Antigravity".into()
    } else if matches!(n.as_str(), "explorer" | "files" | "file explorer" | "file manager" | "my files" | "windows explorer" | "folders") {
        "File Explorer".into()
    } else {
        name.trim().to_string()
    }
}

/// Target of a plain "open X" / "launch X" for the generic app launcher, or None when the phrase is
/// more than an app name ("open the door and ...", "open it").
fn extract_open_target(clean: &str) -> Option<String> {
    let rest = ["open up ", "open ", "launch ", "bring up "].iter().find_map(|p| clean.strip_prefix(p))?;
    let mut t = rest.trim();
    for lead in ["the ", "a "] {
        if let Some(r) = t.strip_prefix(lead) {
            t = r.trim();
        }
    }
    // "Open Jelly, then."
    for tail in [" then", " now", " again", " application", " app", " program", " window"] {
        if let Some(r) = t.strip_suffix(tail) {
            t = r.trim();
        }
    }
    let words: Vec<&str> = t.split_whitespace().collect();
    if t.len() < 3 || words.is_empty() || words.len() > 4 {
        return None;
    }
    if matches!(
        t,
        "it" | "this" | "that" | "them" | "these" | "those" | "something" | "anything" | "everything" | "file"
            | "folder" | "door" | "window" | "tab" | "new tab" | "link" | "page" | "one" | "the other one"
    ) {
        return None;
    }
    if words.iter().any(|w| matches!(*w, "and" | "then" | "to" | "for" | "with" | "if" | "so" | "because")) {
        return None;
    }
    Some(t.to_string())
}

/// The whole sentence opens or closes something Mimir knows by that name, or locks this PC.
pub fn names_an_app(text: &str) -> bool {
    let norm = norm_request(text);
    let clean = clean_conversational_phrase(&norm);
    is_lock_request(&clean) || close_request(&norm).is_some() || extract_open_target(&clean).is_some_and(|t| knows_app(&t))
}

/// "Lock my PC", also as "lock my basic": nothing else here can be locked by voice.
fn is_lock_request(clean: &str) -> bool {
    let w: Vec<&str> = clean.split_whitespace().collect();
    let what = match w[..] {
        ["lock", "the" | "my" | "this", ref rest @ ..] | ["lock", ref rest @ ..] => rest.join(" "),
        _ => return false,
    };
    matches!(
        what.as_str(),
        "pc" | "computer" | "screen" | "laptop" | "desktop" | "system" | "windows" | "pc screen" | "computer screen" | "basic" | "bc" | "pz" | "vc"
            | "piece" | "peace" | "pieces" | "p c" | "b c" | "pisi" | "busy" | "bisi"
    )
}

/// "Turn on the display", "wake up the screen".
fn asks_screen_on(clean: &str) -> bool {
    let w: Vec<&str> = clean.split_whitespace().filter(|w| !matches!(*w, "the" | "my" | "this" | "pc" | "computer" | "back" | "up" | "again")).collect();
    matches!(
        w[..],
        ["turn" | "switch" | "power", "on", "display" | "screen" | "monitor"] | ["turn" | "switch" | "power", "display" | "screen" | "monitor", "on"]
            | ["display" | "screen" | "monitor", "on"] | ["wake", "display" | "screen" | "monitor"]
    )
}

/// "Shriram Janki on Spotify": a song with no "play" in front of it.
fn song_without_a_verb(clean: &str) -> Option<&str> {
    let song = clean.strip_suffix(" on spotify").or_else(|| clean.strip_suffix(" from spotify"))?.trim();
    const NOT_A_SONG: &[&str] = &[
        "open", "play", "playing", "resume", "pause", "stop", "start", "launch", "close", "quit", "next", "previous", "skip", "search", "find",
        "look", "add", "like", "put", "save", "show", "tell", "what", "whats", "which", "who", "whos", "how", "why", "when", "where", "is", "are",
        "do", "does", "did", "i", "im", "we", "he", "she", "it", "its", "you", "volume", "turn", "something", "anything", "music", "song", "songs",
        "it's", "what's", "shuffle", "repeat", "that", "this", "there", "not", "no", "yes", "or", "and", "but", "so", "oh", "ah", "uh", "um", "well",
        "okay", "ok", "hey", "yeah", "maybe", "as", "if", "because", "have", "has", "had", "can", "could", "will", "would", "should", "please",
    ];
    // "or as you are playing on Spotify" is about what plays, and no name
    const ABOUT_PLAYING: &[&str] = &["play", "playing", "played", "plays", "resume", "resuming", "pause", "paused", "listening"];
    let w: Vec<&str> = song.split_whitespace().collect();
    let name = (1..=7).contains(&w.len()) && !NOT_A_SONG.contains(&w[0]) && !w.iter().any(|x| ABOUT_PLAYING.contains(x));
    (name && !is_generic_resume_media_query(song)).then_some(song)
}

/// The song in a request that is only that ("Play Tere Liye on Spotify"), and where to play it: " on Spotify",
/// " on YouTube" or "" when he did not say.
pub fn song_request(text: &str) -> Option<(String, &'static str)> {
    let norm = norm_request(text);
    if norm.contains(" phone") || norm.contains(" mobile") || crate::multi::split_commands(text).len() > 1 {
        return None;
    }
    if crate::media::parse(&norm).is_some() {
        return None;
    }
    let clean = clean_conversational_phrase(&norm);
    let (song, place) = if norm.contains("youtube") {
        match extract_browser_intent(&norm)? {
            BrowserIntent::YoutubePlay { query, .. } => (query, " on YouTube"),
            _ => return None,
        }
    } else if norm.contains("spotify") {
        if !["play ", "open spotify ", "launch spotify ", "start spotify ", "on spotify ", "spotify "].iter().any(|s| clean.starts_with(s)) {
            return None;
        }
        (extract_spotify_song_query(&clean)?, " on Spotify")
    } else {
        (plain_song(&clean)?.to_string(), "")
    };
    if collect_curated_apps().contains_key(song.as_str()) {
        return None;
    }
    Some((song, place))
}

/// "play starboy", with no place named: the song. Not for "play music", nor for a video or another player.
fn plain_song(clean: &str) -> Option<&str> {
    let song = normalize_song_query(clean.strip_prefix("play ")?);
    let padded = format!(" {} ", song);
    let elsewhere = ["youtube", "tv", "brave", "chrome", "browser", "vlc", "speaker", "speakers"]
        .iter()
        .any(|w| padded.contains(&format!(" {} ", w)));
    let video = song.starts_with("a video ") || song.starts_with("video ");
    (!is_generic_resume_media_query(song) && !elsewhere && !video).then_some(song)
}

/// The request in small letters without punctuation, app names put right.
fn norm_request(text: &str) -> String {
    let lower = without_spelling(crate::said::without_talk_after_a_song(text)).to_ascii_lowercase();
    let spaced: String = lower
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() || c == '.' || c == '/' || c == ':' || c == '%' {
                c
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<String> = spaced
        .split_whitespace()
        .map(|w| {
            w.trim_matches(['.', '/', ':']).to_string()
        })
        .filter(|w| !w.is_empty())
        .collect();
    // "open anti-revity" -> "open antigravity", "resume playing on spot" -> "... on spotify"
    crate::speech::fix_misheard_names(&words.join(" "))
}

/// "Play Challa on Spotify, C-H-A-L-L-A": without the spelling after it.
fn without_spelling(text: &str) -> &str {
    let t = text.trim();
    let Some((before, last)) = t.rsplit_once(char::is_whitespace) else { return t };
    let letters: Vec<&str> = last.trim_matches(|c: char| !c.is_alphanumeric()).split('-').collect();
    if letters.len() >= 3 && letters.iter().all(|l| l.chars().count() == 1) { before.trim() } else { t }
}

pub fn detect_pc_intent(text: &str) -> Option<String> {
    let norm = norm_request(text);
    if norm.is_empty() {
        return None;
    }
    if let Some(app) = close_request(&norm) {
        let shown = display_app_name(&(app[..1].to_uppercase() + &app[1..]));
        let res = execute_pc_action("close_app", Some(&app), None);
        let is = |k: &str| res[k].as_bool() == Some(true);
        return Some(if is("ok") {
            format!("Closed {}.", shown)
        } else if is("not_running") {
            format!("{} isn't running, lad.", shown)
        } else if is("not_in_front") {
            format!("{} isn't the tab in front, lad, and that's the only one I can close.", shown)
        } else if is("game") {
            format!("I never close games, lad. {} stays open.", shown)
        } else if is("asks") {
            format!("I asked {} to close, lad, but it's still open. It may want to know about saving first.", shown)
        } else {
            format!("I couldn't close {}, lad.", shown)
        });
    }

    let padded = format!(" {} ", norm);

    // Phone-targeted requests route to NectarLink / Phone handler rather than PC
    if padded.contains(" on my phone ")
        || padded.contains(" on the phone ")
        || padded.contains(" on phone ")
        || padded.contains(" my phone ")
        || padded.contains(" mobile ")
    {
        return None;
    }

    let clean_phrase = clean_conversational_phrase(&norm);

    // 0. The player, when the whole sentence is about it: "next one please", "Previa song", "stop the playback"
    if matches!(norm.as_str(), "music" | "music please" | "some music" | "some music please") {
        return Some(player_reply(Cmd::Play, Some(Kind::Music)));
    }
    if let Some((cmd, kind)) = crate::media::parse(&norm) {
        // "resume playing on Spotify": there, never a video in the browser
        return Some(if cmd == Cmd::Play && padded.contains(" spotify ") { resume_spotify() } else { player_reply(cmd, kind) });
    }
    if let Some(song) = song_without_a_verb(&clean_phrase) {
        let _ = execute_pc_action("spotify_play", Some(song), None);
        return Some(format!("Playing {} on Spotify now.", song));
    }

    // 1. Compound: Spotify Play a Specific Song OR Open Spotify & Resume
    if padded.contains(" spotify ") && (padded.contains(" resume ") || padded.contains(" play ") || padded.contains(" playing ")) {
        if let Some(song) = extract_spotify_song_query(&clean_phrase) {
            let _ = execute_pc_action("spotify_play", Some(&song), None);
            return Some(format!("Playing {} on Spotify now.", song));
        }
        let explicit_open = padded.contains(" open ") || padded.contains(" launch ") || padded.contains(" start ");
        if explicit_open {
            let _ = execute_pc_action("open_app", Some("spotify"), Some("resume"));
            return Some("Spotify is launching now and resuming playback.".to_string());
        }
        // "resume playing on Spotify": play there without pulling Spotify over the window in front
        return Some(resume_spotify());
    }

    // "press enter" after typing something
    if matches!(
        clean_phrase.as_str(),
        "press enter" | "hit enter" | "press return" | "hit return" | "press the enter key" | "hit the enter key"
            | "press the enter button" | "enter"
    ) {
        let _ = execute_pc_action("press_enter", None, None);
        return Some("Pressed Enter.".to_string());
    }

    // 2. YouTube Direct Play, YouTube Search, YouTube Personalized Music & Web Search
    if let Some(intent) = extract_browser_intent(&norm) {
        match intent {
            BrowserIntent::OpenUrl { url, reply } => {
                let is_music = url.contains("music.youtube.com");
                let val_arg = if is_music { Some("play") } else { None };
                if !cfg!(test) {
                    let _ = execute_pc_action("open_url", Some(&url), val_arg);
                }
                return Some(reply);
            }
            BrowserIntent::YoutubePlay { query, reply } => {
                let _ = execute_pc_action("youtube_play", Some(&query), None);
                return Some(reply);
            }
        }
    }

    // 2. Open Brave / Default Browser / YouTube / Apps / Sites
    // e.g. "open brave", "you can open my default browser and open youtube.com there", "open youtube"
    if padded.contains(" open ") || padded.contains(" launch ") || padded.contains(" start ") {
        if padded.contains(" youtube ") || padded.contains(" youtube.com ") {
            let _ = execute_pc_action("open_app", Some("brave"), Some("https://www.youtube.com"));
            return Some("Opening YouTube in your default browser now.".to_string());
        }
        if padded.contains(" brave ") {
            let _ = execute_pc_action("open_app", Some("brave"), None);
            return Some("Opening Brave on your PC.".to_string());
        }
        if padded.contains(" default browser ") || padded.contains(" my browser ") || padded.contains(" the browser ") || padded.contains(" browser ") {
            let _ = execute_pc_action("open_app", Some("brave"), None);
            return Some("Opening your default browser now.".to_string());
        }
        if padded.contains(" spotify ") {
            let _ = execute_pc_action("open_app", Some("spotify"), None);
            return Some("Opening Spotify on your PC.".to_string());
        }
        if padded.contains(" discord ") {
            let _ = execute_pc_action("open_app", Some("discord"), None);
            return Some("Opening Discord on your PC.".to_string());
        }
        if padded.contains(" valorant ") {
            let _ = execute_pc_action("open_app", Some("valorant"), None);
            return Some("Launching Valorant on your PC.".to_string());
        }
        if padded.contains(" steam ") {
            let _ = execute_pc_action("open_app", Some("steam"), None);
            return Some("Opening Steam on your PC.".to_string());
        }
        if padded.contains(" chrome ") {
            let _ = execute_pc_action("open_app", Some("chrome"), None);
            return Some("Opening Chrome on your PC.".to_string());
        }
        if padded.contains(" code ") || padded.contains(" vscode ") || padded.contains(" vs code ") {
            let _ = execute_pc_action("open_app", Some("vscode"), None);
            return Some("Opening VS Code on your PC.".to_string());
        }
        if padded.contains(" terminal ") {
            let _ = execute_pc_action("open_app", Some("terminal"), None);
            return Some("Opening Terminal on your PC.".to_string());
        }
        if padded.contains(" calculator ") || padded.contains(" calc ") {
            let _ = execute_pc_action("open_app", Some("calculator"), None);
            return Some("Opening Calculator on your PC.".to_string());
        }
        if padded.contains(" notepad ") {
            let _ = execute_pc_action("open_app", Some("notepad"), None);
            return Some("Opening Notepad on your PC.".to_string());
        }
        if padded.contains(" vlc ") {
            let _ = execute_pc_action("open_app", Some("vlc"), None);
            return Some("Opening VLC on your PC.".to_string());
        }
        if padded.contains(" settings ") {
            let _ = execute_pc_action("open_app", Some("settings"), None);
            return Some("Opening Settings on your PC.".to_string());
        }
        for word in norm.split_whitespace() {
            if word.ends_with(".com") || word.ends_with(".org") || word.ends_with(".net") || word.ends_with(".io") {
                let _ = execute_pc_action("open_url", Some(word), None);
                return Some(format!("Opening {} in your browser now.", word));
            }
        }
        // Any other installed app or game by name: "open file manager", "open Antigravity", "launch Claude"
        if let Some(target) = extract_open_target(&clean_phrase) {
            let mut candidates = vec![target.clone()];
            if let Some(short) = target.strip_prefix("my ") {
                candidates.push(short.to_string());
            }
            for cand in candidates {
                let res = execute_pc_action("open_app", Some(&cand), None);
                if res["ok"].as_bool() == Some(true) {
                    let launched = res["launched"].as_str().unwrap_or(&cand).to_string();
                    return Some(format!("Opening {} on your PC.", display_app_name(&launched)));
                }
            }
        }
    }

    // 3. Default Music Player = Spotify when a song is requested without naming a platform
    // (e.g. "Play Starboy", "Can you play Blinding Lights?"), while preserving games & generic "play music" resume
    if let Some(song_q) = plain_song(&clean_phrase) {
        let curated = collect_curated_apps();
        if curated.contains_key(song_q) {
            if !cfg!(test) {
                let _ = execute_pc_action("open_app", Some(song_q), None);
            }
            return Some(format!("Launching {} on your PC.", song_q));
        }
        let _ = execute_pc_action("spotify_play", Some(song_q), None);
        return Some(format!("Playing {} on Spotify now.", song_q));
    }

    // 4. Media Controls
    // "resume playing", "resume music", "resume playback", "play music", "play song", "unpause"
    if padded.contains(" resume playing ")
        || padded.contains(" resume music ")
        || padded.contains(" resume playback ")
        || padded.contains(" unpause ")
        || padded.contains(" play music ")
        || padded.contains(" play song ")
        || (padded.contains(" resume ") && !padded.contains(" antigravity "))
    {
        return Some(player_reply(Cmd::Play, None));
    }

    // "pause", "pause music", "stop music", "pause playback", and "stop" on its own
    if padded.contains(" pause ")
        || matches!(
            padded.trim(),
            "stop" | "stop it" | "stop that" | "stop playing" | "stop the song" | "stop the video" | "stop the music"
        )
        || padded.contains(" pause music ")
        || padded.contains(" pause song ")
        || padded.contains(" stop music ")
        || padded.contains(" pause playback ")
    {
        return Some(player_reply(Cmd::Pause, None));
    }

    // "next track", "next song", "skip song"
    if padded.contains(" next song ") || padded.contains(" next track ") || padded.contains(" skip song ") || padded.contains(" skip track ") {
        return Some(player_reply(Cmd::Next, None));
    }

    // "previous track", "previous song"
    if padded.contains(" previous song ") || padded.contains(" previous track ") || padded.contains(" prev song ") {
        return Some(player_reply(Cmd::Previous, None));
    }

    // 4. Volume Controls
    if padded.contains(" mute ") || padded.contains(" unmute ") {
        return Some(mute(!padded.contains(" unmute ")));
    }
    // "increase the volume by 5%" (relative), "volume to 30" (absolute), "turn it up" (+10)
    if let Some(reply) = handle_volume_intent(&norm) {
        return Some(reply);
    }

    // 5. Lock screen & turn off display (wakes automatically on Windows mouse/keyboard activity)
    if padded.contains(" lock screen ") || padded.contains(" lock my pc ") || padded.contains(" lock the pc ") || is_lock_request(&clean_phrase) {
        let _ = execute_pc_action("lock_screen", None, None);
        return Some("Locking your PC screen now.".to_string());
    }
    if asks_screen_on(&clean_phrase) {
        let _ = execute_pc_action("screen_on", None, None);
        return Some("The screen's on, lad.".to_string());
    }
    let asks_screen_off = (padded.contains(" turn off ")
        || padded.contains(" switch off ")
        || padded.contains(" shut off ")
        || padded.contains(" power off ")
        || (padded.contains(" off ")
            && (padded.contains(" turn ")
                || padded.contains(" switch ")
                || padded.contains(" shut ")
                || padded.contains(" power ")
                || padded.contains(" put ")))
        || norm == "screen off"
        || norm == "monitor off"
        || norm == "display off")
        && (padded.contains(" screen ") || padded.contains(" monitor ") || padded.contains(" display "));
    let non_pc_screen = padded.contains(" tv ")
        || crate::personal::get().home_words.iter().any(|w| padded.contains(&format!(" {} ", w)))
        || padded.contains(" lg ")
        || padded.contains(" phone ");
    if asks_screen_off && !non_pc_screen && !padded.contains(" screenshot ") {
        let _ = execute_pc_action("screen_off", None, None);
        return Some("Turning off the screen, lad. Move the mouse whenever you want it back.".to_string());
    }

    // 6. Windows Restore Point ("make a restore point", "create a restore point")
    if (padded.contains(" restore point ") || padded.contains(" restorepoint "))
        && (padded.contains(" make ") || padded.contains(" create ") || padded.contains(" take ") || padded.contains(" set "))
        && !padded.contains(" schedule")
        && !padded.contains(" calendar")
        && !padded.contains(" remind")
    {
        let res = execute_pc_action("create_restore_point", None, None);
        if res["ok"].as_bool() == Some(true) {
            let desc = res["description"].as_str().unwrap_or("Reminder");
            return Some(format!("Done, brother — created Windows restore point '{}'.", desc));
        }
        let err = res["error"].as_str().unwrap_or("Failed creating restore point.");
        return Some(format!("I could not create the restore point: {}", err));
    }

    None
}

#[cfg(test)]
mod pc_tests {
    use super::*;

    /// The sound is on in the tests.
    #[test]
    fn mute_and_unmute_do_what_they_say() {
        let _ = in_tests::take();
        assert_eq!(mute(false), "It isn't muted, lad. The volume's at 15 percent.");
        assert!(in_tests::take().is_empty());
        assert_eq!(mute(true), "Muted, lad.");
        assert!(format!("{:?}", in_tests::take()).contains("volume_mute"));
    }

    #[test]
    fn volume_by_is_relative_and_to_is_absolute() {
        use VolumeCmd::*;
        assert_eq!(parse_volume_command("Increase the volume by 5%."), Some(Change(5)));
        assert_eq!(parse_volume_command("increase the volume by 10 percent"), Some(Change(10)));
        assert_eq!(parse_volume_command("Decrease the volume by ten percent"), Some(Change(-10)));
        assert_eq!(parse_volume_command("turn the volume down by twenty five"), Some(Change(-25)));
        assert_eq!(parse_volume_command("raise volume by another 5"), Some(Change(5)));
        assert_eq!(parse_volume_command("turn it up 5 more"), Some(Change(5)));
        assert_eq!(parse_volume_command("Can you increase the volume to 25%?"), Some(Set(25)));
        assert_eq!(parse_volume_command("set the volume to a hundred"), Some(Set(100)));
        assert_eq!(parse_volume_command("volume 30"), Some(Set(30)));
        assert_eq!(parse_volume_command("turn the volume up to 50"), Some(Set(50)));
        assert_eq!(parse_volume_command("volume up"), Some(Change(DEFAULT_VOLUME_STEP)));
        assert_eq!(parse_volume_command("make it louder"), Some(Change(DEFAULT_VOLUME_STEP)));
        assert_eq!(parse_volume_command("turn it down"), Some(Change(-DEFAULT_VOLUME_STEP)));
        assert_eq!(parse_volume_command("lower the volume"), Some(Change(-DEFAULT_VOLUME_STEP)));
        assert_eq!(parse_volume_command("set the volume to max"), Some(Set(100)));
        assert_eq!(parse_volume_command("what's the volume"), None);
        assert_eq!(parse_volume_command("open sound settings"), None);
        assert_eq!(parse_volume_command("switch the sound output to headphones"), None);
        assert_eq!(parse_volume_command("play the sound 5 times"), None);
    }

    #[test]
    fn relative_volume_adds_to_the_current_level() {
        // tests pretend the PC is at TEST_VOLUME_PCT (15%)
        assert_eq!(
            detect_pc_intent("Increase the volume by 5%."),
            Some("Volume raised from 15 to 20 percent.".to_string())
        );
        assert_eq!(
            detect_pc_intent("increase the volume by 10 percent"),
            Some("Volume raised from 15 to 25 percent.".to_string())
        );
        assert_eq!(
            detect_pc_intent("decrease the volume by 5"),
            Some("Volume lowered from 15 to 10 percent.".to_string())
        );
        assert_eq!(handle_volume_intent("volume down by 50"), Some("Volume lowered from 15 to 0 percent.".to_string()));
    }

    #[test]
    fn type_payloads_keep_the_spoken_text() {
        assert_eq!(
            extract_type_payload("write this prompt, Hello cloud, how are you?", true),
            Some(("Hello cloud, how are you?".to_string(), false))
        );
        assert_eq!(extract_type_payload("and then write this prompt", true), Some((String::new(), false)));
        assert_eq!(
            extract_type_payload("type hello and goodbye and press enter", false),
            Some(("hello and goodbye".to_string(), true))
        );
        assert_eq!(extract_type_payload("Type this is a test.", false), Some(("this is a test.".to_string(), false)));
        assert_eq!(
            extract_type_payload("can you type the following: Good morning, team!", false),
            Some(("Good morning, team!".to_string(), false))
        );
        assert_eq!(extract_type_payload("write hello world", true), Some(("hello world".to_string(), false)));
        assert_eq!(extract_type_payload("write hello world", false), None);
        assert_eq!(extract_type_payload("write a poem about rain", false), None);
        assert_eq!(extract_type_payload("write me an email to John", true), None);
        assert_eq!(extract_type_payload("type prompted words", false), Some(("prompted words".to_string(), false)));
        assert_eq!(extract_type_payload("what type of music is this", false), None);
    }

    /// Run by hand: `cargo test live_launch_comes_to_front -- --ignored --nocapture`.
    /// Goes through the real launch path for "open file manager" from a background process (like
    /// Mimir), checks the new window reached the front, then closes only the window(s) it opened.
    #[test]
    #[ignore = "opens a File Explorer window on the real desktop"]
    fn live_launch_comes_to_front() {
        use windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        let before: HashSet<isize> = enumerate_visible_windows().iter().map(|w| w.hwnd).collect();
        let t0 = Instant::now();
        launch_foreground_now("explorer.exe", None, focus_hint_for("file manager", "explorer.exe", None))
            .expect("launch explorer");
        wait_pending_focus(Duration::from_secs(14));
        let outcome = (*last_focus_slot().lock().unwrap()).expect("focus thread finished");
        let fg = unsafe { GetForegroundWindow() } as isize;
        let opened: Vec<WinInfo> = enumerate_visible_windows()
            .into_iter()
            .filter(|w| !before.contains(&w.hwnd) && w.exe.eq_ignore_ascii_case("explorer.exe"))
            .collect();
        let front_is_new = opened.iter().any(|w| w.hwnd == fg);
        println!(
            "outcome={outcome:?} front_is_new={front_is_new} opened={} after {} ms",
            opened.len(),
            t0.elapsed().as_millis()
        );
        for w in &opened {
            unsafe { PostMessageW(w.hwnd as HWND, WM_CLOSE, 0, 0) };
        }
        assert!(outcome.focused && outcome.fresh, "{outcome:?}");
        assert!(front_is_new, "the new File Explorer window is not the foreground window");
    }

    #[test]
    fn screen_off_intent_matches_pc_display_and_skips_tv() {
        assert_eq!(
            detect_pc_intent("Hey Mimir, turn off the screen"),
            Some("Turning off the screen, lad. Move the mouse whenever you want it back.".to_string())
        );
        assert_eq!(
            detect_pc_intent("turn the monitor off"),
            Some("Turning off the screen, lad. Move the mouse whenever you want it back.".to_string())
        );
        assert_eq!(
            detect_pc_intent("display off"),
            Some("Turning off the screen, lad. Move the mouse whenever you want it back.".to_string())
        );
        assert_eq!(detect_pc_intent("turn off Sam's screen"), None);
        assert_eq!(detect_pc_intent("turn off my phone screen"), None);
    }

    #[test]
    fn idle_checkin_skips_games_calls_lockscreen_and_fullscreen() {
        assert!(super::should_skip_foreground_for_idle("LockApp.exe", "Windows Default Lock Screen", true));
        assert!(super::should_skip_foreground_for_idle("VALORANT-Win64-Shipping.exe", "VALORANT", false));
        assert!(super::should_skip_foreground_for_idle("brave.exe", "YouTube - Brave", true));
        assert!(super::should_skip_foreground_for_idle("chrome.exe", "Google Meet - abc", false));
        assert!(!super::should_skip_foreground_for_idle("brave.exe", "New Tab - Brave", false));
        assert!(!super::should_skip_foreground_for_idle("Antigravity.exe", "Mimir - Antigravity", false));
        assert!(!super::should_skip_foreground_for_idle("explorer.exe", "Program Manager", true));
    }

    #[test]
    fn generic_open_targets() {
        assert_eq!(extract_open_target("open file manager"), Some("file manager".to_string()));
        assert_eq!(extract_open_target("open the claude app"), Some("claude".to_string()));
        assert_eq!(extract_open_target("launch anti gravity"), Some("anti gravity".to_string()));
        assert_eq!(extract_open_target("open it"), None);
        assert_eq!(extract_open_target("open the door and let the dog in"), None);
        assert_eq!(extract_open_target("how do i open a file"), None);
        assert_eq!(
            detect_pc_intent("Open file manager"),
            Some("Opening File Explorer on your PC.".to_string())
        );
        assert_eq!(detect_pc_intent("open cloud"), Some("Opening Claude on your PC.".to_string()));
        assert_eq!(detect_pc_intent("resume playing on Spotify?"), Some("Resuming Spotify.".to_string()));
    }

    #[test]
    fn stop_alone_pauses_the_music() {
        assert_eq!(detect_pc_intent("Stop."), Some("Pausing playback.".to_string()));
        assert_eq!(detect_pc_intent("stop it"), Some("Pausing playback.".to_string()));
        assert_eq!(detect_pc_intent("stop the timer"), None);
    }

    #[test]
    fn misheard_app_names_still_open() {
        // the steps of the 6 Dec requests, as speech-to-text wrote them
        assert_eq!(detect_pc_intent("resume playing on spot."), Some("Resuming Spotify.".to_string()));
        assert_eq!(detect_pc_intent("open anti-gravity"), Some("Opening Antigravity on your PC.".to_string()));
        assert_eq!(detect_pc_intent("open anti-revity"), Some("Opening Antigravity on your PC.".to_string()));
        assert_eq!(
            detect_pc_intent("I told you to open anti-revity"),
            Some("Opening Antigravity on your PC.".to_string())
        );
        assert_eq!(detect_pc_intent("resume playing."), Some("Resuming playback.".to_string()));
        assert_eq!(detect_pc_intent("pause the music"), Some("Pausing playback.".to_string()));
        assert_eq!(detect_pc_intent("Who did you call lazy man?"), None);
        assert_eq!(crate::antigravity::detect_antigravity_intent("open anti-revity"), None);
        let open = execute_pc_action("open_app", Some("anti-revity"), None);
        assert_eq!(open["ok"].as_bool(), Some(true), "{open}");
    }

    #[test]
    fn test_detect_pc_intent() {
        assert_eq!(
            detect_pc_intent("Open brave."),
            Some("Opening Brave on your PC.".to_string())
        );
        assert_eq!(
            detect_pc_intent("You can open my default browser and open youtube.com there."),
            Some("Opening YouTube in your default browser now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Can you open Spotify and resume playing? What do you know?"),
            Some("Spotify is launching now and resuming playback.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Can you increase the volume to 25%?"),
            Some("Volume set to 25 percent.".to_string())
        );
        assert_eq!(
            detect_pc_intent("resume playing"),
            Some("Resuming playback.".to_string())
        );
        assert_eq!(
            detect_pc_intent("open youtube and search for this"),
            Some("Opening YouTube for your search now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("open youtube and search for interstellar theme"),
            Some("Searching YouTube for interstellar theme now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("search a video for quantum computing"),
            Some("Searching YouTube for quantum computing now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("search for cute puppies on youtube"),
            Some("Searching YouTube for cute puppies now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("open youtube and play some music, and it starts playing music from the music section of my youtube"),
            Some("Opening YouTube Music and starting your personalized music section now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("open youtube and play some music"),
            Some("Opening YouTube Music and starting your personalized music section now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("play some music on youtube"),
            Some("Opening YouTube Music and starting your personalized music section now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("play starboy on youtube"),
            Some("Playing starboy on YouTube now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Play Starboy"),
            Some("Playing starboy on Spotify now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Can you play Starboy on Spotify?"),
            Some("Playing starboy on Spotify now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Open Spotify and play Blinding Lights please"),
            Some("Playing blinding lights on Spotify now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Can you play the song Tum Hi Ho on YouTube?"),
            Some("Playing tum hi ho on YouTube now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("play music"),
            Some("Resuming playback.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Hey Meme, can you play Starboy on Spotify?"),
            Some("Playing starboy on Spotify now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Hey Mimia, play Starboy."),
            Some("Playing starboy on Spotify now.".to_string())
        );
        assert_eq!(
            detect_pc_intent("Hey, me, me. Hey, me, me. Play Starboy."),
            Some("Playing starboy on Spotify now.".to_string())
        );
        assert_eq!(
            crate::brain::strip_wake_prefix("Hey, me, me. Hey, me, me. Play Starboy."),
            "Play Starboy."
        );
        assert_eq!(
            extract_first_youtube_video_id(
                r#"{"videoRenderer":{"videoId":"xizN47Box_Y","title":{"runs":[{"text":"Starboy"}]}}}"#
            ),
            Some("xizN47Box_Y".to_string())
        );
        let (yt_url, direct_watch) = resolve_youtube_top_video_url_http("starboy");
        println!("Live YouTube top video resolution -> direct_watch={}, url={}", direct_watch, yt_url);
        assert!(
            direct_watch && yt_url.starts_with("https://www.youtube.com/watch?v="),
            "Expected direct YouTube watch URL, got: {}",
            yt_url
        );
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;

    #[test]
    fn words_never_become_code() {
        assert_eq!(ps_text("speakers"), "'speakers'");
        assert_eq!(ps_text("x' ; calc ; 'y"), "'x'' ; calc ; ''y'");
        assert_eq!(ps_text("a\u{2019}b\r\nc"), "'a\u{2019}\u{2019}bc'");
        // PowerShell itself reads it back as the same text
        for nasty in ["$(1+1)", "\"; 'x' + \"", "a\u{2019} + 'b", "`$env:USERNAME"] {
            assert_eq!(run_ps(&format!("Write-Output {}", ps_text(nasty))).unwrap(), nasty);
        }
        assert_eq!(one_argument("https://a.com/x --load-extension=\"C:\\x\""), "https://a.com/x%20--load-extension=%22C:\\x%22");
        // no sound device is called that, so nothing is switched
        let r = set_audio_device("zz$(1+1)'\u{201D}");
        assert_eq!(r["error"], "No active playback device matching 'zz$(1+1)'\u{201D}'", "{}", r);
        let r = execute_pc_action("open_url", Some("C:\\Users\\x\\Downloads\\setup.exe"), None);
        assert_eq!(r["ok"], false, "{}", r);
    }

    #[test]
    fn close_an_app_as_said_on_22_dec() {
        for (said, reply) in [
            ("Close Spotify.", "Closed Spotify."),
            ("Close Spotify completely.", "Closed Spotify."),
            ("Can you please quit the browser now?", "Closed Browser."),
            ("I told you to close Spotify, bro.", "Closed Spotify."),
        ] {
            assert_eq!(detect_pc_intent(said).as_deref(), Some(reply), "{}", said);
        }
        for other in [
            "close this window", "close the tab", "close spotify and open brave", "is spotify close to brave", "quit", "close the door", "close it",
            "close all the windows", "shut down the computer", "shut down", "close your eyes", "close the garage thing over there now",
            "i told you to close it", "i told you spotify was closed",
        ] {
            assert_eq!(close_request(other), None, "{}", other);
        }
    }

    #[test]
    fn any_program_closes_but_no_game() {
        // "you can close Antigravity", also as it is misheard
        assert_eq!(detect_pc_intent("You can close Antigravity.").as_deref(), Some("Closed Antigravity."));
        assert_eq!(detect_pc_intent("Close empty gravity.").as_deref(), Some("Closed Antigravity."));
        for game in ["Close Valorant.", "Quit Among Us please."] {
            let said = detect_pc_intent(game).unwrap();
            assert!(said.starts_with("I never close games, lad."), "{game}: {said}");
        }
        for (path, class) in [
            (r"D:\SteamLibrary\steamapps\common\Some Game\game.exe", ""),
            (r"E:\Games\Big Thing\big.exe", ""),
            (r"C:\Riot Games\Riot Client\RiotClientServices.exe", ""),
            (r"D:\Epic Games\Thing\thing.exe", ""),
            (r"D:\Things\thing.exe", "UnityWndClass"),
        ] {
            assert!(is_game(path, class, ""), "{path}");
        }
        for path in [
            r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe",
            r"C:\Users\x\AppData\Local\Programs\Antigravity\Antigravity.exe",
            r"C:\Windows\System32\notepad.exe",
        ] {
            assert!(!is_game(path, "Chrome_WidgetWin_1", "games - Antigravity"), "{path}");
        }
        // what Windows itself has seen as a game, also in a new folder
        for g in games_seen_by_windows() {
            assert!(windows_lists_as_game(&g), "{g}");
            assert!(windows_lists_as_game(&format!(r"C:\new folder\{}", g.rsplit('\\').next().unwrap())), "{g}");
        }
        for path in [r"C:\Windows\System32\notepad.exe", r"C:\Program Files\VideoLAN\VLC\vlc.exe", ""] {
            assert!(!windows_lists_as_game(path), "{path}");
        }
    }

    #[test]
    fn a_site_is_a_tab() {
        assert!(shows_page("brave.exe", "Some video - YouTube - Brave", "youtube", None));
        assert!(shows_page("brave.exe", "Home / X - Brave", "twitter", Some("X")));
        assert!(shows_page("brave.exe", "(2) WhatsApp - Brave", "whatsapp web", Some("WhatsApp")));
        assert!(!shows_page("brave.exe", "New Tab - Brave", "youtube", None));
        assert!(!shows_page("notepad.exe", "youtube - Notepad", "youtube", None));
        assert!(close_page("notepad").is_none() && close_page("youtube").is_some());
    }

    /// cargo test --release live_close -- --ignored: opens the Character Map minimized, and closes it.
    #[test]
    #[ignore]
    fn live_close_a_window_of_its_own() {
        assert!(windows_of("live charmap").is_empty(), "one is open already, which is not the test's");
        assert_eq!(close_windows_of("live charmap")["not_running"], true);
        Command::new("cmd").args(["/C", "start", "/min", "charmap.exe"]).creation_flags(CREATE_NO_WINDOW).status().unwrap();
        let t0 = Instant::now();
        while windows_of("live charmap").is_empty() && t0.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let wins = windows_of("live charmap");
        println!("{:?}", wins.iter().map(|w| (&w.title, &w.path, class_of(w.hwnd))).collect::<Vec<_>>());
        assert_eq!(wins.len(), 1);
        println!("{}", close_windows_of("live charmap"));
        assert!(windows_of("live charmap").is_empty());
    }

    /// What was heard, and what is done for it now; before, these went to the chat model, which did nothing.
    #[test]
    fn wordings_that_were_lost() {
        let does = |said: &str| {
            let _ = in_tests::take();
            let reply = detect_pc_intent(said);
            (reply.unwrap_or_default(), in_tests::take())
        };
        for (said, act) in [
            ("Lock my basic", "lock_screen"),
            ("lock the computer please", "lock_screen"),
            ("Turn on the display.", "screen_on"),
            ("wake up the screen", "screen_on"),
            ("Open Braids.", "open_app brave"),
            ("open room assistant.", "open_app home assistant"),
            ("Can you open Gmail?", "open_app gmail"),
            ("Um, can you please open Gmail?", "open_app gmail"),
            ("open NTGFT again", "open_app antigravity"),
            ("Some Artist on Spotify", "spotify_play some artist"),
            ("Play Starboy on Spotify, S-T-A-R-B-O-Y", "spotify_play starboy"),
            ("Play Tere Liye by Mr. X. I'll be right back.", "spotify_play tere liye by mr x"),
            ("You can play some old songs I listen to on Spotify.", "spotify_play old songs"),
            ("Music.", "media_resume music"),
        ] {
            let (reply, done) = does(said);
            assert_eq!(done, [act], "{said} -> {reply}");
        }
        for (said, reply) in [
            ("Can you search for Discord on Google?", "Searching Google for discord now."),
            ("Can you search online for a video of cheap screwdrivers?", "Searching YouTube for cheap screwdrivers now."),
            ("look up air purifiers online", "Searching Google for air purifiers now."),
            ("Can you play some resume some music on Spotify?", "Resuming Spotify."),
            ("or resume playing on Spotify?", "Resuming Spotify."),
        ] {
            assert_eq!(does(said).0, reply, "{said}");
        }
        // talk stays talk
        for said in ["Oh, there's a blank on Spotify.", "Lock the door.", "Is the screen on?", "I was looking for my keys online.", "What's on Spotify?"] {
            assert_eq!(does(said), (String::new(), vec![]), "{said}");
        }
        // a long story with "more" and "sound" in it left the volume alone; a long request with "volume" in it did not
        let story = "this word is normally pronounced with more than one sound in it and in this video i turned an old board into a retro console";
        assert_eq!(parse_volume_command(story), None);
        assert!(parse_volume_command("that was the wrong call again and if it is possible for you can you increase the volume by ten percent").is_some());
        assert_eq!(volume_without_direction("the volume by"), None);
        assert!(same_app("RevoUnin", "revo uninstaller") && same_app("Epic Games Launcher", "epic games launcher"));
        assert!(!same_app("Spotify", "spot") && !same_app("Photos", "photoshop"));
    }
}

#[cfg(test)]
mod local_path_tests {
    #[test]
    fn file_links_and_drives_go_to_file_explorer() {
        use super::local_path;
        assert_eq!(local_path("file:///E:/"), Some("E:\\".into()));
        assert_eq!(local_path("file:///C:/Users/x/My%20Files"), Some("C:\\Users\\x\\My Files".into()));
        assert_eq!(local_path("E:"), Some("E:\\".into()));
        assert_eq!(local_path("e:/music"), Some("e:\\music".into()));
        assert_eq!(local_path("https://example.com"), None);
        assert_eq!(local_path("youtube.com"), None);
        assert_eq!(local_path("file://server/share"), None);
    }
}
