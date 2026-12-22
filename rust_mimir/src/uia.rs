//! Controls of the app in front through Windows UI Automation: "click Save", "open the File menu",
//! "go to the Inbox tab", "what can I click here?". Ported from opensky's elements.py (a press by name
//! takes about 80-150 ms there, against several seconds for a model step).
//!
//! Only the window in front is read, password fields never are, and a control whose name sends, deletes,
//! pays and the like is never pressed without a spoken "yes" first. If no control or more than one
//! matches, nothing is pressed.
//!
//! Every lookup runs on its own COM thread with a time limit, so an app that hangs cannot freeze Mimir.
//! `list_controls` is also groundwork for the screen agent: the numbered list of controls it will hand a
//! model, instead of pixel guesses.

use std::sync::mpsc;
use std::time::Duration;
use windows::core::VARIANT;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;

const LOOKUP_LIMIT: Duration = Duration::from_millis(3500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Control {
    pub name: String,
    pub kind: &'static str,
    /// left, top, right, bottom in screen pixels
    pub rect: (i32, i32, i32, i32),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Pressed { name: String, kind: &'static str },
    NotFound,
    Ambiguous(usize),
    /// Matches one control, but its name says it sends, deletes, pays...: ask first.
    NeedsConfirm { name: String, kind: &'static str },
    CannotPress(String),
    Failed(String),
}

const KINDS: &[(i32, &str)] = &[
    (50000, "button"),
    (50031, "button"), // split button
    (50002, "checkbox"),
    (50003, "dropdown"),
    (50004, "box"), // edit
    (50005, "link"),
    (50007, "item"), // list item
    (50011, "menu"), // menu item
    (50013, "option"), // radio button
    (50019, "tab"),
    (50024, "item"), // tree item
];

fn kind_name(ct: i32) -> &'static str {
    KINDS.iter().find(|(id, _)| *id == ct).map_or("control", |(_, n)| n)
}

/// Words that make a press need a spoken yes (opensky's review list).
const RISKY: &[&str] = &[
    "send", "delete", "remove", "pay", "buy", "purchase", "order", "checkout", "check out", "submit", "post",
    "publish", "transfer", "uninstall", "format", "erase", "discard", "sign out", "log out", "logout",
    "reply all", "empty trash", "empty recycle bin", "place order", "confirm", "accept", "install", "share",
];

pub fn is_risky(name: &str) -> bool {
    let n = format!(" {} ", normalize_name(name));
    RISKY.iter().any(|w| n.contains(&format!(" {} ", w)))
}

/// Lowercase words: "&Save..." -> "save", "Inbox (3)" -> "inbox 3".
pub fn normalize_name(s: &str) -> String {
    s.replace('&', "")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The words people add after a name: "the Save button", "the File menu".
const KIND_WORDS: &[(&str, &str)] = &[
    ("button", "button"),
    ("menu", "menu"),
    ("tab", "tab"),
    ("link", "link"),
    ("checkbox", "checkbox"),
    ("check box", "checkbox"),
    ("option", "option"),
    ("icon", ""),
    ("box", "box"),
    ("field", "box"),
];

/// "the save button" -> ("save", Some("button")).
pub fn split_target(spoken: &str) -> (String, Option<&'static str>) {
    let mut t = normalize_name(spoken);
    for lead in ["the ", "a ", "an ", "on the ", "on ", "my "] {
        if let Some(r) = t.strip_prefix(lead) {
            t = r.to_string();
        }
    }
    for (w, kind) in KIND_WORDS {
        if let Some(r) = t.strip_suffix(&format!(" {}", w)) {
            let kind = if kind.is_empty() { None } else { Some(*kind) };
            return (r.trim().to_string(), kind);
        }
    }
    (t, None)
}

/// Which controls answer to `target` (already normalised), best matches only.
pub fn match_controls<'a>(controls: &'a [Control], target: &str, kind: Option<&str>) -> Vec<&'a Control> {
    if target.is_empty() {
        return Vec::new();
    }
    // "click on Download" for "Downloads" (21 Dec): the same words, one or more
    let singular = |s: &str| {
        s.split(' ')
            .map(|w| if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") { &w[..w.len() - 1] } else { w })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let one = singular(target);
    let tiers: [&dyn Fn(&str) -> bool; 4] = [
        &|n: &str| n == target,
        &|n: &str| n.starts_with(&format!("{} ", target)) || n.ends_with(&format!(" {}", target)),
        &|n: &str| format!(" {} ", n).contains(&format!(" {} ", target)),
        &|n: &str| format!(" {} ", singular(n)).contains(&format!(" {} ", one)),
    ];
    for tier in tiers {
        let mut hits: Vec<&Control> = controls.iter().filter(|c| tier(&normalize_name(&c.name))).collect();
        if let Some(k) = kind {
            let typed: Vec<&Control> = hits.iter().copied().filter(|c| c.kind == k).collect();
            if !typed.is_empty() {
                hits = typed;
            }
        }
        // the same control is often exposed twice (a button and its text) at one spot
        hits.dedup_by(|a, b| normalize_name(&a.name) == normalize_name(&b.name) && a.rect == b.rect);
        // File Explorer shows "Downloads" in the navigation pane and again in Quick access: items with the
        // same name go to the same place, so the first is pressed (buttons with one name stay a question)
        if hits.len() > 1 {
            let first = normalize_name(&hits[0].name);
            if hits.iter().all(|c| c.kind == "item" && normalize_name(&c.name) == first) {
                hits.truncate(1);
            }
        }
        if !hits.is_empty() {
            return hits;
        }
    }
    Vec::new()
}

/// Runs `f` on a fresh COM thread; gives up after `LOOKUP_LIMIT`.
fn on_com_thread<T: Send + 'static>(f: impl FnOnce(&IUIAutomation) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // control positions in real screen pixels, like the screenshots and the pointer of the screen agent
        let _px = crate::screen::PhysicalPixels::new();
        let res = match CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
            Ok(a) => f(&a),
            Err(e) => Err(format!("UI Automation unavailable: {}", e)),
        };
        let _ = tx.send(res);
    });
    rx.recv_timeout(LOOKUP_LIMIT).unwrap_or_else(|_| Err("the app took too long to answer".into()))
}

