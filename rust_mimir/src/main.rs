#![windows_subsystem = "windows"]
//! Mimir — Native Windows Rust voice assistant with "Hey Mimir" wake word,
//! local GPU Mimir voice synthesis (Kokoro + MimirV3 RVC on CUDA), continuous live
//! Advanced Conversation Mode, speaker self-echo cancellation, PC telemetry server (:9877),
//! Home Assistant bridge, and safe Windows PC control.

mod agent;
mod antigravity;
mod audio;
mod battery;
mod brain;
mod calendar;
mod checkup;
mod desk;
mod ear;
mod feel;
mod files;
mod ha;
mod home;
mod icons;
mod keys;
mod kws;
mod marks;
mod mcp;
mod media;
mod memory;
mod multi;
mod nectar;
mod notes;
mod ocr;
mod overlay;
mod pc;
mod pcsound;
mod pointer;
mod personal;
#[cfg(test)]
mod replay_diag;
mod routines;
mod said;
mod screen;
mod songs;
mod spotify;
mod speech;
mod timer;
mod uia;
mod vosk;

use audio::{
    build_done_detection_chime, build_soft_pip, build_wake_detected_chime, drain_mic,
    floats_to_wav16k, is_self_echo, open_wasapi_16k, play_f32_wasapi, play_f32_wasapi_async,
    play_f32_wasapi_handle, speak_mimir, trim_trailing_silence_for_stt, SoftMicAgc,
};
#[cfg(test)]
use audio::record_command_raw_guarded;
use brain::{groq_stt, local_stt, MimirBrain};
use ha::HaClient;
use kws::{NeuralWakeHit, NeuralWakeSpotter};
use pc::{execute_pc_action, get_telemetry_snapshot};
use timer::TimerManager;
use vosk::VoskWakeSpotter;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateBrushIndirect, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen,
    DeleteDC, DeleteObject, Ellipse, FillRect, SelectObject, LOGBRUSH, PS_SOLID,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, KillTimer, LoadImageW, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowsHookExW, TrackPopupMenu, TranslateMessage,
    UnhookWindowsHookEx, HC_ACTION, HICON, ICONINFO, IDOK, IMAGE_ICON, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LR_DEFAULTCOLOR, MB_ICONWARNING, MB_OK, MB_SYSTEMMODAL, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MSG, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WH_KEYBOARD_LL, WM_APP,
    WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONUP, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER, WNDCLASSW,
};

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lpMutexAttributes: *const std::ffi::c_void,
        bInitialOwner: i32,
        lpName: *const u16,
    ) -> HANDLE;
}

const CREATE_NO_WINDOW: u32 = 0x08000000;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_UPDATE_TRAY_TIP: u32 = WM_APP + 2;
const ID_LISTEN_NOW: usize = 1001;
const ID_TOGGLE_ADVANCED: usize = 1002;
const ID_OPEN_HA: usize = 1003;
const ID_TOGGLE_PRIVATE: usize = 1004;
const ID_OPEN_LOG: usize = 1005;
const ID_EXIT: usize = 1006;
const ID_TOGGLE_MUTE: usize = 1007;

// Page Up: a tap means "listen now" (if Mimir is speaking, the speech stops first); holding it toggles
// the microphone (and wake word) off / on.
const WM_PGUP_TAP: u32 = WM_APP + 3;
const ID_PGUP_HOLD_TIMER: usize = 2001;
const PGUP_HOLD_MS: u32 = 600;
static PGUP_HWND: AtomicUsize = AtomicUsize::new(0);
/// Page Up is down and Mimir took the press (no Ctrl/Alt/Shift/Win held when it went down).
static PGUP_DOWN: AtomicBool = AtomicBool::new(false);
/// The current press already counted as a hold, so its release is not a tap.
static PGUP_HOLD_FIRED: AtomicBool = AtomicBool::new(false);

// Page Down: the tube light and the door sensor. Tap = keep the light as it is and stop the door's
// off timer; double tap = light off; hold = light on.
const ID_PGDN_HOLD_TIMER: usize = 2002;
const ID_PGDN_DOUBLE_TIMER: usize = 2003;
const PGDN_DOUBLE_MS: u32 = 350;
static PGDN_DOWN: AtomicBool = AtomicBool::new(false);
static PGDN_HOLD_FIRED: AtomicBool = AtomicBool::new(false);
/// A tap was released and is waiting to see whether a second tap follows.
static PGDN_TAP_PENDING: AtomicBool = AtomicBool::new(false);
/// Home Assistant address and token, for the Page Down actions.
static PGDN_HA: OnceLock<(String, String)> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq)]
enum PgDnAction {
    KeepLight,
    LightOff,
    LightOn,
}

/// Runs a Page Down action against Home Assistant on its own thread (never on the window thread).
fn run_pgdn_action(action: PgDnAction) {
    let Some((url, token)) = PGDN_HA.get().cloned() else { return };
    std::thread::spawn(move || {
        let ha = HaClient::new(url, token);
        let (domain, service, entity, label) = match action {
            PgDnAction::KeepLight => ("input_button", "press", home::KEEP_LIGHT_BUTTON, "keep light, door off timer stopped"),
            PgDnAction::LightOff => ("switch", "turn_off", home::TUBELIGHT_LOCAL_ENTITY, "tube light off"),
            PgDnAction::LightOn => ("switch", "turn_on", home::TUBELIGHT_LOCAL_ENTITY, "tube light on"),
        };
        let reply = if home::fallback_entity_for(entity).is_some() {
            home::call_service_with_fallback(&ha, domain, service, entity, None).1
        } else {
            // "keep the light" also means not switching it off later, as asked before ("... for 30 seconds")
            home::drop_waiting_steps(home::TUBELIGHT_LOCAL_ENTITY);
            ha.call_service(domain, service, entity, None)
        };
        let ok = reply["ok"].as_bool() == Some(true);
        if let Some(st) = GLOBAL_STATE.get() {
            log_line(&st.base_dir, &format!("Page Down -> {} ({})", label, if ok { "done" } else { "Home Assistant did not take it" }));
        }
        let chime = match (ok, action) {
            (false, _) => audio::build_mic_off_chime(),
            (true, PgDnAction::LightOff) => audio::build_mic_off_chime(),
            (true, _) => audio::build_mic_on_chime(),
        };
        play_f32_wasapi_async(chime, 44100);
    });
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AntigravityNotification {
    pub summary: String,
    pub question: String,
    pub details: String,
}

/// Remembers whether the door sensor's low battery was already spoken, so it is said once per low spell.
#[derive(Default)]
struct DoorBatteryWatch {
    announced: bool,
}

impl DoorBatteryWatch {
    /// `low` is binary_sensor.door_node_battery_low's state, `pct` the battery percentage.
    fn evaluate(&mut self, low: &str, pct: &str) -> Option<String> {
        match low {
            "on" if !self.announced => {
                self.announced = true;
                let level = match pct.parse::<f64>() {
                    Ok(p) => format!("{} percent", p.round() as i64),
                    Err(_) => "under 20 percent".to_string(),
                };
                Some(format!("Heads up, lad: the door sensor's battery is down to {}. Charge it soon.", level))
            }
            "off" => {
                self.announced = false;
                None
            }
            _ => None, // already said, or unavailable / unknown: wait for a clear answer
        }
    }
}

struct SharedState {
    status: Mutex<String>,
    mic_name: Mutex<String>,
    last_backend: Mutex<String>,
    stop: AtomicBool,
    manual_trigger: AtomicBool,
    advanced_mode: AtomicBool,
    private_mode: AtomicBool,
    muted: AtomicBool,
    icon_active: AtomicUsize,
    icon_muted: AtomicUsize,
    base_dir: PathBuf,
    ha_url: String,
    voice_port: u16,
    hwnd: Mutex<usize>,
    timer_mgr: Arc<Mutex<TimerManager>>,
    pending_announcements: Mutex<VecDeque<AntigravityNotification>>,
}

/// A line in mimir.log from anywhere in Mimir (nothing before startup has set the folder, or in tests).
pub fn log(msg: &str) {
    if let Some(st) = GLOBAL_STATE.get() {
        log_line(&st.base_dir, msg);
    } else if cfg!(test) {
        println!("log: {}", msg);
    }
}

fn log_line(base: &Path, msg: &str) {
    let line = format!("[{}] {}\n", HaClient::now_ist_string(), msg);
    println!("{}", line.trim_end());
    let log_path = base.join("mimir.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn load_env(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Ok(txt) = std::fs::read_to_string(path) {
        for line in txt.lines() {
            let t = line.trim_start_matches('\u{feff}').trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    map
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run_goodnight(_ssh_alias: &str, base: &Path) {
    let _ = Command::new("shutdown.exe")
        .args(["/s", "/t", "10", "/c", "Mimir Good Night: Shutting down PC in 10 seconds."])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    std::thread::spawn(|| {
        let title = to_wide("Mimir - Good Night Countdown (10s)");
        let msg = to_wide("Good Night!\n\nYour PC will shut down in 10 seconds.\nClick OK to CANCEL shutdown.");
        let res = unsafe {
            MessageBoxW(
                0 as HWND,
                msg.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONWARNING | MB_SYSTEMMODAL,
            )
        };
        if res == IDOK {
            let _ = Command::new("shutdown.exe")
                .args(["/a"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    });

    log_line(base, "Good Night triggered (10s PC shutdown timer; HP server left running).");
}

fn format_tray_tip(st: &str, muted: bool, priv_on: bool, adv: bool) -> String {
    if muted {
        return format!("Mimir [MUTED - left-click to unmute] ({})", st);
    }
    match (priv_on, adv) {
        (true, true) => format!("Mimir [PRIVATE + ADV] ({})", st),
        (true, false) => format!("Mimir [PRIVATE OFFLINE] ({})", st),
        (false, true) => format!("Mimir [ADVANCED LIVE] ({})", st),
        (false, false) => format!("Mimir ({})", st),
    }
}

fn set_tray_tip(hwnd: HWND, state: &SharedState) {
    let st = state.status.lock().unwrap().clone();
    let muted = state.muted.load(Ordering::Relaxed);
    let adv = state.advanced_mode.load(Ordering::Relaxed);
    let priv_on = state.private_mode.load(Ordering::Relaxed);
    let tip = format_tray_tip(&st, muted, priv_on, adv);
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    let icon_ptr = if muted {
        state.icon_muted.load(Ordering::Relaxed)
    } else {
        state.icon_active.load(Ordering::Relaxed)
    } as HICON;
    nid.uFlags = if icon_ptr.is_null() { NIF_TIP } else { NIF_TIP | NIF_ICON };
    nid.hIcon = icon_ptr;
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *dst = src;
    }
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

/// The most a request to the status server may hold, and how long it may take to arrive.
const HTTP_MOST: usize = 64 * 1024;
const HTTP_LONGEST: Duration = Duration::from_secs(2);

/// What a caller of the status server may do.
#[derive(Debug, PartialEq)]
enum Caller {
    /// A program on this PC: everything.
    ThisPc,
    /// Another device at home (Home Assistant): how busy the PC is, nothing about the user.
    HomeNetwork,
    Refused,
}

/// Who is asking. Web pages are refused, wherever they are open: a browser on this PC can reach 127.0.0.1 for any
/// site, so without this a page could set timers with words of its own for Mimir to say. It gives itself away by
/// `Origin` or `Sec-Fetch-Site`, or, when the site's name was pointed at this PC, by that name in `Host`.
fn http_caller(peer: std::net::IpAddr, head: &str) -> Caller {
    let field = |name: &str| {
        head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
    };
    if field("Origin").is_some() || field("Sec-Fetch-Site").is_some_and(|s| s != "none") {
        return Caller::Refused;
    }
    if let Some(host) = field("Host") {
        let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
        if !name.eq_ignore_ascii_case("localhost") && name.parse::<std::net::Ipv4Addr>().is_err() {
            return Caller::Refused;
        }
    }
    let get = head.starts_with("GET ");
    match peer {
        std::net::IpAddr::V4(ip) if ip.is_loopback() && (get || head.starts_with("POST ")) => Caller::ThisPc,
        std::net::IpAddr::V4(ip) if ip.is_private() && get => Caller::HomeNetwork,
        _ => Caller::Refused,
    }
}

/// The part of the status that goes to other devices: no timers or their labels, no phone, no microphone, nothing
/// about what Mimir is doing.
fn status_for_home(full: &serde_json::Value) -> serde_json::Value {
    const SHOWN: [&str; 13] = [
        "ok", "online", "assistant", "cpu_usage", "ram_usage", "ram_used_gb", "ram_free_gb", "ram_total_gb", "gpu_power_w",
        "gpu_temp_c", "gpu_usage", "mimir_voice", "uptime",
    ];
    SHOWN.iter().filter_map(|k| full.get(*k).map(|v| (k.to_string(), v.clone()))).collect::<serde_json::Map<_, _>>().into()
}

fn start_health_http(port: u16, shared: Arc<SharedState>) {
    let _ = get_telemetry_snapshot(true, "", "");
    std::thread::spawn(move || {
        let addr = format!("0.0.0.0:{}", port);
        log_line(&shared.base_dir, &format!("HTTP thread starting to bind on {}", addr));
        let listener = loop {
            match TcpListener::bind(&addr) {
                Ok(l) => {
                    log_line(&shared.base_dir, &format!("Mimir HTTP telemetry server listening on {}", addr));
                    break l;
                }
                Err(e) => {
                    log_line(&shared.base_dir, &format!("HTTP bind on {} waiting ({}), retrying in 1s...", addr, e));
                    std::thread::sleep(Duration::from_secs(1));
                    if shared.stop.load(Ordering::Relaxed) {
                        return;
                    }
                }
            }
        };
        for stream in listener.incoming().flatten() {
            let mut s = stream;
            let _ = s.set_read_timeout(Some(Duration::from_millis(400)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
            let mut data = Vec::with_capacity(4096);
            let mut buf = [0u8; 1024];
            let arrived = Instant::now();
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 || data.len() + n > HTTP_MOST || arrived.elapsed() > HTTP_LONGEST {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header_part = String::from_utf8_lossy(&data[..pos]);
                    let mut clen = 0usize;
                    for line in header_part.lines() {
                        if line.to_ascii_lowercase().starts_with("content-length:") {
                            if let Some((_, val)) = line.split_once(':') {
                                clen = val.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if data.len() >= (pos + 4).saturating_add(clen) {
                        break;
                    }
                } else if data.len() >= 4096 {
                    break;
                }
            }
            if data.is_empty() {
                continue;
            }
            let req_str = String::from_utf8_lossy(&data);
            let head = req_str.split("\r\n\r\n").next().unwrap_or("");
            let caller = s.peer_addr().map_or(Caller::Refused, |a| http_caller(a.ip(), head));
            if caller == Caller::Refused {
                let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = s.shutdown(std::net::Shutdown::Both);
                continue;
            }

            if req_str.starts_with("POST /notify_antigravity") || req_str.starts_with("POST /antigravity_notify") {
                let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                let summary = v["summary"].as_str().unwrap_or("Antigravity finished your task.").to_string();
                let question = v["question"].as_str().unwrap_or("Antigravity has finished your prompt. Would you like to hear what was done?").to_string();
                let details = v["details"].as_str().unwrap_or("").to_string();
                let mut waiting = shared.pending_announcements.lock().unwrap();
                waiting.push_back(AntigravityNotification { summary, question, details });
                while waiting.len() > 20 {
                    waiting.pop_front();
                }
                drop(waiting);
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Both);
                continue;
            }

            if req_str.starts_with("POST /timer") {
                let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                let act = v["action"].as_str().unwrap_or("status");
                let resp_body = if act == "set" {
                    let secs = v["duration_seconds"].as_u64().unwrap_or(300);
                    let label = v["label"].as_str().unwrap_or("");
                    let is_rem = v["is_reminder"].as_bool().unwrap_or(false);
                    let (t, conf) = shared.timer_mgr.lock().unwrap().add_timer(secs, label, is_rem);
                    serde_json::json!({"ok": true, "timer_id": t.id, "confirmation": conf}).to_string()
                } else if act == "cancel" {
                    let query = v["query"].as_str().unwrap_or("");
                    let (ok, conf) = shared.timer_mgr.lock().unwrap().cancel_timer(query);
                    serde_json::json!({"ok": ok, "confirmation": conf}).to_string()
                } else {
                    serde_json::json!({"ok": true, "timers": shared.timer_mgr.lock().unwrap().list_timers()}).to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Both);
                continue;
            }

            let mic = shared.mic_name.lock().unwrap().clone();
            let backend = shared.last_backend.lock().unwrap().clone();
            let mut snap = get_telemetry_snapshot(true, &mic, &backend);
            snap["state"] = serde_json::json!(*shared.status.lock().unwrap());
            snap["advanced_mode"] =
                serde_json::json!(shared.advanced_mode.load(Ordering::Relaxed));
            snap["private_mode"] =
                serde_json::json!(shared.private_mode.load(Ordering::Relaxed));
            snap["muted"] = serde_json::json!(shared.muted.load(Ordering::Relaxed));
            snap["nectar_link"] = nectar::nectar_health_summary();
            snap["timers"] = serde_json::json!(shared.timer_mgr.lock().unwrap().list_timers());
            let body = if caller == Caller::ThisPc { snap.to_string() } else { status_for_home(&snap).to_string() };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    });
}

pub use antigravity::{clean_summary_for_speech, is_human_assistant_reply};

fn normalize_peak(samples: &[f32]) -> Vec<f32> {
    let peak = samples.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    let gain = if peak > 1e-6 {
        (0.70 / peak).clamp(1.0, 80.0)
    } else {
        1.0
    };
    samples
        .iter()
        .map(|&s| (s * gain).clamp(-0.98, 0.98))
        .collect()
}

/// Starts the voice server unless it runs. It also runs Mimir's speech-to-text, in the same Python: one
/// copy of PyTorch and CUDA instead of two, about 2.3 GB less memory (21 Dec). The process, when it was started here.
fn ensure_voice_server(base: &Path, voice_port: u16) -> Option<std::process::Child> {
    let health_url = format!("http://127.0.0.1:{}/health", voice_port);
    if ureq::get(&health_url).timeout(Duration::from_millis(500)).call().is_ok() {
        log_line(base, &format!("Mimir neural voice server already running on :{}", voice_port));
        return None;
    }
    let py_exe = base.join("voice_env\\Scripts\\python.exe");
    let srv_py = base.join("voice_server\\mimir_tts_server.py");
    if !py_exe.exists() || !srv_py.exists() {
        log_line(base, "Mimir voice_env or mimir_tts_server.py not found; using Piper fallback.");
        return None;
    }
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(base.join("mimir_tts.log"));
    let mut cmd = Command::new(&py_exe);
    cmd.arg(&srv_py)
        .env("MIMIR_VOICE_PORT", voice_port.to_string())
        .env("MIMIR_STT_PORT", brain::LOCAL_STT_PORT.to_string())
        .env("VIRTUAL_ENV", base.join("voice_env").to_string_lossy().to_string())
        .current_dir(base)
        .creation_flags(CREATE_NO_WINDOW);
    if let Ok(f) = log_file {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    match cmd.spawn() {
        Ok(child) => {
            log_line(
                base,
                &format!(
                    "Started Mimir RTX 3070 voice server (PID {}) on :{}, with speech-to-text on :{}",
                    child.id(),
                    voice_port,
                    brain::LOCAL_STT_PORT
                ),
            );
            Some(child)
        }
        Err(e) => {
            log_line(base, &format!("Failed starting Mimir voice server: {}", e));
            None
        }
    }
}

/// While his own voice loads after a start. What he says unasked (a timer, the door sensor's battery) waits for it: on
/// 24 Dec "the door sensor still needs charging" came in the backup voice, before the voice server was even started.
static VOICE_LOADING: AtomicBool = AtomicBool::new(false);
/// After that long the backup voice says it: a reminder late is better than none.
const VOICE_LOAD_MAX: Duration = Duration::from_secs(120);

/// Waits until the voice server answers, which it does only when it is ready to speak. False when it ended or took too long.
fn wait_for_voice(voice_port: u16, server: &mut std::process::Child, at_most: Duration) -> bool {
    let health_url = format!("http://127.0.0.1:{}/health", voice_port);
    let t0 = Instant::now();
    while t0.elapsed() < at_most {
        if ureq::get(&health_url).timeout(Duration::from_millis(500)).call().is_ok() {
            return true;
        }
        if !matches!(server.try_wait(), Ok(None)) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

fn shutdown_voice_server(voice_port: u16) {
    let url = format!("http://127.0.0.1:{}/shutdown", voice_port);
    let _ = ureq::post(&url).timeout(Duration::from_millis(400)).send_string("{}");
    let url = format!("http://127.0.0.1:{}/shutdown", brain::LOCAL_STT_PORT);
    let _ = ureq::post(&url).timeout(Duration::from_millis(400)).send_string("{}");
}

/// Mimir's own speech-to-text (whisper-large-v3-turbo on the RTX 3070). It loads its model in the background;
/// until then, and whenever it is down, Groq and the offline model write the words down. It runs inside the
/// voice server that `ensure_voice_server` just started; on its own only when that one did not bring it up.
fn ensure_stt_server(base: &Path, in_voice_server: bool) {
    let port = brain::LOCAL_STT_PORT;
    let up = || ureq::get(&format!("http://127.0.0.1:{}/health", port)).timeout(Duration::from_millis(500)).call().is_ok();
    if in_voice_server {
        // Python and PyTorch take a few seconds to load before the port answers
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_secs(2));
            if up() {
                log_line(base, &format!("Mimir local speech-to-text runs inside the voice server on :{}", port));
                return;
            }
        }
        log_line(base, "The voice server did not bring up speech-to-text; starting it on its own");
    }
    if up() {
        log_line(base, &format!("Mimir local speech-to-text already running on :{}", port));
        return;
    }
    let py_exe = base.join("voice_env\\Scripts\\python.exe");
    let srv_py = base.join("voice_server\\mimir_stt_server.py");
    if !py_exe.exists() || !srv_py.exists() {
        log_line(base, "mimir_stt_server.py not found; speech-to-text stays with Groq.");
        return;
    }
    let mut cmd = Command::new(&py_exe);
    cmd.arg(&srv_py)
        .env("MIMIR_STT_PORT", port.to_string())
        .env("VIRTUAL_ENV", base.join("voice_env").to_string_lossy().to_string())
        .current_dir(base)
        .creation_flags(CREATE_NO_WINDOW);
    match OpenOptions::new().create(true).append(true).open(base.join("mimir_stt.log")).and_then(|f| Ok((f.try_clone()?, f))) {
        Ok((f, f2)) => {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
        }
        Err(_) => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    match cmd.spawn() {
        Ok(child) => log_line(base, &format!("Started Mimir local speech-to-text (Whisper turbo, PID {}) on :{}", child.id(), port)),
        Err(e) => log_line(base, &format!("Failed starting Mimir local speech-to-text: {}", e)),
    }
}

fn handle_interactive_followup(
    prompt_text: &str,
    mic_rx: &std::sync::mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    voice_port: u16,
    piper_exe: &str,
    ryan_onnx: &str,
    base: &Path,
    priv_on: bool,
    spotter: &mut VoskWakeSpotter,
    groq_key: &str,
    update_status: &dyn Fn(&str),
) -> Option<String> {
    // Page Up already cut the reply before this question: the user is about to give a new command,
    // so the question is dropped and the normal Page Up listen takes their words
    if audio::speech_was_cut() {
        return None;
    }
    update_status("speaking");
    let _ = speak_mimir(voice_port, piper_exe, ryan_onnx, prompt_text);
    // After a Page Up cut the user starts answering at once: only let the room settle briefly
    let drain_ms = if audio::speech_was_cut() { 120 } else { 480 };
    drain_mic(mic_rx, Duration::from_millis(drain_ms));
    listen_followup(mic_rx, agc, base, priv_on, spotter, groq_key, update_status)
}

/// Good night shuts the PC down. If Page Up or "Hey Mimir" cut its reply short, the user wants to say
/// something instead, so it is called off.
fn goodnight_called_off_by_cut(base: &Path) -> bool {
    let cut = audio::speech_was_cut();
    if cut {
        log_line(base, "Good night called off: the reply was cut short.");
    }
    cut
}

/// A fresh start for the wake word detector, unless Mimir stopped talking only a moment ago: then a "Hey Mimir" that
/// has already begun stays in it.
fn listen_afresh(kws: &RefCell<NeuralWakeSpotter>) {
    if !ear::is_on() && !ear::has_call() {
        kws.borrow_mut().reset();
        ear::forget();
    }
}

/// The next alert, unless it has to wait: the user has just said "Hey Mimir", or Mimir's own voice is still loading.
fn next_alert<T>(rx: &std::sync::mpsc::Receiver<T>, hold: bool) -> Option<T> {
    if hold {
        return None;
    }
    rx.try_recv().ok()
}

/// Record and transcribe one reply without the wake word (the question was already asked).
fn listen_followup(
    mic_rx: &std::sync::mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    base: &Path,
    priv_on: bool,
    spotter: &mut VoskWakeSpotter,
    groq_key: &str,
    update_status: &dyn Fn(&str),
) -> Option<String> {
    listen_followup_with(mic_rx, agc, base, priv_on, spotter, groq_key, update_status, None, ANSWER_WAIT)
}

/// Seconds an answer may take to begin.
const ANSWER_WAIT: u64 = 7;

/// `listen_followup` whose recording may end at a short pause when the answer is whole (`complete`, such
/// as a yes or a no). The words are written down during the pause either way, so they are ready at once.
#[allow(clippy::too_many_arguments)]
fn listen_followup_with(
    mic_rx: &std::sync::mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    base: &Path,
    priv_on: bool,
    spotter: &mut VoskWakeSpotter,
    groq_key: &str,
    update_status: &dyn Fn(&str),
    complete: Option<fn(&str, bool) -> bool>,
    wait_secs: u64,
) -> Option<String> {
    // Page Up stopped Mimir this turn: no follow-up listen; the next tap or wake word starts afresh
    if audio::speech_was_cut() {
        return None;
    }
    update_status("interactive listening");
    let early = early_end(groq_key, priv_on, complete);
    if let Some(rec) = audio::record_command_raw_guarded_early(mic_rx, agc, wait_secs, 2, None, 0, early.as_ref()) {
        if rec.is_pc_sound() {
            log_line(base, &format!("Follow-up ignored: it was this PC's own sound (match {:.2})", rec.fits_pc));
            return None;
        }
        let text = if let Some(w) = rec.transcript {
            w
        } else if priv_on {
            spotter.transcribe_offline_f32(&rec.samples).unwrap_or_default()
        } else {
            stt_best(groq_key, spotter, &rec.samples, base).map(|(t, _)| t).unwrap_or_default()
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            log_line(base, &format!("User [Interactive]: {}", trimmed));
            overlay::heard(trimmed);
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Speech-to-text: Whisper on this PC first (no daily limit), then Groq, then the offline model, so a command
/// is not lost to "I could not reach transcription" (Groq's 100 a day ran out on 21 Dec).
/// `true` with the words when they came from the offline model.
fn stt_best(groq_key: &str, spotter: &mut VoskWakeSpotter, samples: &[f32], base: &Path) -> Result<(String, bool), String> {
    let wav = floats_to_wav16k(samples);
    let local = match local_stt(&wav) {
        Ok(t) => return Ok((t, false)),
        Err(e) => e,
    };
    match groq_stt(groq_key, &wav) {
        Ok(t) => {
            if !local.contains("not ready") {
                log_line(base, &format!("{}; Groq wrote it down instead", local));
            }
            Ok((t, false))
        }
        Err(cloud) => {
            let offline = spotter
                .transcribe_offline_f32(samples)
                .map_err(|e| format!("{}; {}; the offline model failed too: {}", local, cloud, e))?;
            log_line(base, &format!("Speech-to-text fell back to the offline model ({}; {}); it heard: {}", local, cloud, offline));
            Ok((crate::speech::strip_wake_words(&offline), true))
        }
    }
}

/// "Play for you on Spotify" -> "Play Tere Liye on Spotify": Hindi titles, which speech-to-text takes for English.
fn song_put_right(brain: &mut MimirBrain, text: String, samples: &[f32], offline: bool) -> String {
    if offline || pc::song_request(&text).is_none() {
        return text;
    }
    brain.right_song(&text, &floats_to_wav16k(samples), brain::LOCAL_STT_PORT).unwrap_or(text)
}

/// Writing the words down during pauses (never in private mode).
fn early_end(groq_key: &str, priv_on: bool, complete: Option<fn(&str, bool) -> bool>) -> Option<audio::EarlyEnd> {
    if priv_on || groq_key.is_empty() {
        return None;
    }
    let key = groq_key.to_string();
    Some(audio::EarlyEnd {
        transcribe: Arc::new(move |mut clip: Vec<f32>| {
            audio::normalize_recording(&mut clip);
            let wav = floats_to_wav16k(trim_trailing_silence_for_stt(&clip));
            local_stt(&wav).or_else(|_| groq_stt(&key, &wav)).ok()
        }),
        is_complete: complete,
        is_switch: early_switch,
        only_wake: crate::speech::is_only_wake,
        nothing: |_| false,
        holds_request,
        quick: quick_words,
    })
}

/// "So ...", a cough, or what speech-to-text makes of a noise.
fn no_request(raw: &str) -> bool {
    is_non_command_after_wake(&request_in(raw, false), 48000) || is_hint_echo(raw)
}

/// The words in a short clip, from the speech-to-text on this PC only: this runs after many a "Hey Mimir", so
/// it must not use up Groq's 100 a day.
fn quick_words(mut clip: Vec<f32>) -> Option<String> {
    audio::normalize_recording(&mut clip);
    let words = local_stt(&floats_to_wav16k(trim_trailing_silence_for_stt(&clip))).ok();
    #[cfg(test)]
    if std::env::var("MIMIR_REPLAY_VERBOSE").is_ok() {
        println!("    quick look at {:.1} s: {:?}", clip.len() as f32 / 16000.0, words);
    }
    words
}

/// The request in what speech-to-text wrote. `one_breath`: the recording starts with "Hey Mimir" itself.
fn request_in(raw: &str, one_breath: bool) -> String {
    if one_breath {
        crate::speech::after_wake(raw)
    } else {
        crate::speech::strip_wake_words(raw)
    }
}

/// Whether the 4 s around a wake word after which nothing was said hold a request: "Hey Mimir, what's the time?" in
/// one breath, with the tune or a song over half of it.
fn holds_request(raw: &str) -> bool {
    let text = request_in(raw, true);
    if is_non_command_after_wake(&text, 48000) || crate::speech::is_only_wake(raw) || is_hint_echo(raw) {
        return false;
    }
    let heard_wake = crate::speech::strip_wake_words(raw).trim().len() < raw.trim().len();
    desk::is_complete_command(&text)
        || text.trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("stop")
        || crate::speech::is_request(&text)
        || (heard_wake && text.split_whitespace().count() >= 2)
}

/// A whole command Mimir runs on its own, wake words left out: the recording may stop at a short pause.
fn early_complete(raw: &str, one_breath: bool) -> bool {
    desk::is_complete_command(&request_in(raw, one_breath))
}

/// "Turn on the tube light."
fn early_switch(raw: &str, one_breath: bool) -> bool {
    home::switches_now(&request_in(raw, one_breath))
}

fn early_yes_no(raw: &str, _one_breath: bool) -> bool {
    desk::is_yes_no(raw)
}

/// After "Show numbers": "seven", "double click 12", or any whole command instead.
fn early_number(raw: &str, one_breath: bool) -> bool {
    marks::is_number_answer(raw) || early_answer(raw, one_breath)
}

/// Speech-to-text sometimes repeats the hint it was given (`stt_prompt`) when it hears only music: "Mimir, Alex,
/// NectarLink, Immich, ...". One or two of its commands in a row are the user, a longer stretch or its names are not.
fn is_hint_echo(text: &str) -> bool {
    let plain = |t: &str| -> Vec<String> {
        t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
    };
    let said = plain(text);
    if said.len() < 3 {
        return false;
    }
    // the hint's words, each with the number of the phrase it stands in
    let hint: Vec<(String, usize)> = brain::stt_prompt()
        .split(['.', ','])
        .enumerate()
        .flat_map(|(i, part)| plain(part).into_iter().map(move |w| (w, i)))
        .collect();
    let names = hint.iter().position(|(w, _)| w == "mimir").unwrap_or(hint.len());
    let place = |run: &[String]| {
        (0..=hint.len().saturating_sub(run.len())).find(|&k| hint[k..].iter().map(|h| &h.0).take(run.len()).eq(run.iter()))
    };
    if let Some(k) = place(&said) {
        let parts = hint[k + said.len() - 1].1 - hint[k].1 + 1;
        if parts >= 3 || (parts >= 2 && k >= names) {
            return true;
        }
    }
    said.windows(5).any(|run| place(run).is_some_and(|k| k >= names))
}

/// Where the time of one request went, counted from the moment the user stopped talking.
struct Timing {
    rec_end: Instant,
    tail: Duration,
    ended_early: bool,
    /// None: the words were already written down at the pause
    stt: Option<f32>,
    brain: f32,
}

impl Timing {
    fn line(&self, first_audio: Option<Instant>, acted: Option<Instant>) -> String {
        let since_stop = |t: Instant| (t.saturating_duration_since(self.rec_end) + self.tail).as_secs_f32();
        let end = if self.ended_early { "ended early" } else { "full pause" };
        let stt = match self.stt {
            Some(s) => format!("{:.2}s", s),
            None => "ready at the pause".to_string(),
        };
        let result = match (first_audio, acted) {
            (Some(t), _) => format!("first word at {:.2}s", since_stop(t)),
            (None, Some(t)) => format!("done at {:.2}s", since_stop(t)),
            (None, None) => "nothing played".to_string(),
        };
        format!(
            "Timing after you stopped talking: recording ran on {:.2}s ({}), STT {}, brain {:.2}s, {}",
            self.tail.as_secs_f32(),
            end,
            stt,
            self.brain,
            result
        )
    }
}

/// Why a recording may not have been the user at all: the PC's own song or video, or a film or people in the
/// room that went on without a pause. Then only music and volume commands run (see `MimirBrain::ask`).
/// `wake`: loudness of the wake word, of the time before it, and of the quiet room.
fn background_sound(rec: &audio::Recording, wake: Option<(f32, f32, f32)>) -> Option<String> {
    if rec.looked_back && wake.is_some_and(|(word, before, _)| word < before * 2.0) {
        return Some("it was said around a wake word that did not stand out from the sound before it".to_string());
    }
    if rec.is_pc_sound() {
        return Some(format!("this PC was playing it (match {:.2}, {} chunks louder)", rec.fits_pc, rec.voice_chunks));
    }
    let (word, before, room) = wake?;
    // 22 Dec: a song woke Mimir and paused between two lines. In 40 such wakes the "word" was at most 4.7 dB above the
    // music; the user's own were 6.5 dB and more above it, but for one.
    if rec.fits_pc > 0.0 && word < before * 1.75 {
        return Some("this PC was playing, and the wake word was no louder than that".to_string());
    }
    (rec.ran_out && before > room * 2.5 && word < before * 2.0)
        .then(|| "it went on without a pause, and was as loud before the wake word".to_string())
}

/// The same question once the words are known: while the PC plays, "So true. So true. You must go." is a chorus,
/// unless the wake word stood far above the music (10 dB).
fn sung(fits_pc: f32, wake: Option<(f32, f32, f32)>, words: &str) -> Option<String> {
    let clear = wake.is_some_and(|(word, before, _)| word >= before * 3.2);
    (fits_pc > 0.0 && !clear && crate::speech::says_it_twice(words))
        .then(|| "this PC was playing, and the words repeat like a chorus".to_string())
}

/// A timer that is up: the line on the phone, and the words Mimir says.
fn timer_alert(t: &timer::Timer) -> (String, String) {
    if t.is_reminder {
        (format!("Reminder: {}", t.label), format!("Reminder: {}.", t.label))
    } else {
        (format!("Timer finished: {}", t.label), format!("Your {} timer is up!", t.label))
    }
}

/// Says a reply, or shows it in the pill when it is an instant command that says nothing.
fn say_or_show(
    brain: &mut MimirBrain,
    reply: &str,
    voice_port: u16,
    piper_exe: &str,
    ryan_onnx: &str,
    update_status: &dyn Fn(&str),
) {
    if std::mem::take(&mut brain.pending_silent_tts) {
        if brain.pending_quiet_question {
            overlay::ask(reply);
        } else {
            overlay::done(reply);
        }
    } else {
        update_status("speaking");
        let _ = speak_mimir(voice_port, piper_exe, ryan_onnx, reply);
    }
}

/// Mimir's reply ends in a question ("Done. Anything else?"), so the next words answer it.
fn reply_asks(reply: &str) -> bool {
    reply.trim_end().trim_end_matches(['"', '\'', ')', '”', '’']).ends_with('?')
}

/// An answer that is whole at a short pause: a yes or a no, "no thanks", or a whole command.
fn early_answer(raw: &str, one_breath: bool) -> bool {
    desk::is_yes_no(raw) || crate::speech::is_dismissal(raw) || early_complete(raw, one_breath)
}

/// Mimir asked something, so the next words are the answer, no wake word needed: a confirm ("Say yes to
/// press Send"), a question shown in the pill ("Copy “a.pdf” and 2 more?"), or any spoken reply that
/// ends in a question ("Anything else?"). Up to three questions in a row; "no thanks" or silence ends
/// it. Returns the last reply given.
#[allow(clippy::too_many_arguments)]
fn answer_followups(
    brain: &mut MimirBrain,
    first_reply: &str,
    mic_rx: &std::sync::mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    base: &Path,
    priv_on: bool,
    spotter: &mut VoskWakeSpotter,
    groq_key: &str,
    voice_port: u16,
    piper_exe: &str,
    ryan_onnx: &str,
    update_status: &dyn Fn(&str),
) -> Option<String> {
    let mut reply = first_reply.to_string();
    let mut last = None;
    // "Sure, man. Thanks." ends the talk (23 Dec: the listening went on, and took a word to somebody else for a request)
    let mut thanked = false;
    for round in 0..20 {
        // Somebody who is having a hard time can go on, also after an answer that asked nothing
        let stays = brain.stays_and_listens(round > 0) && !thanked;
        if round >= 4 && !stays {
            break;
        }
        let confirm = std::mem::take(&mut brain.pending_answer_followup);
        let quiet = std::mem::take(&mut brain.pending_quiet_question);
        // "Which number?": saying nothing is fine, the numbers stay a while longer
        let pick = std::mem::take(&mut brain.pending_number_pick);
        let open = !confirm && !quiet && (stays || (round < 3 && reply_asks(&reply))) && !brain.has_own_followup();
        if !(confirm || quiet || open) {
            break;
        }
        let complete: fn(&str, bool) -> bool = match (pick, confirm || quiet) {
            (true, _) => early_number,
            (_, true) => early_yes_no,
            // a short pause does not end what is hard to say
            _ if stays => |_, _| false,
            _ => early_answer,
        };
        let wait_secs = if stays { 15 } else { ANSWER_WAIT };
        let Some(heard) =
            listen_followup_with(mic_rx, agc, base, priv_on, spotter, groq_key, update_status, Some(complete), wait_secs)
        else {
            if (confirm || quiet) && !pick {
                brain.cancel_press_confirm();
                overlay::note("No answer, so I left it");
            } else {
                overlay::hide();
            }
            break;
        };
        let answer = crate::speech::strip_wake_words(&heard);
        if is_self_echo(&answer, &reply) {
            log_line(base, "The answer was Mimir's own voice; back to the wake word.");
            if confirm || quiet {
                brain.cancel_press_confirm();
            }
            overlay::hide();
            break;
        }
        let (enough, noise) = (crate::speech::is_dismissal(&answer), crate::speech::is_noise_phrase(&answer, true));
        if (open || pick) && !brain.awaiting_answer() && (enough || noise) {
            log_line(base, &format!("Follow-up closed: {}", answer.trim()));
            marks::clear();
            if stays && enough && !noise {
                // "No." from somebody who is sad does not get a bare "Okay"
                let bye = feel::NO_NEED_TO_TALK;
                feel::say_softly(bye);
                say_or_show(brain, bye, voice_port, piper_exe, ryan_onnx, update_status);
                drain_mic(mic_rx, Duration::from_millis(240));
                last = Some(bye.to_string());
            } else {
                overlay::done("Okay");
            }
            break;
        }
        thanked = crate::speech::only_thanks(&answer);
        match brain.ask(&answer) {
            Ok(r) => {
                log_line(base, &format!("Mimir ({}): {}", brain.last_backend, r));
                if let Some(page) = brain.pending_brave_timer.take() {
                    let base_c = base.to_path_buf();
                    std::thread::spawn(move || pc::open_brave_timer(&base_c, &page));
                }
                say_or_show(brain, &r, voice_port, piper_exe, ryan_onnx, update_status);
                drain_mic(mic_rx, Duration::from_millis(240));
                reply = r;
                last = Some(reply.clone());
            }
            Err(e) => {
                log_line(base, &format!("Follow-up error: {}", e));
                break;
            }
        }
    }
    last
}

fn is_non_command_after_wake(cleaned_cmd: &str, samples_len: usize) -> bool {
    // "Hey Mimir, seven" while the numbers are on the screen
    if marks::is_number_answer(cleaned_cmd) {
        return false;
    }
    let trimmed = cleaned_cmd.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | '-' | '"' | '\'')
    });
    if trimmed.len() <= 1 || crate::speech::is_babble(trimmed) || trimmed.eq_ignore_ascii_case("music") {
        return true;
    }
    let norm_words: Vec<String> = trimmed
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if norm_words.is_empty() {
        return true;
    }
    let joined = norm_words.join(" ");

    // Pure Whisper silence/fan/echo hallucinations must NEVER trigger LLM/TTS regardless of trailing silence length
    const ALWAYS_SILENCE_ARTIFACTS: &[&str] = &[
        "oh",
        "ah",
        "uh",
        "um",
        "hmm",
        "hm",
        "erm",
        "huh",
        "mm",
        "mhm",
        "mm hmm",
        "you",
        "so",
        "thank you",
        "thank you for watching",
        "thanks for watching",
        "bye",
        "the",
        "it",
        "i'm",
        "i'm sorry",
    ];
    if ALWAYS_SILENCE_ARTIFACTS.contains(&joined.as_str()) {
        return true;
    }
    // Decline repeated single-filler Whisper loops like "so, so, so" or "oh oh"
    if norm_words.len() <= 5
        && norm_words
            .iter()
            .all(|w| matches!(w.as_str(), "so" | "oh" | "ah" | "uh" | "um" | "hmm" | "hm" | "you" | "mm" | "bye"))
    {
        return true;
    }

    // Short conversational interjections when total clip is short (<3.5s including 2s trailing silence)
    if samples_len <= 56000 {
        const SHORT_FILLERS: &[&str] = &["hey", "hi", "thanks", "okay", "ok", "yeah", "yea", "no"];
        if SHORT_FILLERS.contains(&joined.as_str()) {
            return true;
        }
    }
    false
}

/// Borderline neural wake detections (<0.94 confidence) vetoed ONLY when unconstrained offline Vosk
/// clearly transcribes multiple ordinary TV/chatter words with zero wake-like phonetics.
fn is_clearly_non_wake_tv_speech(vosk_txt: &str, min_words: usize) -> bool {
    let words: Vec<String> = vosk_txt
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < min_words {
        return false;
    }
    !words.iter().any(|w| {
        matches!(w.as_str(), "hey" | "hay" | "hi")
            || w.contains("mim")
            || w.contains("meem")
            || w.contains("mem")
            || w.contains("mir")
            || w.contains("mill")
            || w.contains("meer")
            || w.contains("mere")
            || w.contains("may")
            || w.contains("mey")
            || w.contains("amir")
    })
}

/// A wake below 0.94 is dropped when the offline listener clearly heard other words.
fn wake_vetoed(hit: &NeuralWakeHit, heard: &str) -> bool {
    is_clearly_non_wake_tv_speech(heard, if hit.peak_prob < 0.85 { 3 } else { 4 })
}

fn voice_worker(shared: Arc<SharedState>, env: HashMap<String, String>) {
    let base = &shared.base_dir;
    let voice_port = shared.voice_port;
    let base_voice = base.clone();
    VOICE_LOADING.store(true, Ordering::SeqCst);
    std::thread::spawn(move || {
        let server = ensure_voice_server(&base_voice, voice_port);
        let started = server.is_some();
        let base_wait = base_voice.clone();
        std::thread::spawn(move || {
            if let Some(mut server) = server {
                let t0 = Instant::now();
                let ready = wait_for_voice(voice_port, &mut server, VOICE_LOAD_MAX);
                let how = if ready { "Mimir's own voice is ready" } else { "Mimir's own voice did not load, so the backup voice speaks" };
                log_line(&base_wait, &format!("{} ({:.1} s after its start)", how, t0.elapsed().as_secs_f32()));
            }
            VOICE_LOADING.store(false, Ordering::SeqCst);
        });
        ensure_stt_server(&base_voice, started);
    });

    let vosk_model_dir = base.join("models\\vosk-model-small-en-in-0.4");
    let piper_exe = base.join("piper\\piper\\piper.exe").to_string_lossy().to_string();
    let ryan_onnx = base
        .join("models\\piper-ryan\\en_US-ryan-medium.onnx")
        .to_string_lossy()
        .to_string();

    let mut spotter = match VoskWakeSpotter::new(base, &vosk_model_dir) {
        Ok(s) => s,
        Err(e) => {
            log_line(base, &format!("FATAL Vosk init failed: {}", e));
            return;
        }
    };
    // Shared with `ear`, which listens while Mimir talks
    let kws = match NeuralWakeSpotter::load_default(base) {
        Ok(k) => Rc::new(RefCell::new(k)),
        Err(e) => {
            log_line(base, &format!("FATAL Neural KWS init failed: {}", e));
            return;
        }
    };
    if let Some(why) = personal::problem() {
        log_line(base, &format!("personal.json could not be read, so Mimir knows only the example home: {}", why));
    }
    log_line(
        base,
        &format!("OpenWakeWord Google Speech-Embedding Spotter loaded (thresh={:.2})", kws.borrow().threshold),
    );

    let ha_url = env
        .get("HA_URL")
        .cloned()
        .unwrap_or_else(|| "http://homeassistant.local:8123".into());
    let ha_token = env.get("HA_TOKEN").cloned().unwrap_or_default();
    let groq_key = env.get("GROQ_API_KEY").cloned().unwrap_or_default();
    let ssh_alias = env
        .get("SSH_SERVER_ALIAS")
        .cloned()
        .unwrap_or_else(|| "server".into());

    let mut ics_urls = Vec::new();
    for key in ["GCAL_ICS_URL", "CALENDAR_ICS_URLS"] {
        if let Some(raw) = env.get(key) {
            for u in raw.split([',', ';']) {
                let s = u.trim();
                if s.starts_with("http://") || s.starts_with("https://") {
                    ics_urls.push(s.to_string());
                }
            }
        }
    }
    let cal_mgr = Arc::new(Mutex::new(calendar::CalendarManager::load(Some(base.clone()), ics_urls)));
    let profile_mem = Arc::new(Mutex::new(memory::ProfileMemory::load_or_default(Some(base.join("mimir_profile.json")))));

    let door_ha = HaClient::new(ha_url.clone(), ha_token.clone());
    let mut brain = MimirBrain::new(groq_key.clone(), HaClient::new(ha_url, ha_token).with_cache_dir(base.clone()))
        .with_timer_mgr(shared.timer_mgr.clone())
        .with_calendar_mgr(cal_mgr.clone())
        .with_profile(profile_mem.clone());
    brain.voice_port = voice_port;
    brain::start_other_ai(&env, base.join("gemini_keys.env"));
    brain::look_up_early();
    pc::look_up_apps_soon();
    let ha_stop = shared.clone();
    brain.ha.start_background_refresh(move || ha_stop.stop.load(Ordering::Relaxed));
    let wake_chime = build_wake_detected_chime();
    let done_chime = build_done_detection_chime();
    let soft_pip = build_soft_pip();
    let mut agc = SoftMicAgc::new();

    let update_status = |st: &str| {
        overlay::status(st);
        *shared.status.lock().unwrap() = st.to_string();
        let h = *shared.hwnd.lock().unwrap();
        if h != 0 {
            unsafe {
                PostMessageW(h as HWND, WM_UPDATE_TRAY_TIP, 0, 0);
            }
        }
    };

    let mut last_tts_reply = String::new();
    let mut last_tts_end = Instant::now() - Duration::from_secs(60);
    let mut adv_idle_start = Instant::now();
    let mut idle_watch = IdleCheckinWatch::new();

    let (bat_tx, bat_rx) = std::sync::mpsc::sync_channel::<(String, bool)>(8);
    let stop_shared = shared.clone();
    std::thread::spawn(move || {
        let mut mon = nectar::PhoneBatteryMonitor::new();
        for _ in 0..3 {
            if stop_shared.stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        while !stop_shared.stop.load(Ordering::Relaxed) {
            if let Some((pct, state, _charger)) = nectar::live_phone_battery().filter(|_| !nectar::battery_alerts_off()) {
                let now_s = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                if let Some(alert) = mon.evaluate(pct, &state, now_s) {
                    let _ = bat_tx.try_send(alert);
                }
            }
            for _ in 0..15 {
                if stop_shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });

    // Other AI tools on this PC may have Mimir say, show or ask something (mcp.rs)
    let (mcp_tx, mcp_rx) = std::sync::mpsc::channel::<mcp::Job>();
    let mcp_state = shared.clone();
    mcp::serve(mcp_tx, move || {
        let mic = if mcp_state.muted.load(Ordering::Relaxed) { "off" } else { "on" };
        let doing = mcp_state.status.lock().unwrap().clone();
        let timers = mcp_state.timer_mgr.lock().unwrap().status_summary();
        format!("Mimir's state: {}. The microphone is {}. {}", doing, mic, timers)
    });

    // Door sensor battery: Home Assistant decides "low" (under 20% and not on USB); say it once per low spell.
    let (door_tx, door_rx) = std::sync::mpsc::sync_channel::<String>(2);
    let door_stop = shared.clone();
    std::thread::spawn(move || {
        let mut watch = DoorBatteryWatch::default();
        while !door_stop.stop.load(Ordering::Relaxed) {
            if let Ok(low) = door_ha.get_state("binary_sensor.door_node_battery_low") {
                let pct = door_ha.get_state(battery::SENSOR).unwrap_or_default();
                // its own "nearly empty", or the level he asked to be told at
                if let Some(msg) = watch.evaluate(&low, &pct).or_else(|| battery::due(&pct)) {
                    let _ = door_tx.try_send(msg);
                }
            }
            for _ in 0..300 {
                if door_stop.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });

    while !shared.stop.load(Ordering::Relaxed) {
        let mic = match open_wasapi_16k() {
            Ok(m) => m,
            Err(e) => {
                log_line(base, &format!("Mic open failed: {}, retrying in 3s...", e));
                update_status("mic error");
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        *shared.mic_name.lock().unwrap() = mic.device_name.clone();
        log_line(
            base,
            &format!("Mimir listening on WASAPI [{}] on PC for 'Hey Mimir'", mic.device_name),
        );
        let ear_shared = shared.clone();
        ear::open(mic.rx.clone(), kws.clone(), move || ear_shared.muted.load(Ordering::Relaxed));
        update_status("listening");

        let mut pre_buf: VecDeque<(Vec<f32>, f32)> = VecDeque::with_capacity(55);
        let mut was_muted = false;

        while !shared.stop.load(Ordering::Relaxed) {
            // Back at standby: a Page Up stop from the last turn has done its job; later speech
            // (timers, alerts) must be heard again
            audio::take_speech_cut();
            // "Hey Mimir" while he talked: that comes first, the alerts wait
            let called = ear::has_call();
            // Nor does he speak up unasked before his own voice has loaded
            let hold = called || VOICE_LOADING.load(Ordering::SeqCst);
            let adv_on = shared.advanced_mode.load(Ordering::Relaxed);
            let priv_on = shared.private_mode.load(Ordering::Relaxed);
            brain.advanced_mode_active = adv_on;
            brain.private_mode = priv_on;
            let standby_label = || {
                if shared.private_mode.load(Ordering::Relaxed) {
                    "private offline"
                } else {
                    "listening"
                }
            };

            let muted_now = shared.muted.load(Ordering::Relaxed);
            // Page Up tap while the microphone is off: take this one command, then the mic goes off again
            let one_shot_while_muted = muted_now && shared.manual_trigger.load(Ordering::SeqCst);
            if muted_now && !one_shot_while_muted {
                if !was_muted {
                    was_muted = true;
                    pre_buf.clear();
                    kws.borrow_mut().reset();
                    ear::forget();
                    spotter.reset();
                    shared.manual_trigger.store(false, Ordering::SeqCst);
                    update_status("muted");
                }
                while let Ok(job) = mcp_rx.try_recv() {
                    log_line(base, &format!("Another tool, shown only as the microphone is off: {}", job.text));
                    overlay::note(&job.text);
                    let _ = job.reply.send(Err("Mimir's microphone is off right now, so this was only shown on the screen.".into()));
                }
                // The microphone is off, the clock is not: a timer or a reminder still rings. Nobody can answer, so
                // nothing is asked.
                let rung = if hold { Vec::new() } else { shared.timer_mgr.lock().unwrap().poll_expired() };
                let due_events = if hold { Vec::new() } else { brain.calendar_mgr.lock().unwrap().poll_due_events() };
                let due = rung.iter().map(timer_alert).map(|(phone, words)| (Some(phone), words)).chain(due_events.iter().map(|e| {
                    (e.notify_phone.then(|| format!("Schedule: {}", e.title)), format!("Scheduled reminder on your calendar: {}.", e.title))
                }));
                for (phone, words) in due {
                    log_line(base, &format!("Rings although the microphone is off: {}", words));
                    if let Some(title) = phone {
                        std::thread::spawn(move || {
                            let _ = nectar::notify_phone(&title);
                        });
                    }
                    let _ = play_f32_wasapi(&wake_chime, 24000);
                    let _ = play_f32_wasapi(&soft_pip, 44100);
                    update_status("speaking");
                    let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &words);
                    last_tts_end = Instant::now();
                    update_status("muted");
                }
                match mic.rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(_) => {
                        while mic.rx.try_recv().is_ok() {}
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        log_line(base, "Mic stream disconnected, reopening...");
                        break;
                    }
                }
                continue;
            } else if one_shot_while_muted {
                // stale audio from while the mic was off must not count; re-enter muted state afterwards
                while mic.rx.try_recv().is_ok() {}
                pre_buf.clear();
                was_muted = false;
            } else if was_muted {
                was_muted = false;
                while mic.rx.try_recv().is_ok() {}
                pre_buf.clear();
                kws.borrow_mut().reset();
                spotter.reset();
                update_status(if adv_on {
                    if priv_on { "private + adv" } else { "advanced live" }
                } else {
                    standby_label()
                });
            }

            // 1. Check expired timers / recurring alarms & push phone notifications
            let expired_timers = if hold { Vec::new() } else { shared.timer_mgr.lock().unwrap().poll_expired() };
            for timer in expired_timers {
                log_line(base, &format!("Timer '{}' ({}s) EXPIRED!", timer.label, timer.duration_secs));
                let (phone_title, words) = timer_alert(&timer);
                std::thread::spawn(move || {
                    let _ = nectar::notify_phone(&phone_title);
                });
                let _ = play_f32_wasapi(&wake_chime, 24000);
                let _ = play_f32_wasapi(&soft_pip, 44100);
                let msg = format!("{} Would you like me to dismiss it or add more time?", words);
                if let Some(reply) = handle_interactive_followup(
                    &msg,
                    &mic.rx,
                    &mut agc,
                    voice_port,
                    &piper_exe,
                    &ryan_onnx,
                    base,
                    priv_on,
                    &mut spotter,
                    &groq_key,
                    &update_status,
                ) {
                    let lower = reply.to_ascii_lowercase();
                    if lower.contains("dismiss") || lower.contains("stop") || lower.contains("cancel") || lower.contains("okay") || lower.contains("thank") || lower.contains("got it") {
                        update_status("speaking");
                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, "Timer dismissed.");
                        drain_mic(&mic.rx, Duration::from_millis(240));
                    } else if lower.contains("add") || lower.contains("snooze") || lower.contains("more") {
                        let extra_secs = home::first_length(&lower).unwrap_or(300);
                        let (_, conf) = shared.timer_mgr.lock().unwrap().add_timer(extra_secs, &timer.label, timer.is_reminder);
                        update_status("speaking");
                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &conf);
                        drain_mic(&mic.rx, Duration::from_millis(240));
                    } else if let Ok(brain_reply) = brain.ask(&reply) {
                        log_line(base, &format!("Mimir ({}): {}", brain.last_backend, brain_reply));
                        update_status("speaking");
                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &brain_reply);
                        drain_mic(&mic.rx, Duration::from_millis(240));
                    }
                }
                last_tts_end = Instant::now();
                update_status(standby_label());
            }

            // 1b. Check due calendar events & alert PC + phone automatically
            let due_events = if hold { Vec::new() } else { brain.calendar_mgr.lock().unwrap().poll_due_events() };
            for ev in due_events {
                log_line(base, &format!("Calendar event DUE: '{}'", ev.title));
                if ev.notify_phone {
                    let t_push = format!("Schedule: {}", ev.title);
                    std::thread::spawn(move || {
                        let _ = nectar::notify_phone(&t_push);
                    });
                }
                let _ = play_f32_wasapi(&wake_chime, 24000);
                update_status("speaking");
                let _ = speak_mimir(
                    voice_port,
                    &piper_exe,
                    &ryan_onnx,
                    &format!("Scheduled reminder on your calendar: {}.", ev.title),
                );
                drain_mic(&mic.rx, Duration::from_millis(240));
                last_tts_end = Instant::now();
                update_status(standby_label());
            }

            // 1c. Proactive phone battery alerts (< 30% low battery & premature unplug alerts)
            while let Some((bat_msg, is_unplug)) = next_alert(&bat_rx, hold) {
                log_line(base, &format!("Phone battery alert (unplug={}): {}", is_unplug, bat_msg));
                if !is_unplug {
                    let _ = std::thread::spawn(|| {
                        let _ = nectar::notify_phone("Phone battery below 30%");
                    });
                }
                let _ = play_f32_wasapi(&soft_pip, 44100);
                update_status("speaking");
                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &bat_msg);
                nectar::battery_alert_said();
                drain_mic(&mic.rx, Duration::from_millis(240));
                last_tts_end = Instant::now();
                update_status(standby_label());
            }



            // 1d. Door sensor battery low (the phone gets its own push from Home Assistant)
            while let Some(door_msg) = next_alert(&door_rx, hold) {
                log_line(base, &format!("Door sensor battery alert: {}", door_msg));
                let _ = play_f32_wasapi(&soft_pip, 44100);
                update_status("speaking");
                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &door_msg);
                drain_mic(&mic.rx, Duration::from_millis(240));
                last_tts_end = Instant::now();
                update_status(standby_label());
            }

            // 1d1. What was still under way when the answer was given, and went wrong ("Spotify didn't start that, lad")
            if let Some(msg) = (!hold).then(media::take_later).flatten() {
                log_line(base, &format!("Said afterwards: {}", msg));
                update_status("speaking");
                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &msg);
                drain_mic(&mic.rx, Duration::from_millis(240));
                last_tts_end = Instant::now();
                update_status(standby_label());
            }

            // 1d2. Another AI tool on this PC has something to say or to ask (mcp.rs)
            while let Some(job) = next_alert(&mcp_rx, hold) {
                log_line(base, &format!("Another tool {}: {}", if job.is_question { "asks" } else { "says" }, job.text));
                let answer = if job.is_question && priv_on {
                    Err("Mimir is in private mode, so his answers stay on this PC.".to_string())
                } else {
                    let _ = play_f32_wasapi(&soft_pip, 44100);
                    if job.is_question {
                        let said = handle_interactive_followup(
                            &job.text,
                            &mic.rx,
                            &mut agc,
                            voice_port,
                            &piper_exe,
                            &ryan_onnx,
                            base,
                            priv_on,
                            &mut spotter,
                            &groq_key,
                            &update_status,
                        );
                        overlay::done(if said.is_some() { "Passed it on" } else { "No answer, so I left it" });
                        said.map(|s| speech::strip_wake_words(&s)).ok_or_else(|| "He gave no answer.".to_string())
                    } else {
                        update_status("speaking");
                        let spoken = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &job.text);
                        drain_mic(&mic.rx, Duration::from_millis(240));
                        spoken.map(|_| "Said.".to_string()).map_err(|e| format!("Mimir could not say it: {}", e))
                    }
                };
                let _ = job.reply.send(answer);
                last_tts_end = Instant::now();
                update_status(standby_label());
            }

            // 1e. Occasional idle check-in: when nothing is playing and PC has been quiet (1.5-15 min),
            // Mimir can ask if the user is okay or start a natural conversation on his own.
            if !adv_on
                && !muted_now
                && !hold
                && !one_shot_while_muted
                && !shared.manual_trigger.load(Ordering::Relaxed)
                && idle_watch.ready_to_probe(Instant::now(), brain.last_interaction_at(), last_tts_end)
            {
                idle_watch.mark_probed(Instant::now());
                if let Some(ctx) = pc::check_idle_quiet_context(90, 900) {
                    let opener = brain.generate_idle_opener(ctx.idle_secs, &ctx.fg_exe, &ctx.fg_title);
                    if !shared.muted.load(Ordering::Relaxed)
                        && pc::pc_idle_secs() >= 60
                        && !audio::speech_was_cut()
                    {
                        log_line(
                            base,
                            &format!(
                                "Proactive idle check-in (idle={}s, fg='{}', {}): {}",
                                ctx.idle_secs, ctx.fg_exe, brain.last_backend, opener
                            ),
                        );
                        let _ = play_f32_wasapi(&soft_pip, 44100);
                        update_status("speaking");
                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &opener);
                        // only the question about something heavy he was told is said softly
                        if feel::pace(&opener).is_some() {
                            feel::asked_about_worry();
                        }
                        drain_mic(&mic.rx, Duration::from_millis(480));
                        last_tts_reply = opener;
                        last_tts_end = Instant::now();
                        let mut dismissed = false;
                        for turn_idx in 0..20 {
                            if turn_idx >= 3 && !brain.stays_and_listens(true) {
                                break;
                            }
                            let Some(reply) = listen_followup(
                                &mic.rx,
                                &mut agc,
                                base,
                                priv_on,
                                &mut spotter,
                                &groq_key,
                                &update_status,
                            ) else {
                                break;
                            };
                            if is_non_command_after_wake(&reply, 32000)
                                || (last_tts_end.elapsed() < Duration::from_secs(6)
                                    && is_self_echo(&reply, &last_tts_reply))
                            {
                                log_line(base, &format!("Idle check-in ignored noise/echo: {}", reply));
                                break;
                            }
                            if is_idle_dismiss(&reply) {
                                dismissed = true;
                                update_status("speaking");
                                let bye = "Fair enough, lad. I'll keep quiet.";
                                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, bye);
                                drain_mic(&mic.rx, Duration::from_millis(320));
                                last_tts_reply = bye.to_string();
                                last_tts_end = Instant::now();
                                break;
                            }
                            if let Ok(ans) = brain.ask(&reply) {
                                if brain.last_reply_sensitive {
                                    log_line(base, &format!("Mimir ({}): [Private Nectar Link response spoken locally — redacted]", brain.last_backend));
                                } else {
                                    log_line(base, &format!("Mimir ({}): {}", brain.last_backend, ans));
                                }
                                update_status("speaking");
                                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &ans);
                                let drain_ms = if brain.last_reply_sensitive { 320 } else { 240 };
                                drain_mic(&mic.rx, Duration::from_millis(drain_ms));
                                last_tts_reply = ans;
                                last_tts_end = Instant::now();
                                if let Some(next_priv) = brain.pending_private_mode.take() {
                                    shared.private_mode.store(next_priv, Ordering::SeqCst);
                                    brain.private_mode = next_priv;
                                }
                                if let Some(next_adv) = brain.pending_advanced_mode.take() {
                                    shared.advanced_mode.store(next_adv, Ordering::SeqCst);
                                    brain.advanced_mode_active = next_adv;
                                    adv_idle_start = Instant::now();
                                    if next_adv {
                                        let _ = play_f32_wasapi(&soft_pip, 44100);
                                        drain_mic(&mic.rx, Duration::from_millis(120));
                                        break;
                                    }
                                }
                                if std::mem::take(&mut brain.pending_goodnight) && !goodnight_called_off_by_cut(base) {
                                    run_goodnight(&ssh_alias, base);
                                    break;
                                }
                                if (turn_idx < 2 || brain.stays_and_listens(true)) && !shared.muted.load(Ordering::Relaxed) && !audio::speech_was_cut() {
                                    let _ = play_f32_wasapi(&soft_pip, 44100);
                                    drain_mic(&mic.rx, Duration::from_millis(120));
                                }
                            } else {
                                break;
                            }
                        }
                        idle_watch.record_checkin(Instant::now(), dismissed);
                        pre_buf.clear();
                        spotter.reset();
                        listen_afresh(&kws);
                        update_status(standby_label());
                    }
                }
            }

            if adv_on && !one_shot_while_muted {
                // a "Hey Mimir" while he talked only had to stop him: this mode listens anyway
                let _ = ear::take_call();
                pre_buf.clear();
                spotter.reset();
                listen_afresh(&kws);
                update_status(if priv_on { "private + adv" } else { "advanced live" });
                if audio::take_speech_cut() {
                    // Page Up cut the last reply short: this capture is the listen the tap asked for
                    shared.manual_trigger.store(false, Ordering::SeqCst);
                }

                let t_cap = Instant::now();
                let early = early_end(&groq_key, priv_on, Some(early_complete));
                if let Some(rec) = audio::record_command_raw_guarded_early(
                    &mic.rx,
                    &mut agc,
                    12,
                    3,
                    Some(&shared.advanced_mode),
                    0,
                    early.as_ref(),
                ) {
                    if shared.muted.load(Ordering::Relaxed) {
                        // the microphone was switched off (Page Up hold) while this was being captured
                        continue;
                    }
                    let rec_end = Instant::now();
                    let rec_tail = rec.tail;
                    let ended_early = rec.ended_early;
                    let not_you = background_sound(&rec, None);
                    let bg_words = rec.transcript;
                    let samples = rec.samples;
                    let mut done_handle = Some(play_f32_wasapi_handle(done_chime.clone(), 24000));
                    let cap_dt = t_cap.elapsed().as_secs_f32();
                    let stt_audio = trim_trailing_silence_for_stt(&samples);
                    let wav_secs = stt_audio.len() as f32 / 16000.0;
                    adv_idle_start = Instant::now();
                    update_status("thinking");
                    let t0 = Instant::now();
                    let from_pause = bg_words.is_some();
                    let stt_res = if let Some(w) = bg_words {
                        Ok(w)
                    } else if priv_on {
                        spotter.transcribe_offline_f32(stt_audio)
                    } else {
                        stt_best(&groq_key, &mut spotter, stt_audio, base).map(|(t, _)| t)
                    };
                    match stt_res {
                        Ok(text) => {
                            let stt_dt = t0.elapsed().as_secs_f32();
                            if text.trim().len() <= 1 {
                                if let Some(h) = done_handle.take() {
                                    let _ = h.join();
                                }
                                continue;
                            }
                            if last_tts_end.elapsed() < Duration::from_secs(4)
                                && is_self_echo(&text, &last_tts_reply)
                            {
                                log_line(base, &format!("Self-echo suppressed ({:.2}s STT): {}", stt_dt, nectar::scrub_sensitive_for_cloud(&text)));
                                if let Some(h) = done_handle.take() {
                                    let _ = h.join();
                                }
                                drain_mic(&mic.rx, Duration::from_millis(120));
                                continue;
                            }
                            // "Thank you.", "you", "Bye.": what speech-to-text writes for a breath, a
                            // thump or music. A bare "okay" or "yes" only counts right after a question
                            let answering = brain.awaiting_answer()
                                || (last_tts_end.elapsed() < Duration::from_secs(20) && reply_asks(&last_tts_reply));
                            if crate::speech::is_noise_phrase(&text, answering) || is_hint_echo(&text) {
                                log_line(base, &format!("Ignored \"{}\" (audio {:.2}s): speech-to-text writes that from noise", text.trim(), wav_secs));
                                if let Some(h) = done_handle.take() {
                                    let _ = h.join();
                                }
                                continue;
                            }
                            let stt_tag = if priv_on {
                                "Offline Vosk".to_string()
                            } else if from_pause {
                                let src = brain::last_stt_source();
                                if ended_early { format!("{} at the pause, ended early", src) } else { format!("{} at the pause", src) }
                            } else {
                                brain::last_stt_source().to_string()
                            };
                            log_line(base, &format!("User [Adv] (cap={:.2}s, audio={:.2}s, {:.2}s {}): {}", cap_dt, wav_secs, stt_dt, stt_tag, nectar::scrub_sensitive_for_cloud(&text)));
                            let text = song_put_right(&mut brain, text, stt_audio, priv_on);
                            overlay::heard(&text);
                            let t1 = Instant::now();
                            brain.maybe_not_for_me = not_you.is_some();
                            match brain.ask(&text) {
                                Ok(_) if brain.last_backend == brain::NOT_FOR_ME => {
                                    log_line(base, &format!("Not answered: {}", not_you.unwrap_or_default()));
                                    overlay::note("That sounded like music or TV");
                                    if let Some(h) = done_handle.take() {
                                        let _ = h.join();
                                    }
                                }
                                Ok(reply) => {
                                    let llm_dt = t1.elapsed().as_secs_f32();
                                    *shared.last_backend.lock().unwrap() = brain.last_backend.clone();
                                    if brain.last_reply_sensitive {
                                        log_line(base, &format!("Mimir [Adv] ({}, {:.2}s): [Private Nectar Link response spoken locally — redacted]", brain.last_backend, llm_dt));
                                    } else {
                                        log_line(
                                            base,
                                            &format!("Mimir [Adv] ({}, {:.2}s): {}", brain.last_backend, llm_dt, reply),
                                        );
                                    }
                                    if let Some(page) = brain.pending_brave_timer.take() {
                                        let base_c = base.to_path_buf();
                                        std::thread::spawn(move || pc::open_brave_timer(&base_c, &page));
                                    }
                                    let timing = Timing {
                                        rec_end,
                                        tail: rec_tail,
                                        ended_early,
                                        stt: if from_pause { None } else { Some(stt_dt) },
                                        brain: llm_dt,
                                    };
                                    if brain.pending_silent_tts {
                                        brain.pending_silent_tts = false;
                                        // Advanced mode always listens: the next words answer a pill question
                                        if std::mem::take(&mut brain.pending_quiet_question) {
                                            overlay::ask(&reply);
                                        } else {
                                            overlay::done(&reply);
                                        }
                                        log_line(base, &timing.line(None, Some(Instant::now())));
                                        if let Some(h) = done_handle.take() {
                                            let _ = h.join();
                                        }
                                    } else {
                                        update_status("speaking");
                                        // The voice is made while the done chime still plays
                                        if let Err(e) = audio::speak_mimir_after(voice_port, &piper_exe, &ryan_onnx, &reply, done_handle.take()) {
                                            log_line(base, &format!("TTS error: {}", e));
                                        }
                                        log_line(base, &timing.line(audio::take_first_audio(), None));
                                        // Flush acoustic reverb + speaker ring-out so Mimir never hears himself
                                        let drain_ms = if brain.last_reply_sensitive { 320 } else { 180 };
                                        drain_mic(&mic.rx, Duration::from_millis(drain_ms));
                                    }
                                    last_tts_reply = reply;
                                    last_tts_end = Instant::now();
                                    adv_idle_start = Instant::now();

                                    if let Some(next_priv) = brain.pending_private_mode.take() {
                                        shared.private_mode.store(next_priv, Ordering::SeqCst);
                                        brain.private_mode = next_priv;
                                        log_line(base, &format!("Offline Private Mode -> {}", next_priv));
                                    }
                                    if let Some(next_adv) = brain.pending_advanced_mode.take() {
                                        shared.advanced_mode.store(next_adv, Ordering::SeqCst);
                                        brain.advanced_mode_active = next_adv;
                                        log_line(base, &format!("Advanced Mode -> {}", next_adv));
                                        if !next_adv {
                                            pre_buf.clear();
                                            spotter.reset();
                                            update_status(standby_label());
                                        }
                                    } else {
                                        update_status(if shared.advanced_mode.load(Ordering::Relaxed) {
                                            if shared.private_mode.load(Ordering::Relaxed) { "private + adv" } else { "advanced live" }
                                        } else {
                                            standby_label()
                                        });
                                    }
                                    if std::mem::take(&mut brain.pending_goodnight) && !goodnight_called_off_by_cut(base) {
                                        shared.advanced_mode.store(false, Ordering::SeqCst);
                                        run_goodnight(&ssh_alias, base);
                                    } else if shared.advanced_mode.load(Ordering::Relaxed) {
                                        let _ = play_f32_wasapi(&soft_pip, 44100);
                                        drain_mic(&mic.rx, Duration::from_millis(120));
                                    }
                                }
                                Err(e) => {
                                    log_line(base, &format!("AI error: {}", e));
                                    if let Some(h) = done_handle.take() {
                                        let _ = h.join();
                                    }
                                    let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, "Sorry, I had a hiccup processing that.");
                                    drain_mic(&mic.rx, Duration::from_millis(480));
                                }
                            }
                        }
                        Err(e) => {
                            log_line(base, &format!("STT error: {}", e));
                        }
                    }
                } else {
                    if !shared.advanced_mode.load(Ordering::Relaxed) || shared.stop.load(Ordering::Relaxed) {
                        update_status("listening");
                        continue;
                    }
                    if adv_idle_start.elapsed() >= Duration::from_secs(300) {
                        shared.advanced_mode.store(false, Ordering::SeqCst);
                        brain.advanced_mode_active = false;
                        log_line(base, "Advanced Mode auto-exited after 5 minutes of silence.");
                        update_status("speaking");
                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, "Five minutes with no speech, returning to wake word standby.");
                        drain_mic(&mic.rx, Duration::from_millis(480));
                        last_tts_end = Instant::now();
                        update_status("listening");
                    }
                }
                continue;
            }

            // Standby Wake-Word Mode ("Hey Mimir" via Google-style Streaming Neural KWS)
            let mut manual = false;
            let mut wake_hit = None;
            let mut over_him = false;

            if shared.manual_trigger.swap(false, Ordering::SeqCst) {
                manual = true;
                let _ = ear::take_call();
            } else if let Some(call) = ear::take_call() {
                pre_buf = call.heard;
                over_him = call.over_him;
                wake_hit = Some(call.hit);
            } else if ear::is_on() {
                // He stopped a moment ago: his voice is still in what the detector looks back on
                if let Some(heard) = ear::standby(Duration::from_millis(250)) {
                    pre_buf = heard;
                }
                continue;
            } else {
                match mic.rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(raw_chunk) => {
                        let mut boosted_in = raw_chunk;
                        let (raw_rms, _) = agc.process_for_kws(&mut boosted_in);
                        if pre_buf.len() >= 30 {
                            pre_buf.pop_front();
                        }
                        pre_buf.push_back((boosted_in.clone(), raw_rms));
                        let audible = raw_rms >= audio::audible_level(agc.baseline_raw_rms);
                        let mut kws = kws.borrow_mut();
                        if let Some(hit) = kws.feed(&boosted_in, audible) {
                            wake_hit = Some(hit);
                        }
                        // Makes misses visible: a wake-like score that never fired (see kws::take_near_miss)
                        if let Some((peak, frames)) = kws.take_near_miss() {
                            let max_rms = pre_buf.iter().map(|(_, r)| *r).fold(0.0f32, f32::max);
                            log_line(
                                base,
                                &format!(
                                    "Wake near-miss (peak={:.2}, no fire, {}, max_rms={:.5}, baseline={:.5})",
                                    peak, frames, max_rms, agc.baseline_raw_rms
                                ),
                            );
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        log_line(base, "Mic stream disconnected, reopening...");
                        break;
                    }
                }
            }

            if !manual && wake_hit.is_none() {
                continue;
            }

            if let Some(ref hit) = wake_hit {
                let max_rms = pre_buf
                    .iter()
                    .rev()
                    .take(30)
                    .map(|(_, r)| *r)
                    .fold(0.0f32, f32::max);
                if audio::wake_too_quiet(max_rms, agc.baseline_raw_rms, hit.peak_prob) {
                    log_line(
                        base,
                        &format!(
                            "Wake '{}' skipped (too quiet: max_rms={:.5}, baseline={:.5})",
                            hit.tag, max_rms, agc.baseline_raw_rms
                        ),
                    );
                    kws.borrow_mut().reset();
                    continue;
                }
                // Over his own voice `ear` has checked it, and what is left of that voice would confuse this look
                if hit.peak_prob < 0.94 && !over_him {
                    let pre_pcm: Vec<f32> = pre_buf
                        .iter()
                        .rev()
                        .take(22)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .flat_map(|(c, _)| c.iter().copied())
                        .collect();
                    let pre_norm = normalize_peak(&pre_pcm);
                    if let Ok(v_txt) = spotter.transcribe_offline_f32(&pre_norm) {
                        if wake_vetoed(hit, &v_txt) {
                            log_line(
                                base,
                                &format!(
                                    "Wake '{}' vetoed as non-wake chatter (p={:.2}, vosk='{}')",
                                    hit.tag, hit.peak_prob, v_txt
                                ),
                            );
                            kws.borrow_mut().reset();
                            continue;
                        }
                    }
                }
                log_line(
                    base,
                    &format!(
                        "Wake '{}' detected (p={:.2}, peak={:.2}, {}{}, rise={:+.0} dB, max_rms={:.5}, baseline={:.5})!",
                        hit.tag,
                        hit.prob,
                        hit.peak_prob,
                        hit.rule,
                        if over_him { ", over his own voice" } else { "" },
                        hit.rise_db,
                        max_rms,
                        agc.baseline_raw_rms
                    ),
                );
            } else {
                log_line(base, "PushToTalk triggered!");
            }

            // This listen also answers a Page Up tap that cut Mimir's speech short, or one made while the wake word was
            // being checked
            audio::take_speech_cut();
            shared.manual_trigger.store(false, Ordering::SeqCst);
            update_status("listening command");
            // The listening tune: at once for Page Up and the tray's "Listen Now"; after "Hey Mimir" once the
            // word is over, and not at all when the command follows in the same breath
            let hush = Arc::new(AtomicBool::new(false));
            let tune = |on: bool| {
                hush.store(!on, Ordering::SeqCst);
                if on {
                    audio::play_chime_async(wake_chime.clone(), 24000, hush.clone());
                }
            };
            let t_cap = Instant::now();
            // The words are written down during the pause; a whole short command ends the recording early, and "So ..."
            // does not end it
            let early = early_end(&groq_key, priv_on, Some(early_complete)).map(|e| audio::EarlyEnd { nothing: no_request, ..e });
            let mut wake_sound = None;
            let mut around_wake = Vec::new();
            let rec_opt = match &wake_hit {
                Some(hit) => {
                    let mut after = audio::AfterWake::new(&pre_buf, hit.rule == kws::RULE_ALONE, &tune);
                    if over_him {
                        // what was there before the word was Mimir, and he is quiet now
                        after.before = agc.baseline_raw_rms;
                    }
                    wake_sound = Some((after.word, after.before, agc.baseline_raw_rms));
                    let rec = audio::record_after_wake(&mic.rx, &mut agc, &after, early.as_ref());
                    around_wake = after.around.take();
                    rec
                }
                None => {
                    tune(true);
                    audio::record_command_raw_guarded_early(&mic.rx, &mut agc, 4, 3, None, audio::CHIME_CHUNKS, early.as_ref())
                }
            };
            // A Page Up tap during the recording cancels the whole command, wake-word audio included
            let cancelled = audio::take_record_cancelled();
            let rec_opt = if cancelled { None } else { rec_opt };
            // Nothing after the tune: the request may have been said in the same breath as the wake word
            let look_back = !cancelled && !priv_on && !around_wake.is_empty();
            let rec_opt = rec_opt.or_else(|| look_back.then(|| audio::Recording::around_wake(&around_wake, quick_words, holds_request)).flatten());
            let mut in_vain = rec_opt.is_none();

            if let Some(rec) = rec_opt {
                let rec_end = Instant::now();
                let rec_tail = rec.tail;
                let ended_early = rec.ended_early;
                let one_breath = rec.one_breath;
                let mut not_you = background_sound(&rec, wake_sound);
                let bg_words = rec.transcript;
                let samples = rec.samples;
                // Start done_detection sound AND simultaneously begin STT -> LLM without waiting for chime!
                let mut done_handle = Some(play_f32_wasapi_handle(done_chime.clone(), 24000));
                let cap_dt = t_cap.elapsed().as_secs_f32();
                let sample_len = samples.len();
                let stt_audio = trim_trailing_silence_for_stt(&samples);
                let wav_secs = stt_audio.len() as f32 / 16000.0;
                update_status("thinking");
                let t0 = Instant::now();
                let from_pause = bg_words.is_some();
                let mut stt_offline = false;
                let stt_res = if let Some(w) = bg_words {
                    Ok(w)
                } else if priv_on {
                    spotter.transcribe_offline_f32(stt_audio)
                } else {
                    stt_best(&groq_key, &mut spotter, stt_audio, base).map(|(t, off)| {
                        stt_offline = off;
                        t
                    })
                };
                match stt_res {
                    Ok(raw_text) => {
                        let stt_dt = t0.elapsed().as_secs_f32();
                        let stt_tag = if priv_on {
                            "Offline Vosk".to_string()
                        } else if stt_offline {
                            "offline model".to_string()
                        } else if from_pause {
                            let src = brain::last_stt_source();
                            if ended_early { format!("{} at the pause, ended early", src) } else { format!("{} at the pause", src) }
                        } else {
                            brain::last_stt_source().to_string()
                        };
                        let how = if rec.looked_back { "around the wake word, " } else if one_breath { "one breath, " } else if rec.ran_out { "no pause, " } else { "" };
                        log_line(base, &format!("User ({}cap={:.2}s, audio={:.2}s, {:.2}s {}): {}", how, cap_dt, wav_secs, stt_dt, stt_tag, nectar::scrub_sensitive_for_cloud(&raw_text)));
                        let text = request_in(&raw_text, one_breath);
                        let nothing = is_non_command_after_wake(&text, sample_len)
                            || is_hint_echo(&text)
                            || (one_breath && crate::speech::is_only_wake(&raw_text));
                        let around = (nothing && look_back && !one_breath)
                            .then(|| audio::Recording::around_wake(&around_wake, quick_words, holds_request))
                            .flatten();
                        let (text, nothing) = match around {
                            Some(r) => {
                                not_you = background_sound(&r, wake_sound);
                                let said = request_in(&r.transcript.unwrap_or_default(), true);
                                log_line(base, &format!("Said together with the wake word: {}", nectar::scrub_sensitive_for_cloud(&said)));
                                (said, false)
                            }
                            None => (text, nothing),
                        };
                        let not_you = not_you.or_else(|| sung(rec.fits_pc, wake_sound, &text));
                        if rec.fits_pc > 0.0 {
                            let up = wake_sound.map_or(0.0, |(word, before, _)| 20.0 * (word / before.max(1e-6)).max(1e-6).log10());
                            log_line(base, &format!("This PC was playing: match {:.2}, wake word {:+.1} dB above it", rec.fits_pc, up));
                        }
                        let text = if nothing || not_you.is_some() { text } else { song_put_right(&mut brain, text, stt_audio, priv_on || stt_offline) };
                        if !nothing {
                            // the pill says when the words came from the offline model (Groq at its limit)
                            overlay::heard(&if stt_offline { format!("{} · offline", text) } else { text.clone() });
                            let t1 = Instant::now();
                            brain.maybe_not_for_me = not_you.is_some();
                            match brain.ask(&text) {
                                Ok(_) if brain.last_backend == brain::NOT_FOR_ME => {
                                    log_line(base, &format!("Not answered: {}", not_you.unwrap_or_default()));
                                    overlay::note("That sounded like music or TV");
                                    if let Some(h) = done_handle.take() {
                                        let _ = h.join();
                                    }
                                }
                                Ok(reply) => {
                                    let llm_dt = t1.elapsed().as_secs_f32();
                                    *shared.last_backend.lock().unwrap() = brain.last_backend.clone();
                                    if brain.last_reply_sensitive {
                                        log_line(base, &format!("Mimir ({}, {:.2}s): [Private Nectar Link response spoken locally — redacted]", brain.last_backend, llm_dt));
                                    } else {
                                        log_line(
                                            base,
                                            &format!("Mimir ({}, {:.2}s): {}", brain.last_backend, llm_dt, reply),
                                        );
                                    }
                                    if let Some(page) = brain.pending_brave_timer.take() {
                                        let base_c = base.to_path_buf();
                                        std::thread::spawn(move || pc::open_brave_timer(&base_c, &page));
                                    }
                                    let timing = Timing {
                                        rec_end,
                                        tail: rec_tail,
                                        ended_early,
                                        stt: if from_pause { None } else { Some(stt_dt) },
                                        brain: llm_dt,
                                    };
                                    if brain.pending_silent_tts {
                                        brain.pending_silent_tts = false;
                                        // a question for the pill only ("Copy “a.pdf”?"): the listen below answers it
                                        if brain.pending_quiet_question {
                                            overlay::ask(&reply);
                                        } else {
                                            overlay::done(&reply);
                                        }
                                        log_line(base, &timing.line(None, Some(Instant::now())));
                                        if let Some(h) = done_handle.take() {
                                            let _ = h.join();
                                        }
                                    } else {
                                        update_status("speaking");
                                        let t_tts = Instant::now();
                                        // The voice is made while the done chime still plays
                                        if let Err(e) = audio::speak_mimir_after(voice_port, &piper_exe, &ryan_onnx, &reply, done_handle.take()) {
                                            log_line(base, &format!("TTS error: {}", e));
                                        } else {
                                            log_line(base, &format!("Spoken in {:.2}s", t_tts.elapsed().as_secs_f32()));
                                        }
                                        log_line(base, &timing.line(audio::take_first_audio(), None));
                                        let drain_ms = if brain.last_reply_sensitive { 320 } else { 180 };
                                        drain_mic(&mic.rx, Duration::from_millis(drain_ms));
                                    }
                                    last_tts_reply = reply;
                                    last_tts_end = Instant::now();

                                    // Mimir asked something ("Say yes to press Send", "Copy “a.pdf”?",
                                    // "Anything else?"): the next words are the answer, no wake word needed
                                    if let Some(r) = answer_followups(
                                        &mut brain,
                                        &last_tts_reply,
                                        &mic.rx,
                                        &mut agc,
                                        base,
                                        priv_on,
                                        &mut spotter,
                                        &groq_key,
                                        voice_port,
                                        &piper_exe,
                                        &ryan_onnx,
                                        &update_status,
                                    ) {
                                        last_tts_reply = r;
                                        last_tts_end = Instant::now();
                                    }

                                    // "... and then write this prompt" with no text: the reply asked
                                    // "What should I type?", so the next words are typed, no wake word needed
                                    if brain.pending_type_followup.take().is_some() {
                                        match listen_followup(&mic.rx, &mut agc, base, priv_on, &mut spotter, &groq_key, &update_status) {
                                            Some(dictated) => {
                                                if let Ok(r) = brain.ask(&dictated) {
                                                    log_line(base, &format!("Mimir ({}): {}", brain.last_backend, r));
                                                    update_status("speaking");
                                                    let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &r);
                                                    drain_mic(&mic.rx, Duration::from_millis(240));
                                                    last_tts_reply = r;
                                                    last_tts_end = Instant::now();
                                                }
                                            }
                                            None => brain.cancel_type_followup(),
                                        }
                                    }

                                    // "... and turn it back on after": the reply asked how long, so the
                                    // next words are the answer, no wake word needed
                                    if std::mem::take(&mut brain.pending_when_followup) {
                                        if let Some(answer) = listen_followup(&mic.rx, &mut agc, base, priv_on, &mut spotter, &groq_key, &update_status) {
                                            if let Ok(r) = brain.ask(&answer) {
                                                log_line(base, &format!("Mimir ({}): {}", brain.last_backend, r));
                                                update_status("speaking");
                                                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &r);
                                                drain_mic(&mic.rx, Duration::from_millis(240));
                                                last_tts_reply = r;
                                                last_tts_end = Instant::now();
                                            }
                                        }
                                    }

                                    if let Some(next_priv) = brain.pending_private_mode.take() {
                                        shared.private_mode.store(next_priv, Ordering::SeqCst);
                                        brain.private_mode = next_priv;
                                        log_line(base, &format!("Offline Private Mode -> {}", next_priv));
                                    }
                                    if let Some(next_adv) = brain.pending_advanced_mode.take() {
                                        shared.advanced_mode.store(next_adv, Ordering::SeqCst);
                                        brain.advanced_mode_active = next_adv;
                                        adv_idle_start = Instant::now();
                                        log_line(base, &format!("Advanced Mode -> {}", next_adv));
                                        if next_adv {
                                            let _ = play_f32_wasapi(&soft_pip, 44100);
                                            drain_mic(&mic.rx, Duration::from_millis(120));
                                        }
                                    }
                                    if std::mem::take(&mut brain.pending_goodnight) && !goodnight_called_off_by_cut(base) {
                                        run_goodnight(&ssh_alias, base);
                                    }
                                    if brain.pending_antigravity_followup {
                                        brain.pending_antigravity_followup = false;
                                        let followup_prompt = "Would you like to give another prompt to Antigravity, or continue our conversation?";
                                        if let Some(user_resp) = handle_interactive_followup(
                                            followup_prompt,
                                            &mic.rx,
                                            &mut agc,
                                            voice_port,
                                            &piper_exe,
                                            &ryan_onnx,
                                            base,
                                            priv_on,
                                            &mut spotter,
                                            &groq_key,
                                            &update_status,
                                        ) {
                                            let lower = user_resp.to_ascii_lowercase();
                                            let is_nothing = [
                                                "no", "nothing", "none", "that's all", "that is all", "all good",
                                                "looks good", "sounds good", "thanks", "thank you", "cool", "fine", "never mind", "skip"
                                            ].iter().any(|c| lower == *c || lower == format!("{}.", c) || lower.starts_with(c));

                                            if is_nothing && !lower.contains("prompt") && !lower.contains("run") && !lower.contains("fix") && !lower.contains("tell") {
                                                update_status("speaking");
                                                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &format!("Glad to help, {}! I'll stand by whenever you need me.", personal::me()));
                                                drain_mic(&mic.rx, Duration::from_millis(480));
                                            } else {
                                                let clean_prompt = antigravity::clean_user_prompt(&user_resp);
                                                if !clean_prompt.is_empty() && (lower.contains("prompt") || lower.contains("tell") || lower.contains("ask") || lower.contains("give") || lower.contains("run") || lower.contains("fix") || lower.contains("build") || lower.contains("test")) {
                                                    let confirm_question = format!(
                                                        "You want me to prompt Antigravity with: {}. Should I confirm and send this?",
                                                        clean_prompt
                                                    );
                                                    if let Some(confirm_resp) = handle_interactive_followup(
                                                        &confirm_question,
                                                        &mic.rx,
                                                        &mut agc,
                                                        voice_port,
                                                        &piper_exe,
                                                        &ryan_onnx,
                                                        base,
                                                        priv_on,
                                                        &mut spotter,
                                                        &groq_key,
                                                        &update_status,
                                                    ) {
                                                        let lower_conf = confirm_resp.to_ascii_lowercase();
                                                        let conf_yes = [
                                                            "yes", "yeah", "confirm", "send", "sure", "do it", "go ahead", "okay", "ok", "please"
                                                        ].iter().any(|c| lower_conf.contains(c));
                                                        let conf_no = [
                                                            "no", "don't", "cancel", "stop", "never mind", "nope"
                                                        ].iter().any(|c| lower_conf.contains(c));

                                                        if conf_yes && !conf_no {
                                                            if let Some(hub) = antigravity::get_antigravity_hub() {
                                                                match antigravity::send_antigravity_prompt(&hub, &clean_prompt) {
                                                                    Ok(_) => {
                                                                        update_status("speaking");
                                                                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, "Prompt confirmed and sent to Antigravity! I'll check in once it's done if you ask.");
                                                                        drain_mic(&mic.rx, Duration::from_millis(480));
                                                                    }
                                                                    Err(e) => {
                                                                        update_status("speaking");
                                                                        let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &format!("Could not send prompt to Antigravity: {}", e));
                                                                        drain_mic(&mic.rx, Duration::from_millis(480));
                                                                    }
                                                                }
                                                            } else {
                                                                update_status("speaking");
                                                                let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, "Antigravity language server is not currently reachable.");
                                                                drain_mic(&mic.rx, Duration::from_millis(480));
                                                            }
                                                        } else {
                                                            update_status("speaking");
                                                            let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, "Cancelled. I won't send anything to Antigravity.");
                                                            drain_mic(&mic.rx, Duration::from_millis(480));
                                                        }
                                                    }
                                                } else if let Ok(brain_reply) = brain.ask(&user_resp) {
                                                    log_line(base, &format!("Mimir ({}): {}", brain.last_backend, brain_reply));
                                                    update_status("speaking");
                                                    let _ = speak_mimir(voice_port, &piper_exe, &ryan_onnx, &brain_reply);
                                                    drain_mic(&mic.rx, Duration::from_millis(480));
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    log_line(base, &format!("AI error: {}", e));
                                    if let Some(h) = done_handle.take() {
                                        let _ = h.join();
                                    }
                                    let _ = speak_mimir(
                                        voice_port,
                                        &piper_exe,
                                        &ryan_onnx,
                                        "Sorry, I could not process that right now.",
                                    );
                                    drain_mic(&mic.rx, Duration::from_millis(480));
                                }
                            }
                        } else {
                            in_vain = true;
                            log_line(
                                base,
                                &format!(
                                    "Declined as nothing said after wake ('{}').",
                                    nectar::scrub_sensitive_for_cloud(&text)
                                ),
                            );
                        }
                    }
                    Err(e) => {
                        log_line(base, &format!("STT error: {}", e));
                        if let Some(h) = done_handle.take() {
                            let _ = h.join();
                        }
                        let _ = speak_mimir(
                            voice_port,
                            &piper_exe,
                            &ryan_onnx,
                            "I could not reach transcription right now.",
                        );
                        drain_mic(&mic.rx, Duration::from_millis(480));
                    }
                }
            } else if !cancelled {
                log_line(base, "Declined as nothing said (4 s of silence).");
            }

            pre_buf.clear();
            listen_afresh(&kws);
            // While something plays, a song may have called him (23 Dec, 9:03 PM); only Page Up shows that it was the user
            if let Some(hit) = wake_hit.as_ref().filter(|_| in_vain && (cancelled || !media::may_be_playing())) {
                kws.borrow_mut().called_in_vain(hit.rule);
            }
            spotter.reset();
            if shared.advanced_mode.load(Ordering::Relaxed) {
                update_status(if shared.private_mode.load(Ordering::Relaxed) { "private + adv" } else { "advanced live" });
            } else {
                update_status(standby_label());
            }
        }
    }
    log_line(base, "Mimir voice worker exited.");
}

fn load_mimir_tray_icon(hinst: HANDLE, muted: bool) -> HICON {
    unsafe {
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        let res_id: usize = if muted { 2 } else { 1 };
        let res_icon = LoadImageW(
            hinst,
            res_id as *const u16,
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        ) as HICON;
        if !res_icon.is_null() {
            return res_icon;
        }

        let hdc_screen = windows_sys::Win32::Graphics::Gdi::GetDC(0 as HWND);
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm_color = CreateCompatibleBitmap(hdc_screen, 32, 32);
        let hbm_mask = CreateBitmap(32, 32, 1, 1, std::ptr::null());
        let old = SelectObject(hdc_mem, hbm_color);

        let bg_brush = CreateBrushIndirect(&LOGBRUSH {
            lbStyle: 0,
            lbColor: if muted { 0x000A0A28 } else { 0x00261309 },
            lbHatch: 0,
        });
        let rc = windows_sys::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 32,
            bottom: 32,
        };
        FillRect(hdc_mem, &rc, bg_brush);
        DeleteObject(bg_brush);

        // COLORREF is 0x00BBGGRR: crimson red when muted, golden yellow when active
        let ring_color = if muted { 0x001818E0 } else { 0x0000D4FF };
        let inner_color = if muted { 0x002828FF } else { 0x0018E0FF };
        let ring_pen = CreatePen(PS_SOLID as i32, 3, ring_color);
        let inner_brush = CreateBrushIndirect(&LOGBRUSH {
            lbStyle: 0,
            lbColor: inner_color,
            lbHatch: 0,
        });
        let p_old = SelectObject(hdc_mem, ring_pen);
        let b_old = SelectObject(hdc_mem, inner_brush);
        Ellipse(hdc_mem, 4, 4, 28, 28);
        SelectObject(hdc_mem, p_old);
        SelectObject(hdc_mem, b_old);
        DeleteObject(ring_pen);
        DeleteObject(inner_brush);
        SelectObject(hdc_mem, old);
        DeleteDC(hdc_mem);
        windows_sys::Win32::Graphics::Gdi::ReleaseDC(0 as HWND, hdc_screen);

        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(hbm_color);
        DeleteObject(hbm_mask);
        icon
    }
}

static GLOBAL_STATE: OnceLock<Arc<SharedState>> = OnceLock::new();

fn toggle_tray_mute_state(st: &SharedState) -> bool {
    // Flip muted atomically and return new state
    !st.muted.fetch_xor(true, Ordering::SeqCst)
}

unsafe fn toggle_tray_mute_ui(hwnd: HWND, st: &SharedState) {
    let next = toggle_tray_mute_state(st);
    log_line(&st.base_dir, &format!("Tray Mute -> {}", next));
    set_tray_tip(hwnd, st);
}

fn modifier_held() -> bool {
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
        .iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0)
}

/// Low-level keyboard hook (runs on the tray window's thread). Takes plain Page Up for Mimir: the press
/// arms a hold timer and the release, if the timer has not fired yet, is a tap. Page Up with Ctrl, Alt,
/// Shift or Win (Ctrl+PgUp tab switching, Shift+PgUp selection) is left to the focused app.
unsafe extern "system" fn pgup_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
        let hwnd = PGUP_HWND.load(Ordering::Relaxed) as HWND;
        if kb.vkCode == VK_NEXT as u32 && (kb.flags & LLKHF_INJECTED) == 0 && !hwnd.is_null() && PGDN_HA.get().is_some() {
            let msg = wparam as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                if PGDN_DOWN.load(Ordering::SeqCst) {
                    return 1; // auto-repeat while held
                }
                if !modifier_held() {
                    PGDN_DOWN.store(true, Ordering::SeqCst);
                    PGDN_HOLD_FIRED.store(false, Ordering::SeqCst);
                    SetTimer(hwnd, ID_PGDN_HOLD_TIMER, PGUP_HOLD_MS, None);
                    return 1;
                }
            } else if (msg == WM_KEYUP || msg == WM_SYSKEYUP) && PGDN_DOWN.swap(false, Ordering::SeqCst) {
                KillTimer(hwnd, ID_PGDN_HOLD_TIMER);
                if !PGDN_HOLD_FIRED.load(Ordering::SeqCst) {
                    if PGDN_TAP_PENDING.swap(false, Ordering::SeqCst) {
                        KillTimer(hwnd, ID_PGDN_DOUBLE_TIMER);
                        run_pgdn_action(PgDnAction::LightOff);
                    } else {
                        PGDN_TAP_PENDING.store(true, Ordering::SeqCst);
                        SetTimer(hwnd, ID_PGDN_DOUBLE_TIMER, PGDN_DOUBLE_MS, None);
                    }
                }
                return 1;
            }
        }
        if kb.vkCode == VK_PRIOR as u32 && (kb.flags & LLKHF_INJECTED) == 0 && !hwnd.is_null() {
            let msg = wparam as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                if PGUP_DOWN.load(Ordering::SeqCst) {
                    return 1; // auto-repeat while held
                }
                if !modifier_held() {
                    PGUP_DOWN.store(true, Ordering::SeqCst);
                    PGUP_HOLD_FIRED.store(false, Ordering::SeqCst);
                    SetTimer(hwnd, ID_PGUP_HOLD_TIMER, PGUP_HOLD_MS, None);
                    return 1;
                }
            } else if (msg == WM_KEYUP || msg == WM_SYSKEYUP) && PGUP_DOWN.swap(false, Ordering::SeqCst) {
                KillTimer(hwnd, ID_PGUP_HOLD_TIMER);
                if !PGUP_HOLD_FIRED.load(Ordering::SeqCst) {
                    PostMessageW(hwnd, WM_PGUP_TAP, 0, 0);
                }
                return 1;
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            let ev = lparam as u32;
            if ev == WM_LBUTTONUP {
                if let Some(st) = GLOBAL_STATE.get() {
                    toggle_tray_mute_ui(hwnd, st);
                }
            } else if ev == WM_RBUTTONUP {
                let hmenu = CreatePopupMenu();
                let is_muted = GLOBAL_STATE
                    .get()
                    .map(|s| s.muted.load(Ordering::Relaxed))
                    .unwrap_or(false);
                let adv = GLOBAL_STATE
                    .get()
                    .map(|s| s.advanced_mode.load(Ordering::Relaxed))
                    .unwrap_or(false);
                let priv_on = GLOBAL_STATE
                    .get()
                    .map(|s| s.private_mode.load(Ordering::Relaxed))
                    .unwrap_or(false);
                AppendMenuW(
                    hmenu,
                    MF_STRING,
                    ID_LISTEN_NOW,
                    to_wide("Listen Now (Hey Mimir)").as_ptr(),
                );
                AppendMenuW(
                    hmenu,
                    MF_STRING | if is_muted { MF_CHECKED } else { MF_UNCHECKED },
                    ID_TOGGLE_MUTE,
                    to_wide(if is_muted { "Unmute" } else { "Mute" }).as_ptr(),
                );
                AppendMenuW(
                    hmenu,
                    MF_STRING | if adv { MF_CHECKED } else { MF_UNCHECKED },
                    ID_TOGGLE_ADVANCED,
                    to_wide("Advanced Live Mode").as_ptr(),
                );
                AppendMenuW(
                    hmenu,
                    MF_STRING | if priv_on { MF_CHECKED } else { MF_UNCHECKED },
                    ID_TOGGLE_PRIVATE,
                    to_wide("Offline Private Mode (Zero Cloud)").as_ptr(),
                );
                AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
                AppendMenuW(
                    hmenu,
                    MF_STRING,
                    ID_OPEN_HA,
                    to_wide("Open Home Assistant").as_ptr(),
                );
                AppendMenuW(
                    hmenu,
                    MF_STRING,
                    ID_OPEN_LOG,
                    to_wide("View Mimir Log").as_ptr(),
                );
                AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
                AppendMenuW(hmenu, MF_STRING, ID_EXIT, to_wide("Exit Mimir").as_ptr());

                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                SetForegroundWindow(hwnd);
                TrackPopupMenu(
                    hmenu,
                    TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                    pt.x,
                    pt.y,
                    0,
                    hwnd,
                    std::ptr::null(),
                );
                DestroyMenu(hmenu);
            }
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            if let Some(st) = GLOBAL_STATE.get() {
                match id {
                    ID_LISTEN_NOW => {
                        if st.muted.swap(false, Ordering::SeqCst) {
                            log_line(&st.base_dir, "Tray Mute -> false (Listen Now clicked)");
                            set_tray_tip(hwnd, st);
                        }
                        st.manual_trigger.store(true, Ordering::SeqCst);
                    }
                    ID_TOGGLE_MUTE => toggle_tray_mute_ui(hwnd, st),
                    ID_TOGGLE_ADVANCED => {
                        let prev = st.advanced_mode.load(Ordering::Relaxed);
                        st.advanced_mode.store(!prev, Ordering::SeqCst);
                        set_tray_tip(hwnd, st);
                    }
                    ID_TOGGLE_PRIVATE => {
                        let prev = st.private_mode.load(Ordering::Relaxed);
                        let next = !prev;
                        st.private_mode.store(next, Ordering::SeqCst);
                        log_line(&st.base_dir, &format!("Offline Private Mode tray -> {}", next));
                        set_tray_tip(hwnd, st);
                    }
                    ID_OPEN_HA => {
                        let _ = execute_pc_action("open_url", Some(&st.ha_url), None);
                    }
                    ID_OPEN_LOG => {
                        let logp = st.base_dir.join("mimir.log").to_string_lossy().to_string();
                        let _ = Command::new("notepad.exe").arg(logp).spawn();
                    }
                    ID_EXIT => {
                        log_line(&st.base_dir, "Mimir exit clicked from tray menu.");
                        st.stop.store(true, Ordering::SeqCst);
                        shutdown_voice_server(st.voice_port);
                        DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_UPDATE_TRAY_TIP => {
            if let Some(st) = GLOBAL_STATE.get() {
                set_tray_tip(hwnd, st);
            }
            0
        }
        WM_TIMER if wparam == ID_PGUP_HOLD_TIMER => {
            KillTimer(hwnd, ID_PGUP_HOLD_TIMER);
            // Still held after PGUP_HOLD_MS: toggle the microphone, with its own chime for each direction
            if PGUP_DOWN.load(Ordering::SeqCst) && !PGUP_HOLD_FIRED.swap(true, Ordering::SeqCst) {
                if let Some(st) = GLOBAL_STATE.get() {
                    let now_muted = toggle_tray_mute_state(st);
                    log_line(
                        &st.base_dir,
                        if now_muted {
                            "Page Up hold -> microphone OFF (wake word stopped)"
                        } else {
                            "Page Up hold -> microphone ON (listening for Hey Mimir)"
                        },
                    );
                    set_tray_tip(hwnd, st);
                    let chime = if now_muted { audio::build_mic_off_chime() } else { audio::build_mic_on_chime() };
                    play_f32_wasapi_async(chime, 44100);
                }
            }
            0
        }
        WM_TIMER if wparam == ID_PGDN_HOLD_TIMER => {
            KillTimer(hwnd, ID_PGDN_HOLD_TIMER);
            if PGDN_DOWN.load(Ordering::SeqCst) && !PGDN_HOLD_FIRED.swap(true, Ordering::SeqCst) {
                // a hold cancels a tap that was waiting for its second half
                if PGDN_TAP_PENDING.swap(false, Ordering::SeqCst) {
                    KillTimer(hwnd, ID_PGDN_DOUBLE_TIMER);
                }
                run_pgdn_action(PgDnAction::LightOn);
            }
            0
        }
        WM_TIMER if wparam == ID_PGDN_DOUBLE_TIMER => {
            KillTimer(hwnd, ID_PGDN_DOUBLE_TIMER);
            if PGDN_TAP_PENDING.swap(false, Ordering::SeqCst) {
                run_pgdn_action(PgDnAction::KeepLight);
            }
            0
        }
        WM_PGUP_TAP => {
            if let Some(st) = GLOBAL_STATE.get() {
                // A tap while Mimir is recording a command throws the recording away; nothing is sent. Right after
                // "Hey Mimir", before the request, it keeps him listening instead.
                match audio::tap_while_recording() {
                    audio::Tap::Idle => {}
                    audio::Tap::KeptOpen => {
                        log_line(&st.base_dir, "Page Up tap -> still listening");
                        return 0;
                    }
                    audio::Tap::Cancelled => {
                        log_line(&st.base_dir, "Page Up tap -> listening cancelled");
                        return 0;
                    }
                }
                // A tap while Mimir is talking or working out a reply stops him and drops the rest of the
                // turn; it does not listen. The next tap listens.
                let busy = matches!(st.status.lock().unwrap().as_str(), "thinking" | "speaking");
                if audio::cut_speech_if_speaking() || busy {
                    audio::cut_pending_speech();
                    log_line(&st.base_dir, "Page Up tap -> Mimir stopped (tap again to talk)");
                    return 0;
                }
                let muted = st.muted.load(Ordering::Relaxed);
                log_line(
                    &st.base_dir,
                    if muted {
                        "Page Up tap -> listening once (microphone stays off afterwards)"
                    } else {
                        "Page Up tap -> listening"
                    },
                );
                st.manual_trigger.store(true, Ordering::SeqCst);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn resolve_base_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let dir = exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    if dir.join(".env").exists() {
        return dir;
    }
    crate::personal::base()
}

fn main() {
    // `mimir.exe mcp`: a small server for other AI tools, not a second Mimir
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        return mcp::run_stdio();
    }
    let mutex_name = to_wide("Local\\Mimir_Voice_Assistant_Single");
    let _mutex = unsafe { CreateMutexW(std::ptr::null(), 1, mutex_name.as_ptr()) };
    if unsafe { GetLastError() } == 183 {
        return;
    }

    let base_dir = resolve_base_dir();
    routines::init(&base_dir);
    notes::init(&base_dir);
    battery::init(&base_dir);
    feel::init(&base_dir);
    let panic_base = base_dir.clone();
    std::panic::set_hook(Box::new(move |info| {
        log_line(&panic_base, &format!("PANIC: {}", info));
    }));
    let env = load_env(&base_dir.join(".env"));
    let ha_url = env
        .get("HA_URL")
        .cloned()
        .unwrap_or_else(|| "http://homeassistant.local:8123".into());
    if let Some(tok) = env.get("HA_TOKEN").filter(|t| !t.is_empty()) {
        let _ = PGDN_HA.set((ha_url.clone(), tok.clone()));
    }
    let http_port: u16 = env
        .get("MIMIR_HTTP_PORT")
        .or_else(|| env.get("JARVIS_HTTP_PORT"))
        .or_else(|| env.get("ATLAS_HTTP_PORT"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(9877);
    let voice_port: u16 = env
        .get("MIMIR_VOICE_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(9878);

    let timer_mgr = Arc::new(Mutex::new(TimerManager::load(base_dir.join("mimir_reminders.json"))));
    let shared = Arc::new(SharedState {
        status: Mutex::new("starting".into()),
        mic_name: Mutex::new("detecting...".into()),
        last_backend: Mutex::new("groq".into()),
        stop: AtomicBool::new(false),
        manual_trigger: AtomicBool::new(false),
        advanced_mode: AtomicBool::new(false),
        private_mode: AtomicBool::new(false),
        muted: AtomicBool::new(false),
        icon_active: AtomicUsize::new(0),
        icon_muted: AtomicUsize::new(0),
        base_dir: base_dir.clone(),
        ha_url,
        voice_port,
        hwnd: Mutex::new(0),
        timer_mgr: timer_mgr.clone(),
        pending_announcements: Mutex::new(VecDeque::new()),
    });

    let _ = GLOBAL_STATE.set(shared.clone());
    start_health_http(http_port, shared.clone());

    let shared_worker = shared.clone();
    overlay::start();
    std::thread::spawn(move || voice_worker(shared_worker, env));

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls = to_wide("MimirNativeTrayWnd");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            to_wide("Mimir").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        *shared.hwnd.lock().unwrap() = hwnd as usize;

        let icon_active = load_mimir_tray_icon(hinst, false);
        let icon_muted = load_mimir_tray_icon(hinst, true);
        shared.icon_active.store(icon_active as usize, Ordering::Relaxed);
        shared.icon_muted.store(icon_muted as usize, Ordering::Relaxed);
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = icon_active;
        let tip = "Mimir (starting)";
        for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *dst = src;
        }
        Shell_NotifyIconW(NIM_ADD, &nid);

        // Page Up hotkey (tap = listen now, hold = microphone off/on). The hook needs this thread's
        // message loop, so it is installed here rather than on the voice worker.
        PGUP_HWND.store(hwnd as usize, Ordering::SeqCst);
        let pgup_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(pgup_hook_proc), hinst, 0);
        if pgup_hook.is_null() {
            log_line(&shared.base_dir, &format!("Page Up hotkey unavailable: keyboard hook failed ({})", GetLastError()));
        } else {
            log_line(&shared.base_dir, "Page Up hotkey ready: tap to talk, hold to switch the microphone off/on.");
            if PGDN_HA.get().is_some() {
                log_line(&shared.base_dir, "Page Down hotkey ready: tap keeps the tube light and stops the door timer, double tap = off, hold = on.");
            }
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !pgup_hook.is_null() {
            UnhookWindowsHookEx(pgup_hook);
        }
        PGUP_HWND.store(0, Ordering::SeqCst);
        shutdown_voice_server(voice_port);
        log_line(&shared.base_dir, "Mimir UI loop exited.");
        nid.uFlags = 0;
        Shell_NotifyIconW(NIM_DELETE, &nid);
        if !icon_active.is_null() {
            DestroyIcon(icon_active);
        }
        if !icon_muted.is_null() {
            DestroyIcon(icon_muted);
        }
    }
}

/// Gates spontaneous idle check-ins so Mimir starts a chat only occasionally when quiet.
struct IdleCheckinWatch {
    started_at: Instant,
    last_probe: Instant,
    last_checkin: Option<Instant>,
    cooldown: Duration,
}

impl IdleCheckinWatch {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            started_at: now,
            last_probe: now,
            last_checkin: None,
            cooldown: Duration::from_secs(45 * 60),
        }
    }

    fn ready_to_probe(&self, now: Instant, last_interaction: Instant, last_tts_end: Instant) -> bool {
        if now.duration_since(self.last_probe) < Duration::from_secs(30) {
            return false;
        }
        if now.duration_since(self.started_at) < Duration::from_secs(10 * 60) {
            return false;
        }
        if now.duration_since(last_interaction) < Duration::from_secs(15 * 60) {
            return false;
        }
        if now.duration_since(last_tts_end) < Duration::from_secs(10 * 60) {
            return false;
        }
        if let Some(prev) = self.last_checkin {
            if now.duration_since(prev) < self.cooldown {
                return false;
            }
        }
        true
    }

    fn mark_probed(&mut self, now: Instant) {
        self.last_probe = now;
    }

    fn record_checkin(&mut self, now: Instant, dismissed: bool) {
        self.last_checkin = Some(now);
        self.cooldown = if dismissed {
            Duration::from_secs(120 * 60)
        } else {
            let jitter = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| (d.subsec_nanos() % 1500) as u64)
                .unwrap_or(600);
            Duration::from_secs(45 * 60 + jitter) // 45-70 min
        };
    }
}

fn is_idle_dismiss(text: &str) -> bool {
    let low = text
        .trim()
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | '!' | '?'))
        .to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "no" | "nope" | "nah" | "nothing" | "none" | "later" | "not now" | "never mind" | "nevermind"
    ) {
        return true;
    }
    [
        "not now",
        "leave me alone",
        "shut up",
        "be quiet",
        "stop talking",
        "no thanks",
        "i'm busy",
        "im busy",
        "talk later",
        "maybe later",
        "that's all",
        "that is all",
    ]
    .iter()
    .any(|p| low.contains(p))
}