/// The visible, enabled controls of window `hwnd` that can be pressed, with their elements.
unsafe fn find_all(auto: &IUIAutomation, hwnd: isize) -> Result<Vec<(Control, IUIAutomationElement)>, String> {
    let root = auto.ElementFromHandle(HWND(hwnd)).map_err(|e| format!("cannot read that window: {}", e))?;
    let mut cond: Option<IUIAutomationCondition> = None;
    for (id, _) in KINDS {
        let c = auto
            .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(*id))
            .map_err(|e| e.to_string())?;
        cond = Some(match cond {
            None => c,
            Some(prev) => auto.CreateOrCondition(&prev, &c).map_err(|e| e.to_string())?,
        });
    }
    let on_screen = auto
        .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))
        .map_err(|e| e.to_string())?;
    let cond = auto.CreateAndCondition(&cond.unwrap(), &on_screen).map_err(|e| e.to_string())?;
    let cache = auto.CreateCacheRequest().map_err(|e| e.to_string())?;
    for p in [
        UIA_NamePropertyId,
        UIA_ControlTypePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsPasswordPropertyId,
    ] {
        let _ = cache.AddProperty(p);
    }
    let arr = root
        .FindAllBuildCache(TreeScope_Descendants, &cond, &cache)
        .map_err(|e| format!("cannot list that window's controls: {}", e))?;
    let n = arr.Length().unwrap_or(0).min(3000);
    let mut out = Vec::new();
    for i in 0..n {
        let Ok(el) = arr.GetElement(i) else { continue };
        if el.CachedIsPassword().map_or(false, |b| b.as_bool()) || !el.CachedIsEnabled().map_or(true, |b| b.as_bool()) {
            continue;
        }
        let name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 120 {
            continue;
        }
        let r = el.CachedBoundingRectangle().unwrap_or_default();
        if r.right <= r.left || r.bottom <= r.top {
            continue;
        }
        let ct = el.CachedControlType().map(|t| t.0).unwrap_or(0);
        out.push((Control { name, kind: kind_name(ct), rect: (r.left, r.top, r.right, r.bottom) }, el));
    }
    Ok(out)
}

/// Whether the box that has the keyboard is a password box (the screen agent never types into one).
pub fn focused_is_password() -> bool {
    on_com_thread(|auto| unsafe {
        let el = auto.GetFocusedElement().map_err(|e| e.to_string())?;
        Ok(el.CurrentIsPassword().map_or(false, |b| b.as_bool()))
    })
    .unwrap_or(false)
}