#[cfg(test)]
mod idle_checkin_tests {
    use super::{is_idle_dismiss, IdleCheckinWatch};
    use std::time::{Duration, Instant};

    #[test]
    fn idle_watch_respects_startup_interaction_and_cooldown() {
        let t0 = Instant::now();
        let mut w = IdleCheckinWatch {
            started_at: t0,
            last_probe: t0,
            last_checkin: None,
            cooldown: Duration::from_secs(45 * 60),
        };
        assert!(!w.ready_to_probe(t0 + Duration::from_secs(60), t0, t0));
        let t_ok = t0 + Duration::from_secs(20 * 60);
        // Recent interaction blocks check-in
        assert!(!w.ready_to_probe(t_ok, t_ok - Duration::from_secs(120), t0));
        // Quiet for 20 min allows probe
        assert!(w.ready_to_probe(t_ok, t0, t0));
        w.record_checkin(t_ok, true);
        assert!(!w.ready_to_probe(t_ok + Duration::from_secs(60 * 60), t0, t0));
        assert!(w.ready_to_probe(t_ok + Duration::from_secs(121 * 60), t0, t0));
    }

    #[test]
    fn dismiss_does_not_swallow_real_answers() {
        assert!(is_idle_dismiss("not now"));
        assert!(is_idle_dismiss("No thanks, I'm busy."));
        assert!(!is_idle_dismiss("Yeah I'm okay, just tired."));
        assert!(!is_idle_dismiss("Doing alright, what's up?"));
        assert!(!is_idle_dismiss("I'm fine, play some music."));
    }
}

#[cfg(test)]
mod door_battery_tests {
    use super::DoorBatteryWatch;

    #[test]
    fn says_it_once_per_low_spell() {
        let mut w = DoorBatteryWatch::default();
        assert_eq!(w.evaluate("off", "85"), None);
        let first = w.evaluate("on", "18").unwrap();
        assert!(first.contains("18 percent"), "{}", first);
        assert_eq!(w.evaluate("on", "17"), None);
        assert_eq!(w.evaluate("unavailable", ""), None);
        assert_eq!(w.evaluate("on", "16"), None);
        assert_eq!(w.evaluate("off", "100"), None);
        assert!(w.evaluate("on", "19.4").unwrap().contains("19 percent"));
    }
}

#[cfg(test)]
mod tests {
    use super::audio::record_command_raw;
    use super::brain::{detect_goodnight_intent, strip_wake_prefix};
    use super::*;

    static VOSK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The voice server answers a moment after its start: that long an alert waits, and no longer than it has to.
    #[test]
    fn alerts_wait_for_his_own_voice() {
        use std::io::{Read, Write};
        let run = |cmd: &str| Command::new("cmd").args(["/c", cmd]).stdout(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut server = run("ping -n 20 127.0.0.1");
        assert!(!wait_for_voice(port, &mut server, Duration::from_millis(700)), "nobody answers yet");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            let l = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            // the first caller may have given up already
            for mut c in l.incoming().flatten() {
                let _ = c.set_read_timeout(Some(Duration::from_millis(300)));
                let _ = c.read(&mut [0u8; 1024]);
                let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        assert!(wait_for_voice(port, &mut server, Duration::from_secs(20)), "ready");
        let _ = server.kill();
        // a server that broke off is not waited for
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let t0 = Instant::now();
        assert!(!wait_for_voice(port, &mut run("exit 1"), Duration::from_secs(60)));
        assert!(t0.elapsed() < Duration::from_secs(20));

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send("The door sensor still needs charging, lad.").unwrap();
        assert_eq!(next_alert(&rx, true), None);
        assert!(next_alert(&rx, false).is_some(), "said when the voice is there");
    }

    /// What the offline model (the fallback while Groq is at its limit) makes of common commands, read
    /// by the local Piper voice. Prints only; no network, nothing pressed.
    /// cargo test --bin mimir offline_model_hears_commands -- --ignored --nocapture
    #[test]
    #[ignore]
    fn offline_model_hears_commands() {
        let base = crate::personal::base();
        let vosk_dir = base.join("models\\vosk-model-small-en-in-0.4");
        let mut spotter = VoskWakeSpotter::new(&base, &vosk_dir).expect("vosk init");
        for phrase in [
            "Paste it here.",
            "Copy this file.",
            "Open Brave.",
            "Select the first file.",
            "Select all the text.",
            "Scroll to the bottom.",
            "Minimize this window.",
            "Turn off the tube light.",
            "What time is it?",
        ] {
            let mut clip = piper_synth_16k_test(&base, phrase);
            audio::normalize_recording(&mut clip);
            let heard = spotter.transcribe_offline_f32(&clip).unwrap_or_else(|e| format!("<error {}>", e));
            println!("offline | {:28} -> {}", phrase, heard);
        }
    }

    fn piper_synth_16k_test(base: &Path, text: &str) -> Vec<f32> {
        let piper_exe = base.join("piper\\piper\\piper.exe");
        let ryan_onnx = base.join("models\\piper-ryan\\en_US-ryan-medium.onnx");
        let mut child = Command::new(piper_exe)
            .args(["--model", ryan_onnx.to_str().unwrap(), "--output-raw"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn piper");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait piper");
        assert!(out.status.success());
        assert!(out.stdout.len() > 8000);

        let src: Vec<f32> = out
            .stdout
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect();
        let step = 22050.0f64 / 16000.0;
        let mut dst = Vec::new();
        let mut pos = 0.0f64;
        while (pos as usize) + 1 < src.len() {
            let i = pos as usize;
            let f = (pos - i as f64) as f32;
            dst.push(src[i] * (1.0 - f) + src[i + 1] * f);
            pos += step;
        }
        dst
    }

    #[test]
    fn test_format_for_speech_wake_and_self_echo() {
        assert_eq!(
            audio::format_for_speech("Good afternoon Alex, Alex's PC is cool."),
            "Good afternoon Allix, Allix's PC is cool."
        );
        assert_eq!(audio::format_for_speech("alex"), "Allix");
        assert_eq!(audio::format_for_speech("Mimir is ready"), "Mee-meer is ready");
        assert_eq!(
            audio::format_for_speech("Set a 10\u{2011}second timer, Mimir."),
            "Set a 10-second timer, Mee-meer."
        );
        assert_eq!(strip_wake_prefix("Hey Mimir, open Valorant"), "open Valorant");
        assert_eq!(
            strip_wake_prefix("Hey Mimir. What time is sunrise?"),
            "What time is sunrise?"
        );
        // Self-echo suppression checks
        assert!(is_self_echo(
            "running on your desktop PC in Springfield",
            "I am running on your desktop PC in Springfield right now."
        ));
        assert!(!is_self_echo(
            "Turn off advanced mode",
            "Advanced mode is now active and I am listening."
        ));
        assert!(!is_self_echo(
            "What about tomorrow evening?",
            "Sunrise is at 7:00 AM tomorrow."
        ));
    }

    #[test]
    fn test_vosk_mimir_no_false_positives() {
        let _guard = VOSK_TEST_LOCK.lock().unwrap();
        let base = crate::personal::base();
        let vosk_dir = base.join("models\\vosk-model-small-en-in-0.4");
        let mut spotter = VoskWakeSpotter::new(&base, &vosk_dir).expect("vosk init");

        for (phrase, expect) in [
            ("Hey Mimir", true),
            ("Hey Mi-mir", true),
            ("Hey Mih-mir", true),
            ("Hey Mim-ir", true),
            ("Hey Memer", true),
            ("Hey Mimr", true),
            ("Hey Mee-meer", true),
            ("Hey Mee-meer, how is the weather today?", true),
            ("Hey Mi-mir, open Valorant", true),
            ("Mee-meer", false),
            ("May-mere", false),
            ("Mimir", false),
            ("Hey May-mere", true),
            ("Hey", false),
            ("Hey remember to check that", false),
            ("Hey my friend how are you", false),
            ("Hey look in the mirror", false),
            ("Can you check my mirror", false),
            ("I am a member of this", false),
            ("Hey guys welcome back to the video", false),
            ("Remember to look in the mirror", false),
            ("Playing sound through my speakers", false),
            ("Come to the TV", false),
        ] {
            spotter.reset();
            let speech = piper_synth_16k_test(&base, phrase);
            let mut sig = vec![0.0f32; 8000];
            for (idx, s) in sig.iter_mut().enumerate() {
                *s = ((idx as f32 * 0.37).sin()) * 0.0003;
            }
            for s in &speech {
                sig.push(s * 0.008);
            }
            // 600ms trailing silence triggers 320ms fast-finalize cleanly just like live standby loop
            for idx in 0..9600 {
                sig.push(((idx as f32 * 0.37).sin()) * 0.0003);
            }

            let mut agc = SoftMicAgc::new();
            let mut hits = Vec::new();
            let mut saw_v = false;
            let mut quiet_c: u8 = 0;
            for ch in sig.chunks(1280) {
                let mut buf = ch.to_vec();
                let (raw_rms, boosted) = agc.process_for_kws(&mut buf);
                if raw_rms >= (agc.baseline_raw_rms * 1.35).max(0.00075) {
                    saw_v = true;
                    quiet_c = 0;
                } else if saw_v {
                    quiet_c = quiet_c.saturating_add(1);
                }
                if let Some(hit) = spotter.process_f32_chunk(&boosted) {
                    hits.push(hit);
                    saw_v = false;
                    quiet_c = 0;
                } else if saw_v && quiet_c >= 4 {
                    if let Some(hit) = spotter.finalize_speech() {
                        hits.push(hit);
                    }
                    saw_v = false;
                    quiet_c = 0;
                }
            }
            println!(
                "0.008x Vosk Mimir | {:44} | expect={} | hits={:?}",
                phrase, expect, hits
            );
            assert_eq!(
                !hits.is_empty(),
                expect,
                "Failed Mimir Vosk check for '{}'",
                phrase
            );
        }

        let (tx, rx) = std::sync::mpsc::sync_channel(96);
        let cmd_speech = piper_synth_16k_test(&base, "How is the weather today?");
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.00055;
        let _ = tx.send(vec![0.0004f32; 1280]);
        for ch in cmd_speech.chunks(1280) {
            let scaled: Vec<f32> = ch.iter().map(|&s| s * 0.005).collect();
            let _ = tx.send(scaled);
        }
        for _ in 0..27 {
            let _ = tx.send(vec![0.0004f32; 1280]);
        }
        let rec = record_command_raw(&rx, &mut agc).expect("record_command_raw soft speech");
        let peak = rec.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(peak > 0.35);

        let env = load_env(&base.join(".env"));
        let wav = floats_to_wav16k(&rec);
        let txt = groq_stt(&env["GROQ_API_KEY"], &wav).expect("groq_stt failed");
        println!("0.005x normalized Groq STT -> {:?}", txt);
        assert!(txt.to_ascii_lowercase().contains("weather"));
        // Verify bounded winmm waveOut handles rapid back-to-back playback cleanly without deadlocks
        for n in [800usize, 4410, 1200, 3200, 800] {
            play_f32_wasapi(&vec![0.0f32; n], 22050)
                .expect("winmm waveOut rapid playback should never hang");
        }
        assert_eq!(audio::format_for_speech("What\u{2019}s next, Alex?"), "What's next, Allix?");
    }

    #[test]
    fn test_live_mic_open_and_stream() {
        let mic = open_wasapi_16k().expect("open_wasapi_16k live mic failed");
        println!("Live mic opened: {}", mic.device_name);
        let mut chunks = 0usize;
        let deadline = Instant::now() + Duration::from_millis(1600);
        while Instant::now() < deadline && chunks < 6 {
            if let Ok(c) = mic.rx.recv_timeout(Duration::from_millis(300)) {
                if !c.is_empty() {
                    chunks += 1;
                }
            }
        }
        println!("Live mic chunks received in <=1.6s: {}", chunks);
        assert!(
            chunks >= 5,
            "Expected >=5 live mic chunks from [{}], got {}",
            mic.device_name,
            chunks
        );
    }

    #[test]
    fn test_pc_controls_and_safety() {
        let stats = execute_pc_action("pc_stats", None, None);
        println!("PC stats: {}", stats);
        assert_eq!(stats["online"], true);
        assert_eq!(stats["ok"], true);
        assert_eq!(stats["assistant"], "Mimir");
        assert!(stats["ram_total_gb"].as_f64().unwrap_or(0.0) > 1.0);

        let apps = execute_pc_action("list_apps", None, None);
        assert_eq!(apps["ok"], true);

        let audio = execute_pc_action("audio_status", None, None);
        println!("Audio status: {}", audio);
        assert_eq!(audio["ok"], true);

        let wifi = execute_pc_action("wifi_status", None, None);
        assert_eq!(wifi["ok"], true);
        assert!(wifi["nearby_network_count"].as_u64().is_some());

        let bt = execute_pc_action("bluetooth_status", None, None);
        assert_eq!(bt["ok"], true);

        let hid = execute_pc_action("hid_status", None, None);
        assert_eq!(hid["ok"], true);

        let wins = execute_pc_action("list_windows", None, None);
        assert_eq!(wins["ok"], true);

        let deny_game = execute_pc_action("close_app", Some("valorant"), None);
        assert_eq!(deny_game["ok"], false);
        let deny_steam = execute_pc_action("close_app", Some("It Takes Two"), None);
        assert_eq!(deny_steam["ok"], false);

        assert_eq!(
            pc::detect_pc_intent("Open brave."),
            Some("Opening Brave on your PC.".to_string())
        );
        assert_eq!(
            pc::detect_pc_intent("You can open my default browser and open youtube.com there."),
            Some("Opening YouTube in your default browser now.".to_string())
        );
        assert_eq!(
            pc::detect_pc_intent("Can you open Spotify and resume playing?"),
            Some("Spotify is launching now and resuming playback.".to_string())
        );
    }

    #[test]
    fn test_ha_and_groq_brain_pc_identity_and_advanced_mode() {
        let base = crate::personal::base();
        let env = load_env(&base.join(".env"));
        let mut ha = HaClient::new(env["HA_URL"].clone(), env["HA_TOKEN"].clone());
        let t_ha = Instant::now();
        let summary = ha.get_summary();
        let ha_dt = t_ha.elapsed();
        assert!(
            ha_dt < Duration::from_secs(4),
            "HA summary check took too long ({:?}) — connect timeout regression",
            ha_dt
        );
        if !summary.is_empty() {
            assert!(summary.contains("Next sunrise"), "Missing sunrise");
            assert!(summary.contains("Daily weather forecast"), "Missing forecast");
        } else {
            println!("HP HA server offline during test (failed fast in {:?})", ha_dt);
            // Second call must hit negative cache in <5ms
            let t_cached = Instant::now();
            assert!(ha.get_summary().is_empty());
            assert!(t_cached.elapsed() < Duration::from_millis(20));
        }

        let mut brain = MimirBrain::new(env["GROQ_API_KEY"].clone(), ha);
        let ans_host = brain
            .ask("Which computer are you currently running on? My HP laptop or my Windows PC?")
            .expect("host ask failed");
        println!("Identity reply ({}): {}", brain.last_backend, ans_host);
        assert!(
            ans_host.to_ascii_lowercase().contains("pc") || ans_host.to_ascii_lowercase().contains("desktop"),
            "Expected Mimir to confirm running on PC, got: {}",
            ans_host
        );

        assert_eq!(
            brain::detect_advanced_mode_intent("What is advanced mode?"),
            None
        );
        assert_eq!(
            brain::detect_advanced_mode_intent("Turn off advance mode"),
            Some((false, true))
        );
        assert_eq!(
            brain::detect_advanced_mode_intent("Turn advance mode off"),
            Some((false, true))
        );
        assert_eq!(
            brain::detect_advanced_mode_intent("Go back to standby"),
            Some((false, true))
        );
        assert_eq!(
            brain::detect_advanced_mode_intent("Turn off advanced mode and mute volume"),
            Some((false, false))
        );

        let ans_adv = brain
            .ask("Turn on advanced mode")
            .expect("adv ask failed");
        println!("Advanced mode ON reply ({}): {} | pending={:?}", brain.last_backend, ans_adv, brain.pending_advanced_mode);
        assert_eq!(brain.pending_advanced_mode, Some(true));
        assert!(brain.advanced_mode_active);
        brain.pending_advanced_mode = None;

        let ans_off = brain
            .ask("Turn off advance mode.")
            .expect("adv off ask failed");
        println!("Advanced mode OFF reply ({}): {} | pending={:?}", brain.last_backend, ans_off, brain.pending_advanced_mode);
        assert_eq!(brain.pending_advanced_mode, Some(false));
        assert!(!brain.advanced_mode_active);
    }

    #[test]
    fn test_nectar_link_and_zero_cloud_privacy() {
        assert_eq!(
            nectar::detect_nectar_intent("Read my notifications"),
            Some(nectar::NectarQuery::ReadNotifications {
                app_filter: None,
                include_pc: false
            })
        );
        assert_eq!(
            nectar::detect_nectar_intent("Any OTP on my phone?"),
            Some(nectar::NectarQuery::ReadOtp)
        );
        assert_eq!(
            nectar::detect_nectar_intent("Check Nectar Link"),
            Some(nectar::NectarQuery::DeviceStatus)
        );
        assert_eq!(
            nectar::detect_nectar_intent("Check all device stats"),
            Some(nectar::NectarQuery::AllDeviceStats)
        );
        assert_eq!(
            nectar::detect_nectar_intent("Check my phone stats"),
            Some(nectar::NectarQuery::PhoneStats)
        );
        assert_eq!(
            nectar::detect_nectar_intent("Tell me about my phone's battery."),
            Some(nectar::NectarQuery::PhoneStats)
        );
        assert_eq!(
            nectar::detect_nectar_intent("Can you open Ampere app on my phone?"),
            Some(nectar::NectarQuery::OpenPhoneApp {
                target: "ampere".to_string(),
                mirror_on_pc: false,
            })
        );
        assert_eq!(
            nectar::detect_nectar_intent("Open YouTube on my phone"),
            Some(nectar::NectarQuery::OpenPhoneApp {
                target: "youtube".to_string(),
                mirror_on_pc: false,
            })
        );
        assert_eq!(pc::detect_pc_intent("Open YouTube on my phone"), None);
        assert_eq!(
            nectar::detect_nectar_intent("Read my Windows notifications"),
            Some(nectar::NectarQuery::ReadNotifications {
                app_filter: None,
                include_pc: true
            })
        );

        assert_eq!(nectar::extract_otp_codes("Your verification code is 482910 for login"), vec!["482910"]);
        assert_eq!(nectar::format_digits_for_speech("Your OTP is 482910."), "Your OTP is 4 8 2 9 1 0.");
        assert_eq!(
            nectar::scrub_sensitive_for_cloud("My bank OTP is 482910 please note"),
            "My bank OTP is [REDACTED_SECRET] please note"
        );
        let texts = nectar::extract_toast_texts(
            "<toast><visual><binding><text>SBI</text><text>OTP &amp; code is 739104</text></binding></visual></toast>",
        );
        assert_eq!(texts, vec!["SBI", "OTP & code is 739104"]);

        let health = nectar::nectar_health_summary();
        println!("Nectar health summary: {}", health);
        assert_eq!(health["configured"], true);
        assert_eq!(health["port"], 53320);
        assert_eq!(health["api_reachable"], true);

        // Zero-cloud test: INVALID_CLOUD_KEY proves neither notifications/OTPs nor Private Mode call Groq
        let mut isolated_brain = MimirBrain::new(
            "INVALID_CLOUD_KEY".into(),
            HaClient::new(String::new(), String::new()),
        );
        let r_notif = isolated_brain
            .ask("Read my notifications")
            .expect("local nectar notifications must never hit cloud");
        assert_eq!(isolated_brain.last_backend, "local-nectar");
        assert!(isolated_brain.last_reply_sensitive);
        println!("Local Nectar status len={} (redacted check)", r_notif.len());

        let r_priv = isolated_brain
            .ask("Turn on offline private mode")
            .expect("private mode switch must be local");
        assert_eq!(isolated_brain.pending_private_mode, Some(true));
        assert!(isolated_brain.private_mode);
        assert!(r_priv.to_ascii_lowercase().contains("offline private mode"));

        let r_otp = isolated_brain
            .ask("Do I have any OTP?")
            .expect("local OTP check failed");
        assert_eq!(isolated_brain.last_backend, "local-nectar");
        assert!(isolated_brain.last_reply_sensitive);
        assert!(!r_otp.is_empty());

        let r_stats = isolated_brain
            .ask("Check my CPU stats")
            .expect("offline PC stats failed");
        assert_eq!(isolated_brain.last_backend, "local-offline");
        assert!(r_stats.contains("CPU"));

        let r_all_stats = isolated_brain
            .ask("Check all device stats")
            .expect("local all device stats failed");
        assert_eq!(isolated_brain.last_backend, "local-nectar");
        assert!(r_all_stats.contains("On your PC") && r_all_stats.contains("Your phone"));
        println!("All device stats -> {}", r_all_stats);

        let r_bat = isolated_brain
            .ask("Can you tell me my phone's battery right now and current charging status as well?")
            .expect("phone battery query failed");
        assert_eq!(isolated_brain.last_backend, "local-nectar");
        assert!(r_bat.contains("Your phone"));
        assert!(!personal::get().phone_adb.iter().any(|w| r_bat.to_lowercase().contains(w)));
        println!("Phone battery -> {}", r_bat);

        let r_repeat = isolated_brain
            .ask("Oh, tell me what you just said.")
            .expect("repeat memory query failed");
        assert_eq!(isolated_brain.last_backend, "local-memory");
        assert!(r_repeat.contains("Your phone"));
        println!("Repeat check -> {}", r_repeat);

        let r_phone_app = isolated_brain
            .ask("Open YouTube on my phone")
            .expect("local phone app launch failed");
        assert_eq!(isolated_brain.last_backend, "local-nectar");
        assert!(!r_phone_app.is_empty());
        println!("Phone app open -> {}", r_phone_app);

        let r_ampere = isolated_brain
            .ask("Can you open Ampere app on my phone?")
            .expect("Ampere local path failed");
        assert_eq!(isolated_brain.last_backend, "local-nectar");
        assert!(!r_ampere.is_empty());
        assert!(!r_ampere.contains("Wireless ADB") && !r_ampere.contains("Wireless Debugging"));
        println!("Ampere open -> {}", r_ampere);

        let _guard = VOSK_TEST_LOCK.lock().unwrap();
        let base = crate::personal::base();
        let vosk_dir = base.join("models\\vosk-model-small-en-in-0.4");
        let mut spotter = VoskWakeSpotter::new(&base, &vosk_dir).expect("vosk init");
        let speech = piper_synth_16k_test(&base, "read my notifications");
        let offline_txt = spotter
            .transcribe_offline_f32(&speech)
            .expect("offline vosk stt failed");
        println!("Offline Vosk STT -> {:?}", offline_txt);
        assert!(
            offline_txt.contains("notification") || offline_txt.contains("read"),
            "Unexpected offline Vosk transcript: {:?}",
            offline_txt
        );
    }

    #[test]
    fn test_timers_and_antigravity_notifications() {
        let env = load_env(&crate::personal::base().join(".env"));
        let ha = HaClient::new("http://127.0.0.1:8123".into(), "".into());
        let timer_mgr = Arc::new(Mutex::new(TimerManager::new()));
        let cal_mgr = Arc::new(Mutex::new(calendar::CalendarManager::load(None, Vec::new())));
        let mut brain = MimirBrain::new(env["GROQ_API_KEY"].clone(), ha)
            .with_timer_mgr(timer_mgr.clone())
            .with_calendar_mgr(cal_mgr.clone());

        // 1. Test "Can you set a timer for 5 minutes please?"
        let r1 = brain.ask("Can you set a timer for 5 minutes please?").expect("timer set failed");
        assert_eq!(brain.last_backend, "local-timer");
        assert!(r1.contains("Timer set for 5 minutes"));
        assert!(brain.pending_silent_tts);
        assert!(brain.pending_brave_timer.is_some());
        assert_eq!(timer_mgr.lock().unwrap().timers.len(), 1);

        // 2. Test "Can you remind me after 5 minutes?"
        let r2 = brain.ask("Can you remind me after 5 minutes?").expect("reminder set failed");
        assert_eq!(brain.last_backend, "local-timer");
        assert!(r2.contains("Reminder set for 5 minutes"));
        assert!(!brain.pending_silent_tts);
        assert_eq!(timer_mgr.lock().unwrap().timers.len(), 2);

        // 3. Test status check
        let r3 = brain.ask("How much time is left on my timer?").expect("status failed");
        assert_eq!(brain.last_backend, "local-timer");
        assert!(r3.contains("remaining"));

        // 4. Test cancel timer + recurring daily reminder + smart cancellation
        let r4 = brain.ask("Cancel the timer").expect("cancel failed");
        assert_eq!(brain.last_backend, "local-timer");
        assert!(r4.contains("Cancelled"));

        let r_daily = brain.ask("Tell me everyday that im getting late at 8 am").expect("daily reminder failed");
        assert!(r_daily.contains("Daily reminder set for 8:00 AM"));
        let r_off = brain.ask("Turn off reminder about 8 pm late").expect("daily cancel failed");
        assert!(r_off.contains("Turned off daily reminder"));

        // 4b. Test Calendar add + query restore-point follow-up
        let r_add_cal = brain.ask("Add make a restore point to my schedule today and my phone should notify me").expect("cal add failed");
        assert_eq!(brain.last_backend, "local-calendar");
        assert!(r_add_cal.contains("make a restore point"));
        let r_q_cal = brain.ask("Oh, what is on my schedule today?").expect("cal query failed");
        assert_eq!(brain.last_backend, "local-calendar");
        assert!(r_q_cal.to_ascii_lowercase().contains("make a restore point"));
        assert!(brain.pending_schedule_restore);

        // 5. Test summary cleaning for speech
        let raw_md = "```json\n{\"test\": 1}\n```\n# Header\nThis is the completed task. Everything is working smoothly.\n```rust\nfn main() {}\n```";
        let cleaned = clean_summary_for_speech(raw_md);
        assert!(!cleaned.contains("```"));
        assert!(!cleaned.contains("# Header"));
        assert!(cleaned.contains("completed task"));

        // 6. Test notification queuing
        let shared = Arc::new(SharedState {
            status: Mutex::new("listening".into()),
            mic_name: Mutex::new("mic".into()),
            last_backend: Mutex::new("groq".into()),
            stop: AtomicBool::new(false),
            manual_trigger: AtomicBool::new(false),
            advanced_mode: AtomicBool::new(false),
            private_mode: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            icon_active: AtomicUsize::new(0),
            icon_muted: AtomicUsize::new(0),
            base_dir: crate::personal::base(),
            ha_url: "".into(),
            voice_port: 9878,
            hwnd: Mutex::new(0),
            timer_mgr: timer_mgr.clone(),
            pending_announcements: Mutex::new(VecDeque::new()),
        });

        shared.pending_announcements.lock().unwrap().push_back(AntigravityNotification {
            summary: "Done updating Mimir.".into(),
            question: "Would you like to hear what was done?".into(),
            details: "".into(),
        });
        assert_eq!(shared.pending_announcements.lock().unwrap().len(), 1);
        let popped = shared.pending_announcements.lock().unwrap().pop_front().unwrap();
        assert_eq!(popped.summary, "Done updating Mimir.");
    }

    #[test]
    fn test_kws_python_rust_parity_and_streaming() {
        let base = crate::personal::base();
        let vec_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(base.join("rust_mimir\\assets\\oww_test_vectors.json"))
                .expect("oww_test_vectors.json missing"),
        )
        .expect("parse oww_test_vectors.json");

        let mut kws = NeuralWakeSpotter::load_default(&base).expect("NeuralWakeSpotter init failed");

        for key in ["pos", "neg"] {
            let entry = &vec_json[key];
            let samples: Vec<f32> = entry["samples"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap() as f32)
                .collect();
            let t0 = Instant::now();
            let (peak, probs, _first8) = kws.score_oww_clip(&samples);
            let dt = t0.elapsed();
            let ref_peak = entry["peak_prob"].as_f64().unwrap() as f32;
            assert!(
                (peak - ref_peak).abs() < 0.005,
                "OWW prob parity drift {}: rust={:.4} py={:.4}",
                key,
                peak,
                ref_peak
            );
            println!(
                "OWW parity [{}]: rust_peak={:.4} py_peak={:.4} ({:.2}ms for {} hops)",
                key,
                peak,
                ref_peak,
                dt.as_secs_f32() * 1000.0,
                probs.len()
            );
        }

        // Streaming phrase check through SoftMicAgc (Piper neural voice + real log adversarial traps)
        let mut false_pos = Vec::new();
        let mut misses = Vec::new();
        for (phrase, expect) in [
            ("Hey Mimir", true),
            ("Hey Mi-mir", true),
            ("Hey Mih-mir", true),
            ("Hey Mim-ir", true),
            ("Hey Mee-mir", true),
            ("Hey May-mere", true),
            ("Hemimir", true),
            ("Hey Mi-mir, open Valorant", true),
            ("Hey Mimir, set a timer for ten minutes", true),
            ("Mee-meer", false),
            ("May-mere", false),
            ("Mimir", false),
            ("Hey", false),
            ("memoir", false),
            ("memoir in american english however this is normally pronounced as memoir", false),
            ("along with A, B, Start and Select", false),
            ("Launching the WhatsApp application on my physical phone", false),
            ("Hey remember to check that", false),
            ("Hey my friend how are you", false),
            ("Hey look in the mirror", false),
            ("Can you check my mirror", false),
            ("I am a member of this", false),
            ("Hey guys welcome back to the video", false),
            ("Remember to look in the mirror", false),
            ("Playing sound through my speakers", false),
            ("Come to the TV", false),
        ] {
            kws.reset();
            let speech = piper_synth_16k_test(&base, phrase);
            let mut sig = vec![0.0f32; 24000];
            for (idx, s) in sig.iter_mut().enumerate() {
                *s = ((idx as f32 * 0.37).sin()) * 0.0003;
            }
            for s in &speech {
                sig.push(s * 0.008);
            }
            for idx in 0..16000 {
                sig.push(((idx as f32 * 0.37).sin()) * 0.0003);
            }
            let mut agc = SoftMicAgc::new();
            let mut hit_prob = 0.0f32;
            let mut triggered = false;
            for ch in sig.chunks(1280) {
                let mut buf = ch.to_vec();
                let (raw_rms, _) = agc.process_for_kws(&mut buf);
                let audible = raw_rms >= audio::audible_level(agc.baseline_raw_rms);
                if let Some(hit) = kws.feed(&buf, audible) {
                    triggered = true;
                    hit_prob = hit_prob.max(hit.peak_prob);
                } else {
                    hit_prob = hit_prob.max(kws.last_prob());
                }
            }
            println!("OWW stream | {:60} | expect={} | trig={} (peak={:.3})", phrase, expect, triggered, hit_prob);
            if expect && !triggered {
                misses.push(phrase);
            } else if !expect && triggered {
                false_pos.push(phrase);
            }
        }
        assert!(misses.is_empty(), "OpenWakeWord missed positive phrases: {:?}", misses);
        assert!(false_pos.is_empty(), "OpenWakeWord false positives: {:?}", false_pos);
    }

    #[test]
    fn test_two_second_silence_and_nothing_said() {
        // 1. Bare wake phrases + punctuation must strip to "" and trigger nothing-said decline
        assert_eq!(strip_wake_prefix("Hey Mimir"), "");
        assert_eq!(strip_wake_prefix("Hey Mimir?"), "");
        assert_eq!(strip_wake_prefix("Hey, Mimir!"), "");
        assert_eq!(strip_wake_prefix("Mimir..."), "");
        assert_eq!(strip_wake_prefix("Mimir's battery?"), "Mimir's battery?");
        assert_eq!(strip_wake_prefix("Hey Mimir, open Valorant"), "open Valorant");

        assert!(is_non_command_after_wake("", 6400));
        assert!(is_non_command_after_wake("Oh.", 6400));
        assert!(is_non_command_after_wake("Oh.", 80000));
        assert!(is_non_command_after_wake("you", 38400));
        assert!(is_non_command_after_wake("so", 80000));
        assert!(is_non_command_after_wake("so, so, so", 80000));
        assert!(is_non_command_after_wake("Thank you.", 80000));
        assert!(!is_non_command_after_wake("so tell me the time", 80000));
        assert!(!is_non_command_after_wake("stop", 38400));
        assert!(!is_non_command_after_wake("time", 38400));
        assert!(!is_non_command_after_wake("status", 38400));
        assert!(is_clearly_non_wake_tv_speech("and here we see s frank hunter approaching", 3));
        assert!(is_clearly_non_wake_tv_speech("like basically we can do a quick test", 4));
        assert!(!is_clearly_non_wake_tv_speech("hey may mere open valorant", 3));
        assert!(!is_clearly_non_wake_tv_speech("hey mirror", 3));
        assert!(!is_clearly_non_wake_tv_speech("", 3));

        // 2. Empty 2.0s after wake -> record_command_raw must return None cleanly in ~2.0s ("nothing said")
        let (tx_empty, rx_empty) = std::sync::mpsc::sync_channel(64);
        let mut agc_empty = SoftMicAgc::new();
        agc_empty.baseline_raw_rms = 0.0003;
        std::thread::spawn(move || {
            for _ in 0..30 {
                if tx_empty.send(vec![0.0002f32; 1280]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
        });
        let t_empty = Instant::now();
        let rec_empty = record_command_raw(&rx_empty, &mut agc_empty);
        let empty_dt = t_empty.elapsed();
        assert!(rec_empty.is_none(), "2s silence must return None (nothing said)");
        assert!(
            empty_dt >= Duration::from_millis(1850) && empty_dt <= Duration::from_millis(2600),
            "2s empty wait took {:?}",
            empty_dt
        );

        // 3. Speech + 1.1s mid-sentence pause + more speech + 2.0s silence MUST NOT prematurely cut off at 1.1s!
        let (tx, rx) = std::sync::mpsc::sync_channel(128);
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0003;
        let _ = tx.send(vec![0.0002f32; 1280]);
        for _ in 0..6 {
            let _ = tx.send(vec![0.04f32; 1280]); // Part 1 (480ms)
        }
        for _ in 0..14 {
            let _ = tx.send(vec![0.0002f32; 1280]); // 1.12s pause (must NOT cut off!)
        }
        for _ in 0..6 {
            let _ = tx.send(vec![0.04f32; 1280]); // Part 2 (480ms)
        }
        for _ in 0..27 {
            let _ = tx.send(vec![0.0002f32; 1280]); // 2.16s final silence (>=25 chunks)
        }
        let rec = record_command_raw(&rx, &mut agc).expect("should capture both parts across 1.1s pause");
        // Expect 2 chunks preroll + 6 + 14 + 6 + 25 = 53 chunks (67,840 samples)
        assert!(
            rec.len() >= 50 * 1280,
            "1.12s pause cut off early! len={} samples (<64000)",
            rec.len()
        );
    }

    #[test]
    fn test_tray_mute_toggle_and_tooltip() {
        let st = SharedState {
            status: Mutex::new("listening".into()),
            mic_name: Mutex::new("TestMic".into()),
            last_backend: Mutex::new("groq".into()),
            stop: AtomicBool::new(false),
            manual_trigger: AtomicBool::new(false),
            advanced_mode: AtomicBool::new(false),
            private_mode: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            icon_active: AtomicUsize::new(0),
            icon_muted: AtomicUsize::new(0),
            base_dir: PathBuf::from("."),
            ha_url: String::new(),
            voice_port: 9878,
            hwnd: Mutex::new(0),
            timer_mgr: Arc::new(Mutex::new(TimerManager::new())),
            pending_announcements: Mutex::new(VecDeque::new()),
        };

        assert!(!st.muted.load(Ordering::Relaxed));
        assert_eq!(format_tray_tip("listening", false, false, false), "Mimir (listening)");
        assert!(toggle_tray_mute_state(&st));
        assert!(st.muted.load(Ordering::Relaxed));
        assert!(format_tray_tip("muted", true, false, false).contains("MUTED"));
        assert!(!toggle_tray_mute_state(&st));
        assert!(!st.muted.load(Ordering::Relaxed));
    }

    #[test]
    fn test_mimir_sarcastic_persona() {
        let base = crate::personal::base();
        let env = load_env(&base.join(".env"));
        let ha = HaClient::new(String::new(), String::new());
        let mut brain = MimirBrain::new(env["GROQ_API_KEY"].clone(), ha);

        let r_beer = brain.ask("Beer please.").expect("beer banter failed");
        println!("Persona [Beer please] ({}): {}", brain.last_backend, r_beer);
        let bl = r_beer.to_ascii_lowercase();
        assert!(!bl.contains("cannot procure") && !bl.contains("unable to procure") && !bl.contains("as an ai"),
            "Too robotic on meme prompt: {}", r_beer);
        assert!(!r_beer.contains('*') && !r_beer.contains("<think>"), "Formatting leak: {}", r_beer);

        let r_roast = brain.ask("Why am I still single while watching couples on Instagram reels?").expect("roast failed");
        println!("Persona [Reels/Single] ({}): {}", brain.last_backend, r_roast);
        assert!(!r_roast.is_empty() && !r_roast.contains('*'));

        let r_weather = brain.ask("Good morning, should I wear a jacket today?").expect("greeting/weather failed");
        println!("Persona [Greeting/Jacket] ({}): {}", brain.last_backend, r_weather);
        assert!(!r_weather.is_empty() && !r_weather.contains('*'));

        for resp in [&r_beer, &r_roast, &r_weather] {
            let low = resp.to_ascii_lowercase();
            for banned in ["fuck", "motherfucker", "bitch", "asshole", "cunt", "pussy", "dick", "cock"] {
                assert!(!low.contains(banned), "Heavy/dirty cuss word '{}' leaked in reply: {}", banned, resp);
            }
        }
    }

    #[test]
    fn the_hint_repeated_back_is_not_a_request() {
        for t in [
            "Mimir, Alex, Home Assistant, Silent Fan, YouTube Music,", "Silent Fan, YouTube Music, door node battery",
            "Oh yeah. Springfield, Sam, Robin, Charlie, Jo, Kim.", "Select the first file. Scroll down. Resume playing on Spotify.",
        ] {
            assert!(is_hint_echo(t), "{}", t);
        }
        for t in [
            "Turn on the tube light.", "Turn off the tube light.", "Copy this file, paste it here.", "Set a timer for 10 minutes.",
            "Open File Explorer, open Downloads.", "turn on door light all day", "door light all day", "Turn off the Silent Fan.",
            "Is the door node battery low?", "Resume playing on Spotify.", "Call Sam.",
        ] {
            assert!(!is_hint_echo(t), "{}", t);
        }
    }

    #[test]
    fn a_song_can_not_shut_down_type_or_chat() {
        let mut b = MimirBrain::new("INVALID_CLOUD_KEY".into(), HaClient::new(String::new(), String::new()));
        for t in [
            "Good night.", "Hey Mimir, good night", "type I love you", "close this window", "delete it", "press enter",
            "why do cats sleep so much?", "open Spotify and then play the next song", "restart the PC",
        ] {
            b.maybe_not_for_me = true;
            assert_eq!(b.ask(t).unwrap(), "", "{}", t);
            assert_eq!(b.last_backend, brain::NOT_FOR_ME, "{}", t);
            assert!(!b.pending_goodnight && !b.maybe_not_for_me);
        }
        b.maybe_not_for_me = true;
        assert_eq!(b.ask("Stop.").unwrap(), "Pausing playback.");
        // the user's own voice right after it
        b.ask("Good night.").unwrap();
        assert!(b.pending_goodnight);
        b.pending_goodnight = false;
    }

    #[test]
    fn test_goodnight_local_and_custom_chimes_echo_guard() {
        // 1. Offline / zero-cloud local goodnight + Hey Mimid strip_wake_prefix
        assert_eq!(strip_wake_prefix("Hey Mimid, I said goodnight."), "I said goodnight.");
        assert!(detect_goodnight_intent("Good night."));
        assert!(detect_goodnight_intent("I said goodnight."));
        assert!(!detect_goodnight_intent("What does good night mean?"));

        let mut isolated = MimirBrain::new("INVALID_CLOUD_KEY".into(), HaClient::new(String::new(), String::new()));
        let g1 = isolated.ask("Good night.").expect("good night should run locally without Groq");
        assert_eq!(isolated.last_backend, "local-goodnight");
        assert!(isolated.pending_goodnight);
        assert!(!g1.is_empty());
        assert!(!g1.to_ascii_lowercase().contains("hp server"), "Must not mention HP server shutdown: {}", g1);

        isolated.pending_goodnight = false;
        let g2 = isolated.ask(&strip_wake_prefix("Hey Mimid, I said goodnight.")).expect("goodnight follow-up should run locally");
        assert_eq!(isolated.last_backend, "local-goodnight");
        assert!(isolated.pending_goodnight);
        assert!(!g2.is_empty());
        assert!(!g2.to_ascii_lowercase().contains("hp server"), "Must not mention HP server shutdown: {}", g2);

        // 2. Embedded 24kHz custom MP3 chimes match decoded detected.mp3 & done detection.mp3 (~0.661s = 15,872 samples)
        let wake_pcm = build_wake_detected_chime();
        let done_pcm = build_done_detection_chime();
        assert_eq!(wake_pcm.len(), 15872);
        assert_eq!(done_pcm.len(), 15872);

        // 3. Echo-guarded command capture ignores 0.66s chime bleed (<0.015 RMS in first 9 chunks)
        let (tx_bleed, rx_bleed) = std::sync::mpsc::sync_channel(64);
        let mut agc_bleed = SoftMicAgc::new();
        agc_bleed.baseline_raw_rms = 0.0003;
        std::thread::spawn(move || {
            for i in 0..38 {
                let amp = if i < 8 { 0.005f32 } else { 0.0002f32 };
                if tx_bleed.send(vec![amp; 1280]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
        });
        let bleed_rec = record_command_raw_guarded(&rx_bleed, &mut agc_bleed, 3, 3, None, 9);
        assert!(bleed_rec.is_none(), "Speaker chime bleed during echo guard must not trigger command capture");
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;

    #[test]
    fn who_may_ask_the_status_server() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        let get = "GET /status HTTP/1.1\r\nHost: 192.168.0.10:9877\r\nUser-Agent: curl/8";
        let set = "POST /timer HTTP/1.1\r\nHost: 127.0.0.1:9877\r\nContent-Length: 2";
        assert_eq!(http_caller(ip("192.168.0.20"), get), Caller::HomeNetwork);
        assert_eq!(http_caller(ip("127.0.0.1"), get), Caller::ThisPc);
        assert_eq!(http_caller(ip("127.0.0.1"), set), Caller::ThisPc);
        // no other device sets timers, nobody from outside gets anything
        assert_eq!(http_caller(ip("192.168.0.20"), set), Caller::Refused);
        assert_eq!(http_caller(ip("8.8.8.8"), get), Caller::Refused);
        // web pages in a browser on this PC
        for extra in ["Origin: https://evil.example", "origin: null", "Sec-Fetch-Site: cross-site"] {
            assert_eq!(http_caller(ip("127.0.0.1"), &format!("{}\r\n{}", set, extra)), Caller::Refused, "{}", extra);
        }
        assert_eq!(http_caller(ip("127.0.0.1"), "GET /status HTTP/1.1\r\nHost: evil.example:9877"), Caller::Refused);
    }

    #[test]
    fn other_devices_see_no_private_things() {
        let full = serde_json::json!({"online": true, "cpu_usage": 5, "timers": [{"label": "secret"}], "mic": "x", "nectar_link": {}, "state": "listening"});
        assert_eq!(status_for_home(&full), serde_json::json!({"online": true, "cpu_usage": 5}));
    }
}