/// The pressable controls in window `hwnd`, top to bottom, left to right.
pub fn list_controls(hwnd: isize) -> Result<Vec<Control>, String> {
    if hwnd == 0 {
        return Err("no window in front".into());
    }
    let mut v: Vec<Control> = on_com_thread(move |auto| unsafe {
        Ok(find_all(auto, hwnd)?.into_iter().map(|(c, _)| c).collect())
    })?;
    v.sort_by_key(|c| (c.rect.1 / 24, c.rect.0));
    v.dedup_by(|a, b| normalize_name(&a.name) == normalize_name(&b.name) && a.rect == b.rect);
    Ok(v)
}

unsafe fn press_element(el: &IUIAutomationElement, kind: &str) -> Result<(), String> {
    if kind == "menu" {
        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
            if p.Expand().is_ok() {
                return Ok(());
            }
        }
    }
    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
        if p.Invoke().is_ok() {
            return Ok(());
        }
    }
    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
        if p.Select().is_ok() {
            return Ok(());
        }
    }
    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
        if p.Toggle().is_ok() {
            return Ok(());
        }
    }
    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
        if p.Expand().is_ok() {
            return Ok(());
        }
    }
    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
        if p.DoDefaultAction().is_ok() {
            return Ok(());
        }
    }
    if kind == "box" && el.SetFocus().is_ok() {
        return Ok(());
    }
    Err("it doesn't take presses".into())
}

/// The groups, cells and buttons of a window in reading order, off the screen too: Spotify's search results.
pub fn outline(hwnd: isize) -> Result<Vec<Control>, String> {
    on_com_thread(move |auto| unsafe { Ok(outline_with(auto, hwnd)?.into_iter().map(|(c, _)| c).collect()) })
}

/// Presses the control of `outline` that `which` points at.
pub fn press_where(hwnd: isize, which: impl FnOnce(&[Control]) -> Option<usize> + Send + 'static) -> Result<(), String> {
    on_com_thread(move |auto| unsafe {
        let all = outline_with(auto, hwnd)?;
        let controls: Vec<Control> = all.iter().map(|(c, _)| c.clone()).collect();
        let i = which(&controls).ok_or("it is not there any more")?;
        press_element(&all[i].1, "button")
    })
}

unsafe fn outline_with(auto: &IUIAutomation, hwnd: isize) -> Result<Vec<(Control, IUIAutomationElement)>, String> {
    let e = |e: windows::core::Error| e.to_string();
    let root = auto.ElementFromHandle(HWND(hwnd)).map_err(e)?;
    let of = |id: UIA_CONTROLTYPE_ID| auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id.0));
    let cond = auto.CreateOrCondition(&of(UIA_GroupControlTypeId).map_err(e)?, &of(UIA_DataItemControlTypeId).map_err(e)?).map_err(e)?;
    let cond = auto.CreateOrCondition(&cond, &of(UIA_ButtonControlTypeId).map_err(e)?).map_err(e)?;
    let cache = auto.CreateCacheRequest().map_err(e)?;
    for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId] {
        let _ = cache.AddProperty(p);
    }
    let arr = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache).map_err(e)?;
    let mut out = Vec::new();
    for i in 0..arr.Length().unwrap_or(0).min(3000) {
        let Ok(el) = arr.GetElement(i) else { continue };
        let name = el.CachedName().map(|b| b.to_string()).unwrap_or_default().trim().to_string();
        if name.is_empty() {
            continue;
        }
        let r = el.CachedBoundingRectangle().unwrap_or_default();
        let id = el.CachedControlType().unwrap_or_default();
        let kind = if id == UIA_ButtonControlTypeId { "button" } else if id == UIA_GroupControlTypeId { "group" } else { "cell" };
        out.push((Control { name, kind, rect: (r.left, r.top, r.right, r.bottom) }, el));
    }
    Ok(out)
}

/// Presses the control called `spoken` ("save", "the File menu") in window `hwnd`.
/// A risky name ("Send", "Delete") comes back as `NeedsConfirm` unless `confirmed`.
pub fn press_by_name(hwnd: isize, spoken: &str, confirmed: bool) -> Outcome {
    if hwnd == 0 {
        return Outcome::Failed("no window in front".into());
    }
    let (target, kind) = split_target(spoken);
    if target.is_empty() {
        return Outcome::NotFound;
    }
    let res = on_com_thread(move |auto| unsafe {
        let all = find_all(auto, hwnd)?;
        let controls: Vec<Control> = all.iter().map(|(c, _)| c.clone()).collect();
        let hits = match_controls(&controls, &target, kind);
        match hits.len() {
            0 => return Ok(Outcome::NotFound),
            1 => {}
            n => return Ok(Outcome::Ambiguous(n)),
        }
        let hit = hits[0].clone();
        if !confirmed && is_risky(&hit.name) {
            return Ok(Outcome::NeedsConfirm { name: hit.name, kind: hit.kind });
        }
        let el = &all.iter().find(|(c, _)| *c == hit).unwrap().1;
        Ok(match press_element(el, hit.kind) {
            Ok(()) => Outcome::Pressed { name: hit.name, kind: hit.kind },
            Err(e) => Outcome::CannotPress(e),
        })
    });
    res.unwrap_or_else(Outcome::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, kind: &'static str, x: i32) -> Control {
        Control { name: name.into(), kind, rect: (x, 0, x + 20, 20) }
    }

    #[test]
    fn targets_drop_articles_and_kind_words() {
        assert_eq!(split_target("the Save button"), ("save".into(), Some("button")));
        assert_eq!(split_target("on the File menu"), ("file".into(), Some("menu")));
        assert_eq!(split_target("Inbox"), ("inbox".into(), None));
    }

    #[test]
    fn matching_prefers_exact_then_kind() {
        let cs = vec![c("&Save", "button", 0), c("Save as...", "menu", 30), c("File", "menu", 60), c("File", "tab", 90)];
        let hits = match_controls(&cs, "save", None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "&Save");
        assert_eq!(match_controls(&cs, "file", None).len(), 2);
        assert_eq!(match_controls(&cs, "file", Some("tab"))[0].kind, "tab");
        assert!(match_controls(&cs, "print", None).is_empty());
        let dup = vec![c("Inbox", "item", 0), c("Inbox", "item", 0)];
        assert_eq!(match_controls(&dup, "inbox", None).len(), 1);
        // "Click on Download." in File Explorer (21 Dec)
        let ex = vec![c("Downloads", "item", 0), c("Documents", "item", 30), c("Downloads", "item", 200)];
        let hits = match_controls(&ex, "download", None);
        assert_eq!((hits.len(), hits[0].rect.0), (1, 0));
        assert_eq!(match_controls(&ex, "documents", None)[0].name, "Documents");
        let two = vec![c("Delete", "button", 0), c("Delete", "button", 50)];
        assert_eq!(match_controls(&two, "delete", None).len(), 2);
        assert!(match_controls(&cs, "class", None).is_empty());
    }

    /// Read-only, on this PC: what "click on Download" would press in an open File Explorer window.
    /// Nothing is pressed. (cargo test --bin mimir uia::tests::live_explorer_names -- --ignored --nocapture)
    #[test]
    #[ignore]
    fn live_explorer_names() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, IsIconic, IsWindowVisible};
        let class: Vec<u16> = "CabinetWClass\0".encode_utf16().collect();
        // the first File Explorer window that is on screen (not minimised)
        let mut hwnd = 0isize;
        let mut h = std::ptr::null_mut();
        loop {
            h = unsafe { FindWindowExW(std::ptr::null_mut(), h, class.as_ptr(), std::ptr::null()) };
            if h.is_null() {
                break;
            }
            let (vis, min) = unsafe { (IsWindowVisible(h) != 0, IsIconic(h) != 0) };
            println!("File Explorer window {:?}: visible {} minimised {}", h, vis, min);
            if vis && !min && hwnd == 0 {
                hwnd = h as isize;
            }
        }
        if hwnd == 0 {
            println!("no File Explorer window on screen");
            return;
        }
        let controls = list_controls(hwnd).unwrap();
        let near: Vec<String> = controls
            .iter()
            .filter(|c| normalize_name(&c.name).contains("download"))
            .map(|c| format!("{} [{}] at {:?}", c.name, c.kind, c.rect))
            .collect();
        println!("{} controls; named like download: {:?}", controls.len(), near);
        let (target, kind) = split_target("on Download");
        let hits = match_controls(&controls, &target, kind);
        println!("\"click on Download\" -> {:?}", hits.iter().map(|c| format!("{} [{}] at {:?}", c.name, c.kind, c.rect)).collect::<Vec<_>>());
    }

    /// A real press through UI Automation, on a window this test makes for itself: nearly invisible
    /// (alpha 1), click-through, never activated, gone after about a second. Nothing of the user's is touched.
    /// (cargo test --release uia::tests::live_press_on_a_test_window -- --ignored)
    #[test]
    #[ignore]
    fn live_press_on_a_test_window() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;

        static PROBE: AtomicUsize = AtomicUsize::new(0);
        static SEND: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if m == WM_COMMAND && (w >> 16) & 0xffff == 0 {
                match w & 0xffff {
                    101 => {
                        PROBE.fetch_add(1, Ordering::SeqCst);
                    }
                    102 => {
                        SEND.fetch_add(1, Ordering::SeqCst);
                    }
                    _ => {}
                }
                return 0;
            }
            if m == WM_DESTROY {
                PostQuitMessage(0);
                return 0;
            }
            DefWindowProcW(h, m, w, l)
        }
        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let ui = std::thread::spawn(move || unsafe {
            let inst = GetModuleHandleW(std::ptr::null());
            let class = wide("MimirUiaProbe");
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(proc_);
            wc.hInstance = inst;
            wc.lpszClassName = class.as_ptr();
            RegisterClassW(&wc);
            let title = wide("Mimir UI Automation probe");
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                40,
                40,
                320,
                120,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                inst,
                std::ptr::null(),
            );
            SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
            let button = wide("BUTTON");
            for (id, name, x) in [(101usize, "Mimir Probe", 10), (102, "Send", 170)] {
                let n = wide(name);
                CreateWindowExW(
                    0,
                    button.as_ptr(),
                    n.as_ptr(),
                    WS_CHILD | WS_VISIBLE | (BS_PUSHBUTTON as u32),
                    x,
                    20,
                    140,
                    34,
                    hwnd,
                    id as _,
                    inst,
                    std::ptr::null(),
                );
            }
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            tx.send(hwnd as isize).unwrap();
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        let hwnd = rx.recv_timeout(Duration::from_secs(5)).expect("test window");
        let wait_for = |c: &AtomicUsize, n: usize| {
            let t = Instant::now();
            while c.load(Ordering::SeqCst) < n && t.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(10));
            }
            c.load(Ordering::SeqCst)
        };

        let names: Vec<String> = list_controls(hwnd).expect("list").into_iter().map(|c| c.name).collect();
        let r1 = press_by_name(hwnd, "the mimir probe button", false);
        let probe = wait_for(&PROBE, 1);
        let r2 = press_by_name(hwnd, "send", false);
        std::thread::sleep(Duration::from_millis(150));
        let send_before_yes = SEND.load(Ordering::SeqCst);
        let r3 = press_by_name(hwnd, "send", true);
        let send = wait_for(&SEND, 1);
        let r4 = press_by_name(hwnd, "print", false);
        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        let _ = ui.join();

        println!("controls: {:?}\n1 {:?} probe={}\n2 {:?} send={}\n3 {:?} send={}\n4 {:?}", names, r1, probe, r2, send_before_yes, r3, send, r4);
        assert!(names.iter().any(|n| n == "Mimir Probe") && names.iter().any(|n| n == "Send"), "{:?}", names);
        assert!(matches!(r1, Outcome::Pressed { .. }), "{:?}", r1);
        assert_eq!(probe, 1, "the probe button got the press");
        assert!(matches!(r2, Outcome::NeedsConfirm { .. }), "{:?}", r2);
        assert_eq!(send_before_yes, 0, "Send is not pressed before a yes");
        assert!(matches!(r3, Outcome::Pressed { .. }), "{:?}", r3);
        assert_eq!(send, 1, "Send got the press after the yes");
        assert!(matches!(r4, Outcome::NotFound), "{:?}", r4);
    }

    #[test]
    fn risky_names_need_a_yes() {
        assert!(is_risky("Send"));
        assert!(is_risky("Delete conversation"));
        assert!(is_risky("Place order"));
        assert!(!is_risky("Sender details"));
        assert!(!is_risky("Save"));
        assert!(!is_risky("Inbox"));
    }
}
