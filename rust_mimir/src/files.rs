//! File Explorer file commands: "copy these files", "copy this folder", "copy all of them", "cut them",
//! "paste it here", "move them here", "delete these". Mimir asks first, in the pill and not out loud
//! ("Copy “report.pdf” and 2 more?"), and acts only on a yes; a no, or no answer, leaves everything alone.
//! Files are also picked by voice, by name or by place: "select Tame Impala", "select the first file and
//! copy it", "delete the file called notes" (selecting asks nothing; the copy or delete after it does).
//!
//! The question names what will happen: the selection in the File Explorer tab in front (or on the
//! desktop), read through the Shell's window objects, or for a paste the files on the clipboard. The
//! keys (Ctrl+A, Ctrl+C, Ctrl+X, Ctrl+V, Delete) are pressed only if the same window is still in front
//! and its file list has the keyboard, so they never land in the address bar, the search box or the
//! folder tree. Delete sends files to the Recycle Bin, as the Delete key does.

use crate::keys::{Act, Combo, CTRL, DELETE};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR, VARIANT};
use windows::Win32::Foundation::{E_FAIL, HANDLE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IDispatch, IServiceProvider, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::{
    IFolderView2, IShellBrowser, IShellFolderViewDual, IShellItem, IShellView, IShellWindows, IWebBrowserApp,
    ShellWindows, SID_STopLevelBrowser, SIGDN_NORMALDISPLAY, SVGIO_ALLVIEW, SVGIO_BACKGROUND, SVSI_DESELECTOTHERS,
    SVSI_ENSUREVISIBLE, SVSI_FOCUSED, SVSI_SELECT, SVUIA_ACTIVATE_FOCUS, SWC_DESKTOP, SWFO_NEEDDISPATCH,
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Screenshots,
    FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetGUIThreadInfo, GetWindowThreadProcessId, IsWindowVisible, GUITHREADINFO,
};

/// How long a question waits for its yes.
pub const ANSWER_WINDOW: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Copy,
    Cut,
    Paste,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub op: Op,
    /// "all", "everything": the whole folder unless several files are already selected
    pub all: bool,
}

/// A question asked and waiting for its answer.
#[derive(Clone, Debug)]
pub struct Pending {
    pub op: Op,
    pub hwnd: isize,
    pub select_all: bool,
    pub count: usize,
    /// What the question named ("“a.pdf” and 2 more"), for the label after the yes
    pub what: String,
    pub at: Instant,
}

/// Which items a place in the list counts ("the first file" skips folders).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Any,
    File,
    Folder,
}

/// "select the first file", "select Tame Impala and copy it", "delete the file called notes", "copy the last one".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// 1 = the first, 2 = the second, -1 = the last
    pub nth: Option<i32>,
    pub kind: Kind,
    /// The name as heard, in words ("team impala")
    pub name: Vec<String>,
    /// The question that follows the selection ("... and copy it")
    pub then: Option<Op>,
    /// Surely about a file ("the first file", "the file called ..."): a miss is answered, not passed on
    pub explicit: bool,
}

fn ordinal(w: &str) -> Option<i32> {
    Some(match w {
        "first" | "1st" | "top" => 1,
        "second" | "2nd" => 2,
        "third" | "3rd" => 3,
        "fourth" | "4th" => 4,
        "fifth" | "5th" => 5,
        "last" | "bottom" => -1,
        _ => return None,
    })
}

/// A pick, if the sentence is one. Pure: nothing is selected.
pub fn parse_pick(text: &str) -> Option<Pick> {
    let s = crate::keys::normalize(&crate::speech::fix_command_verbs(text));
    // "... and copy it", "... then delete it"
    let (head, then) = match [" and then ", " then ", " and "].iter().find_map(|sep| s.split_once(sep)) {
        Some((h, t)) => (h.to_string(), Some(parse(t)?.op).filter(|op| *op != Op::Paste)),
        None => (s.clone(), None),
    };
    let (verb, rest) = head.split_once(' ')?;
    let op = match verb {
        "select" | "pick" | "choose" | "highlight" | "mark" => None,
        "copy" => Some(Op::Copy),
        "cut" => Some(Op::Cut),
        "delete" | "remove" | "trash" => Some(Op::Delete),
        _ => return None,
    };
    if op.is_some() && then.is_some() {
        return None; // "copy X and delete it" is two things
    }
    let mut pick = Pick { nth: None, kind: Kind::Any, name: Vec::new(), then: op.or(then), explicit: false };
    for w in rest.split_whitespace() {
        if pick.name.is_empty() {
            if let Some(n) = ordinal(w).filter(|_| pick.nth.is_none()) {
                pick.nth = Some(n);
                pick.explicit = true;
                continue;
            }
            match w {
                "file" | "song" | "track" | "photo" | "picture" | "image" | "video" | "document" | "pdf" => {
                    pick.kind = Kind::File;
                    pick.explicit = true;
                    continue;
                }
                "folder" | "directory" => {
                    pick.kind = Kind::Folder;
                    pick.explicit = true;
                    continue;
                }
                "called" | "named" => {
                    pick.explicit = true;
                    continue;
                }
                "the" | "a" | "one" | "item" | "on" | "this" | "that" | "my" => continue,
                _ => {}
            }
        }
        pick.name.push(w.to_string());
    }
    const NOT_A_NAME: &[&str] = &[
        "all", "everything", "it", "them", "these", "those", "text", "files", "folders", "items", "here", "of",
    ];
    if pick.nth.is_none() && (pick.name.is_empty() || pick.name.iter().all(|w| NOT_A_NAME.contains(&w.as_str()))) {
        return None; // "copy it", "select all": not a pick
    }
    Some(pick)
}

fn name_tokens(name: &str) -> Vec<String> {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// One heard word against one word of a name: "impala" = "impala", "team" ~ "tame", "imp" ~ "impala".
fn word_match(heard: &str, tok: &str) -> f32 {
    if heard == tok {
        return 1.0;
    }
    let sorted = |w: &str| {
        let mut c: Vec<char> = w.chars().collect();
        c.sort_unstable();
        c
    };
    let near = crate::speech::edit_distance(heard, tok);
    if heard.len() >= 4 && (near <= 1 || sorted(heard) == sorted(tok)) {
        return 0.8;
    }
    if heard.len() >= 3 && tok.starts_with(heard) {
        return 0.8;
    }
    if heard.len() >= 6 && near <= 2 {
        return 0.6;
    }
    0.0
}

/// How well the heard words fit a name, 0 to 1, and whether one of them was word for word.
fn name_score(heard: &[String], name: &str) -> (f32, bool) {
    const SKIP: &[&str] = &["the", "a", "an", "my", "file", "song", "called", "named", "one", "please", "now", "here", "by", "of"];
    let heard: Vec<&str> = heard.iter().map(String::as_str).filter(|w| !SKIP.contains(w)).collect();
    if heard.is_empty() {
        return (0.0, false);
    }
    let toks = name_tokens(name);
    let best: Vec<f32> = heard.iter().map(|h| toks.iter().map(|t| word_match(h, t)).fold(0.0, f32::max)).collect();
    (best.iter().sum::<f32>() / heard.len() as f32, best.iter().any(|b| *b >= 1.0))
}

/// The question for a picked item ("Copy “Tame Impala - Loser.opus”?").
pub fn question_for(op: Op, hwnd: isize, name: &str) -> (String, Pending) {
    let what = quote(name);
    let q = match op {
        Op::Copy => format!("Copy {}?", what),
        Op::Cut => format!("Cut {} to move?", what),
        Op::Delete | Op::Paste => format!("Move {} to the Recycle Bin?", what),
    };
    let op = if op == Op::Paste { Op::Delete } else { op };
    (q, Pending { op, hwnd, select_all: false, count: 1, what, at: Instant::now() })
}

/// Selects the picked item in the window in front, and gives the list the keyboard. Returns its name.
pub fn pick(hwnd: isize, p: &Pick) -> Result<String, String> {
    if cfg!(test) {
        return Err("no File Explorer in tests".into());
    }
    let p = p.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = tx.send(pick_on_com(hwnd, &p));
    });
    rx.recv_timeout(Duration::from_millis(3500))
        .unwrap_or_else(|_| Err("File Explorer took too long to answer, lad.".into()))
}

struct Entry {
    index: i32,
    name: String,
    folder: bool,
}

unsafe fn pick_on_com(hwnd: isize, p: &Pick) -> Result<String, String> {
    let err = |e: windows::core::Error| e.message().to_string();
    let view = shell_view(hwnd).map_err(err)?;
    let fv: IFolderView2 = view.cast().map_err(err)?;
    let count = fv.ItemCount(SVGIO_ALLVIEW).map_err(err)?.clamp(0, 3000);
    let entry = |i: i32| -> Option<Entry> {
        let item: IShellItem = fv.GetItem(i).ok()?;
        let pw = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let name = pw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pw.0 as *const _));
        // a zip file is a folder to the Shell too; only a folder has no file stream
        let attrs = item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM).map(|a| a.0).unwrap_or(0);
        Some(Entry { index: i, name, folder: attrs & SFGAO_FOLDER.0 != 0 && attrs & SFGAO_STREAM.0 == 0 })
    };
    let fits = |e: &Entry| match p.kind {
        Kind::Any => true,
        Kind::File => !e.folder,
        Kind::Folder => e.folder,
    };
    let mut chosen = None;
    if !p.name.is_empty() {
        let mut best: Option<(f32, bool, Entry)> = None;
        for i in 0..count {
            let Some(e) = entry(i) else { continue };
            let (score, exact) = name_score(&p.name, &e.name);
            if best.as_ref().map_or(true, |(b, _, _)| score > *b) {
                best = Some((score, exact, e));
            }
        }
        chosen = best.filter(|(score, exact, _)| *score >= 0.75 || (*score >= 0.5 && *exact)).map(|(_, _, e)| e);
    }
    if chosen.is_none() {
        if let Some(n) = p.nth {
            let order: Box<dyn Iterator<Item = i32>> = if n > 0 { Box::new(0..count) } else { Box::new((0..count).rev()) };
            chosen = order.filter_map(|i| entry(i)).filter(|e| fits(e)).nth((n.unsigned_abs() as usize).saturating_sub(1));
        }
    }
    let Some(e) = chosen else {
        return Err(if !p.name.is_empty() {
            format!("I can't see anything called “{}” here, lad.", p.name.join(" "))
        } else {
            let what = match p.kind {
                Kind::File => "file",
                Kind::Folder => "folder",
                Kind::Any => "item",
            };
            format!("There's no such {} here, lad.", what)
        });
    };
    let flags = (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32;
    fv.SelectItem(e.index, flags).map_err(err)?;
    // the file list takes the keyboard, so the copy or delete keys after this land on the selection
    let _ = view.UIActivate(SVUIA_ACTIVATE_FOCUS.0 as u32);
    Ok(e.name)
}

/// The view of the File Explorer tab in front, or of the desktop.
unsafe fn shell_view(hwnd: isize) -> windows::core::Result<IShellView> {
    if is_desktop(hwnd) {
        let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
        let mut h = 0i32;
        let disp = shell.FindWindowSW(&VARIANT::from(0i32), &VARIANT::default(), SWC_DESKTOP, &mut h, SWFO_NEEDDISPATCH)?;
        let browser: IShellBrowser = disp.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
        return browser.QueryActiveShellView();
    }
    front_tab(hwnd)?.1.QueryActiveShellView()
}

/// The tab in front in File Explorer window `hwnd` (Windows 11 has tabs): its browser and its Shell browser.
unsafe fn front_tab(hwnd: isize) -> windows::core::Result<(IWebBrowserApp, IShellBrowser)> {
    let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
    let tab = active_tab(hwnd);
    let mut fallback = None;
    for i in 0..shell.Count()? {
        let Ok(app) = shell.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowserApp>()) else {
            continue;
        };
        if !app.HWND().is_ok_and(|h| h.0 == hwnd) {
            continue;
        }
        let Ok(browser) = app.cast::<IServiceProvider>().and_then(|sp| sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser))
        else {
            continue;
        };
        let this_tab = browser.GetWindow().map(|w| w.0).ok();
        if tab.is_none() || this_tab == tab {
            return Ok((app, browser));
        }
        fallback.get_or_insert((app, browser));
    }
    fallback.ok_or_else(|| E_FAIL.into())
}

/// File Explorer or the desktop is in front: copy, paste and delete mean files there.
pub fn is_file_window(hwnd: isize) -> bool {
    hwnd != 0 && matches!(crate::keys::class_name(hwnd).as_str(), "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW")
}

fn is_desktop(hwnd: isize) -> bool {
    matches!(crate::keys::class_name(hwnd).as_str(), "Progman" | "WorkerW")
}

/// A File Explorer window (not the desktop) is in front.
pub fn is_explorer(hwnd: isize) -> bool {
    hwnd != 0 && matches!(crate::keys::class_name(hwnd).as_str(), "CabinetWClass" | "ExploreWClass")
}

/// A place File Explorer shows: a drive, or one of the user's own folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    Drive(char),
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
    Desktop,
    ThisPc,
    RecycleBin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub at: At,
    /// "open", "go to", "show": a new File Explorer window when none is in front. A "click on Downloads"
    /// only means the folder while File Explorer is in front; anywhere else it is a button in that app.
    pub opens_window: bool,
}

impl At {
    pub fn label(self) -> String {
        match self {
            At::Drive(c) => format!("the {} drive", c),
            At::Downloads => "Downloads".into(),
            At::Documents => "Documents".into(),
            At::Pictures => "Pictures".into(),
            At::Music => "Music".into(),
            At::Videos => "Videos".into(),
            At::Desktop => "the Desktop folder".into(),
            At::ThisPc => "This PC".into(),
            At::RecycleBin => "the Recycle Bin".into(),
        }
    }

    /// What File Explorer is pointed at: a path, or a Shell name for the places that are not on a disk.
    fn target(self) -> Result<String, String> {
        match self {
            At::Drive(c) => Ok(format!("{}:\\", c)),
            At::Downloads => known(&FOLDERID_Downloads),
            At::Documents => known(&FOLDERID_Documents),
            At::Pictures => known(&FOLDERID_Pictures),
            At::Music => known(&FOLDERID_Music),
            At::Videos => known(&FOLDERID_Videos),
            At::Desktop => known(&FOLDERID_Desktop),
            At::ThisPc => Ok("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into()),
            At::RecycleBin => Ok("::{645FF040-5081-101B-9F08-00AA002F954E}".into()),
        }
    }
}

fn known(id: &windows::core::GUID) -> Result<String, String> {
    unsafe {
        let pw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE::default()).map_err(|e| e.message().to_string())?;
        let path = pw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pw.0 as *const _));
        Ok(path)
    }
}

/// Where Windows saves what Win+Print Screen takes; an error before the first one.
pub fn screenshots_folder() -> Result<String, String> {
    known(&FOLDERID_Screenshots)
}

const PLACE_OPEN: &[&str] = &[
    "open up ", "open ", "go to ", "goto ", "go into ", "show me ", "show ", "take me to ", "switch to ",
    "navigate to ", "jump to ", "browse to ", "browse through ", "browse ", "head to ", "bring up ",
];
const PLACE_CLICK: &[&str] = &["double click on ", "double click ", "click on ", "click ", "tap on "];

/// "Open local disk E", "go to the D drive", "open my downloads", and with File Explorer in front
/// "click on Downloads": a place to show. Words that can mean an app ("open music") are left alone.
pub fn parse_place(text: &str) -> Option<Place> {
    parse_place_with(text, false)
}

/// `parse_place`, and with File Explorer in front (`explorer`) also "open E" and "open music": there they
/// can only mean the drive and the folder (21 Dec: "Now click on local desk E", "Open Downloads then", "I
/// said open downloads from File Explorer" were all missed after "open File Explorer").
pub fn parse_place_with(text: &str, explorer: bool) -> Option<Place> {
    let s = crate::keys::normalize(text);
    let (rest, opens_window) = PLACE_OPEN
        .iter()
        .find_map(|v| s.strip_prefix(v).map(|r| (r, true)))
        .or_else(|| PLACE_CLICK.iter().find_map(|v| s.strip_prefix(v).map(|r| (r, false))))?;
    let words = place_words(rest);
    let at = drive_words(&words)
        .or_else(|| folder_words(&words, opens_window && !explorer))
        .or_else(|| match words[..] {
            // a letter alone: "open E", "go to D" ("a" and "I" are English first)
            [x] if explorer => drive_letter(x).filter(|c| !matches!(c, 'A' | 'I')).map(At::Drive),
            _ => None,
        })?;
    Some(Place { at, opens_window })
}

/// The words after the verb, without "in File Explorer", "from the file explorer", "the", "my".
fn place_words(rest: &str) -> Vec<&str> {
    let mut words: Vec<&str> = rest.split(' ').filter(|w| !w.is_empty()).collect();
    loop {
        let n = words.len();
        for tail in [&["in", "here"][..], &["in", "there"], &["over", "here"], &["here"], &["there"], &["for", "me"], &["please"], &["then"]] {
            if words.len() > tail.len() && words.ends_with(tail) {
                words.truncate(words.len() - tail.len());
            }
        }
        // "... in/from/on/using (the/my) (file) explorer"
        if let Some(i) = words.iter().rposition(|w| *w == "explorer") {
            if i + 1 == words.len() && i >= 1 {
                let mut j = i;
                if words[j - 1] == "file" || words[j - 1] == "files" {
                    j -= 1;
                }
                while j >= 1 && matches!(words[j - 1], "the" | "my" | "this") {
                    j -= 1;
                }
                if j >= 1 && matches!(words[j - 1], "in" | "from" | "on" | "using" | "with" | "inside" | "via") {
                    words.truncate(j - 1);
                }
            }
        }
        if words.len() == n {
            break;
        }
    }
    while matches!(words.first(), Some(&"the") | Some(&"my") | Some(&"up")) {
        words.remove(0);
    }
    words
}

fn drive_letter(w: &str) -> Option<char> {
    let mut cs = w.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

fn is_disk_word(w: &str) -> bool {
    matches!(w, "disk" | "disc" | "drive" | "partition" | "volume")
}

/// "disk" as speech-to-text writes it after "local": "local desk E" (21 Dec, local Whisper)
fn is_local_disk_word(w: &str) -> bool {
    is_disk_word(w) || matches!(w, "desk" | "disks" | "discs" | "desc" | "dusk" | "dist" | "this")
}

/// "local disk E", "local disc E drive", "drive E", "E drive", "E colon"
fn drive_words(w: &[&str]) -> Option<At> {
    let letter = match w {
        ["local", d, x] | ["local", d, x, "drive"] if is_local_disk_word(d) => drive_letter(x),
        [d, x] if is_disk_word(d) => drive_letter(x),
        [x, "colon", d] if is_disk_word(d) => drive_letter(x),
        // "a drive" and "I drive" are English before they are drives
        [x, d] if is_disk_word(d) || *d == "colon" => drive_letter(x).filter(|c| !matches!(c, 'A' | 'I')),
        _ => None,
    };
    letter.map(At::Drive)
}

fn folder_words(w: &[&str], opens_window: bool) -> Option<At> {
    let (w, said_folder) = match w {
        [head @ .., "folder" | "folders" | "directory"] => (head, true),
        _ => (w, false),
    };
    let at = match w {
        ["downloads"] | ["download"] => At::Downloads,
        ["documents"] | ["document"] => At::Documents,
        ["pictures"] | ["picture"] => At::Pictures,
        ["this", "pc"] | ["pc"] | ["this", "computer"] | ["computer"] => At::ThisPc,
        ["recycle", "bin"] | ["recycling", "bin"] => At::RecycleBin,
        ["music"] => At::Music,
        ["videos"] | ["video"] => At::Videos,
        ["desktop"] => At::Desktop,
        _ => return None,
    };
    // "open music" may be an app and "show desktop" is a key; "the music folder" is not
    if opens_window && !said_folder && matches!(at, At::Music | At::Videos | At::Desktop) {
        return None;
    }
    Some(at)
}

/// Shows the place in the File Explorer window `explorer` (0: none in front), as a click in its side
/// panel would; with no File Explorer in front, or if it will not move, in a new window.
pub fn open_place(at: At, explorer: isize) -> Result<(), String> {
    if let At::Drive(c) = at {
        if !cfg!(test) && !std::path::Path::new(&format!("{}:\\", c)).exists() {
            return Err(format!("There's no {} drive on this PC, lad.", c));
        }
    }
    let target = at.target()?;
    if cfg!(test) {
        return Ok(());
    }
    if explorer != 0 && navigate(explorer, &target).is_ok() {
        return Ok(());
    }
    crate::pc::open_in_explorer(&target)
}

/// The folder the File Explorer tab in front shows, if it is a folder on a drive (not This PC or Home).
pub fn current_folder(hwnd: isize) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let url = front_tab(hwnd).and_then(|(app, _)| app.LocationURL()).map(|b| b.to_string()).ok();
        let _ = tx.send(url);
    });
    let url = rx.recv_timeout(Duration::from_millis(2500)).ok().flatten()?;
    let path = crate::pc::local_path(&url)?;
    std::path::Path::new(&path).is_dir().then_some(path)
}

const ITEM_VERBS: &[(&str, bool)] = &[
    ("double click on ", true), ("double click ", true), ("open up ", true), ("open ", true), ("go into ", true),
    ("go to ", true), ("enter ", true), ("browse ", true), ("click on ", false), ("click ", false), ("tap on ", false),
];

/// "open Projects", "go into the Mimir folder", "open the notes file" with File Explorer in front.
#[derive(Debug, PartialEq, Eq)]
pub struct ItemAsk {
    pub name: String,
    /// The verb opens; a plain click on a file only selects it.
    pub opens: bool,
    pub folder_said: bool,
    pub file_said: bool,
}

/// With File Explorer in front, "open Projects", "go into the Mimir folder", "double click notes".
pub fn parse_open_item(text: &str) -> Option<ItemAsk> {
    let s = crate::keys::normalize(text);
    let (rest, opens) = ITEM_VERBS.iter().find_map(|(v, o)| s.strip_prefix(v).map(|r| (r, *o)))?;
    let mut w = place_words(rest);
    while matches!(w.first(), Some(&"that") | Some(&"this") | Some(&"a")) {
        w.remove(0);
    }
    let folder_said = matches!(w.last(), Some(&"folder") | Some(&"directory"));
    let file_said = matches!(w.last(), Some(&"file"));
    if folder_said || file_said {
        w.pop();
    }
    if w.is_empty() || w.len() > 6 || matches!(w[..], ["it"] | ["them"] | ["these"] | ["those"] | ["one"]) {
        return None;
    }
    Some(ItemAsk { name: w.join(" "), opens, folder_said, file_said })
}

/// Programs and scripts are never started by a name match: that is the screen agent's job, with a yes.
pub(crate) fn runs_code(name: &str) -> bool {
    // Windows leaves out dots and spaces at the end of a name
    let low = name.trim_end_matches(['.', ' ', '"']).to_ascii_lowercase();
    [".exe", ".msi", ".bat", ".cmd", ".ps1", ".vbs", ".reg", ".scr", ".com", ".lnk", ".js", ".jar", ".appx", ".msix", ".hta", ".wsf", ".vbe", ".jse", ".pif",
     ".cpl", ".msc", ".url", ".psm1"]
        .iter()
        .any(|e| low.ends_with(e))
}

/// The one entry of `entries` (name, is a folder) that `spoken` names: its whole name; for a file the name
/// before the extension when "file" was said ("open the notes file"); for a folder its start when "folder"
/// was said ("projects" for "Projects 2026"). None when nothing or more than one fits: "open spotify" with
/// a Spotify.png in the folder still opens the app.
fn pick_entry<'a>(entries: &'a [(String, bool)], spoken: &str, folder_said: bool, file_said: bool) -> Option<&'a (String, bool)> {
    let norm = crate::uia::normalize_name;
    let singular = |s: &str| {
        s.split(' ')
            .map(|w| if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") { &w[..w.len() - 1] } else { w })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let target = norm(spoken);
    if target.is_empty() {
        return None;
    }
    let stem = |n: &str| -> String {
        match n.rsplit_once('.') {
            Some((s, ext)) if !s.is_empty() && ext.len() <= 5 => norm(s),
            _ => norm(n),
        }
    };
    let tiers: [&dyn Fn(&(String, bool)) -> bool; 3] = [
        &|(n, _)| norm(n) == target || singular(&norm(n)) == singular(&target),
        &|(n, d)| !d && file_said && (stem(n) == target || singular(&stem(n)) == singular(&target)),
        &|(n, d)| *d && folder_said && format!("{} ", norm(n)).starts_with(&format!("{} ", target)),
    ];
    for tier in tiers {
        let hits: Vec<&(String, bool)> = entries.iter().filter(|e| tier(e)).collect();
        match hits.len() {
            0 => continue,
            1 => return Some(hits[0]),
            _ => return None,
        }
    }
    None
}

/// File Explorer `hwnd` in front: opens the folder or file called `spoken` in the folder it shows. A folder
/// opens in the same window. None when the name is not there (or is a program): the caller moves on.
pub fn open_item(hwnd: isize, ask: &ItemAsk) -> Option<Result<String, String>> {
    let folder = current_folder(hwnd)?;
    let entries: Vec<(String, bool)> = std::fs::read_dir(&folder)
        .ok()?
        .filter_map(|e| e.ok())
        .take(5000)
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?.is_dir())))
        .collect();
    let picked = pick_entry(&entries, &ask.name, ask.folder_said, ask.file_said).cloned().or_else(|| {
        // "Open Jelly, then. In here." is the Jellyfin folder in this window, unless an app is called that
        let folders: Vec<String> = entries.iter().filter(|(_, dir)| *dir).map(|(n, _)| n.clone()).collect();
        let near = closest_folder(&folders, &ask.name).filter(|_| !ask.file_said)?.clone();
        (ask.folder_said || !crate::pc::knows_app(&ask.name)).then_some((near, true))
    });
    let (name, is_dir) = &picked?;
    let path = std::path::Path::new(&folder).join(name).to_string_lossy().into_owned();
    if *is_dir {
        return Some(navigate(hwnd, &path).map(|_| format!("Opened {}", name)));
    }
    if !ask.opens || runs_code(name) {
        return None;
    }
    Some(crate::pc::open_in_explorer(&path).map(|_| format!("Opened {}", name)))
}

/// The one of `names` that `heard` can stand for: "jelly" for "Jellyfin", "musik" for "Music". None when several fit.
fn closest_folder<'a>(names: &'a [String], heard: &str) -> Option<&'a String> {
    let norm = crate::uia::normalize_name;
    let h = norm(heard);
    if h.len() < 4 {
        return None;
    }
    let near = if h.len() >= 7 { 2 } else { 1 };
    let tiers: [&dyn Fn(&str) -> bool; 3] = [
        &|n| n.replace(' ', "") == h.replace(' ', ""),
        &|n| n.starts_with(&h),
        &|n| crate::speech::edit_distance(n, &h) <= near,
    ];
    for tier in tiers {
        let hits: Vec<&String> = names.iter().filter(|n| tier(&norm(n))).collect();
        match hits.len() {
            0 => continue,
            1 => return Some(hits[0]),
            _ => return None,
        }
    }
    None
}

/// `path` does not exist: the folder beside it that was meant (22 Dec: "E:\\Jelly" for E:\\Jellyfin).
fn meant_folder(path: &str) -> Option<String> {
    let p = std::path::Path::new(path);
    let (parent, last) = (p.parent()?, p.file_name()?.to_string_lossy().into_owned());
    let names: Vec<String> = std::fs::read_dir(parent)
        .ok()?
        .filter_map(|e| e.ok())
        .take(5000)
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    closest_folder(&names, &last).map(|n| parent.join(n).to_string_lossy().into_owned())
}

/// A goal for the screen agent that is only a folder to open: "Open the Jellyfin folder on drive E in File Explorer"
/// is ("jellyfin", Some('e')). Mimir opens it itself, without looking at the screen eight times.
pub fn folder_goal(goal: &str) -> Option<(String, Option<char>)> {
    let s = crate::keys::normalize(goal);
    let rest = s.strip_prefix("open ")?;
    let (name, place) = rest.split_once(" folder").map(|(n, p)| (n.trim(), p.trim()))?;
    let name = name.strip_prefix("the ").or_else(|| name.strip_prefix("my ")).unwrap_or(name);
    let n: Vec<&str> = name.split(' ').collect();
    if name.is_empty() || n.len() > 5 || n.iter().any(|w| ["and", "then", "in", "on", "first", "second", "third", "last", "this", "that"].contains(w)) {
        return None;
    }
    let mut drive = None;
    for w in place.split(' ').filter(|w| !w.is_empty()) {
        if w.len() == 1 && w.as_bytes()[0].is_ascii_alphabetic() {
            if drive.replace(w.chars().next()?).is_some() {
                return None;
            }
        } else if !["in", "on", "from", "the", "drive", "disk", "local", "file", "explorer", "of", "my", "pc"].contains(&w) {
            return None;
        }
    }
    Some((name.to_string(), drive))
}

/// Opens the folder of a `folder_goal`: on its drive, or in the folder File Explorer shows. None: not that simple.
pub fn open_goal(goal: &str) -> Option<String> {
    let (name, drive) = folder_goal(goal)?;
    let (fg, _) = crate::screen::foreground();
    let base = match drive {
        Some(d) => format!("{}:", d.to_ascii_uppercase()),
        None if is_explorer(fg) => current_folder(fg)?,
        None => return None,
    };
    open_folder_spec(&format!("{}\\{}", base.trim_end_matches('\\'), name)).ok()
}

/// "Opened Jellyfin": the last part of a path, for a spoken reply.
fn opened(path: &str) -> String {
    let p = path.trim_end_matches('\\');
    format!("Opened {}", p.rsplit('\\').next().unwrap_or(p))
}

/// The chat model's pc_control open_folder: "E", "E:", "Downloads", "the music folder", "C:\\Users".
pub fn open_folder_spec(spec: &str) -> Result<String, String> {
    let (fg, _) = crate::screen::foreground();
    let explorer = if is_explorer(fg) { fg } else { 0 };
    let t = spec.trim().trim_end_matches(['\\', '/']);
    if let Some(place) = parse_place_with(&format!("open {}", t), true) {
        open_place(place.at, explorer)?;
        return Ok(format!("Opened {}", place.at.label()));
    }
    let mut path = crate::pc::local_path(&format!("{}\\", t)).or_else(|| crate::pc::local_path(t));
    if path.is_none() && explorer != 0 && !t.is_empty() && !t.contains(['\\', '/', ':']) {
        // only a name: a folder in the one File Explorer shows
        path = current_folder(explorer).map(|f| format!("{}\\{}", f.trim_end_matches('\\'), t));
    }
    if let Some(p) = path.as_deref().filter(|p| !std::path::Path::new(p).is_dir()) {
        path = meant_folder(p.trim_end_matches('\\'));
    }
    match path {
        Some(p) if std::path::Path::new(&p).is_dir() => {
            if explorer == 0 || navigate(explorer, &p).is_err() {
                crate::pc::open_in_explorer(&p)?;
            }
            Ok(opened(&p))
        }
        _ => Err(format!("There's no folder called {} that I can find, lad.", t)),
    }
}

/// Points the File Explorer tab in front at `target`, on its own COM thread with a time limit. A File
/// Explorer too busy to answer in time still goes there, so that counts as done (no second window).
pub fn navigate(hwnd: isize, target: &str) -> Result<(), String> {
    let target = target.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // File Explorer is another process: its four optional inputs must be real (empty) values
        let none = VARIANT::default();
        let n = Some(&none as *const VARIANT);
        let res = front_tab(hwnd)
            .and_then(|(app, _)| app.Navigate(&BSTR::from(target.as_str()), n, n, n, n))
            .map_err(|e| e.message().to_string());
        let _ = tx.send(res);
    });
    rx.recv_timeout(Duration::from_millis(3500)).unwrap_or(Ok(()))
}

/// A file command, if the whole sentence is one: "copy all these files", "paste them here", "delete it".
pub fn parse(text: &str) -> Option<Request> {
    let s = crate::keys::normalize(text);
    let (verb, rest) = s.split_once(' ').unwrap_or((s.as_str(), ""));
    const OK: &[&str] = &[
        "all", "these", "this", "that", "those", "them", "it", "the", "files", "file", "folders", "folder", "items",
        "item", "selected", "selection", "everything", "here", "there", "in", "into", "to", "over", "of", "stuff",
        "things", "both", "and", "one", "ones", "photos", "pictures", "videos", "documents", "for", "me", "too",
        "also", "now", "right", "inside",
    ];
    let words: Vec<&str> = rest.split_whitespace().collect();
    if !words.iter().all(|w| OK.contains(w)) {
        return None;
    }
    let here = words.iter().any(|w| matches!(*w, "here" | "there" | "inside" | "into"));
    let op = match verb {
        "copy" => Op::Copy,
        "cut" => Op::Cut,
        "move" if here => Op::Paste, // "move them here": the cut files come here
        "move" => Op::Cut,
        "paste" | "drop" => Op::Paste,
        "delete" | "remove" | "trash" | "bin" => Op::Delete,
        _ => return None,
    };
    let all = words.iter().any(|w| matches!(*w, "all" | "everything"));
    Some(Request { op, all })
}

/// A yes to the question about `op`: "yes", "okay", or the command again ("copy them", "paste it").
pub fn is_yes(op: Op, text: &str) -> bool {
    if crate::desk::says_no(text) {
        return false;
    }
    let verb = crate::keys::normalize(&crate::speech::fix_command_verbs(text)).split_whitespace().next().unwrap_or("").to_string();
    let same = match op {
        Op::Copy => verb == "copy",
        Op::Cut => matches!(verb.as_str(), "cut" | "move"),
        Op::Paste => matches!(verb.as_str(), "paste" | "move"),
        Op::Delete => matches!(verb.as_str(), "delete" | "remove" | "bin" | "trash"),
    };
    same || crate::desk::says_yes(text)
}

/// What the File Explorer window shows.
#[derive(Debug, Default)]
struct View {
    /// The first few selected names, and how many are selected
    names: Vec<String>,
    selected: usize,
    /// How many items the folder holds, and its name
    total: usize,
    folder: String,
}

fn quote(name: &str) -> String {
    let n: String = name.chars().take(40).collect();
    format!("“{}”", if n.len() < name.len() { format!("{}…", n) } else { n })
}

fn some_of(names: &[String], count: usize) -> String {
    match (names.first(), count) {
        (Some(n), 1) => quote(n),
        (Some(n), c) => format!("{} and {} more", quote(n), c - 1),
        (None, 1) => "1 item".into(),
        (None, c) => format!("{} items", c),
    }
}

fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).find(|p| !p.is_empty()).unwrap_or(path).to_string()
}

/// The question for the pill, and what to do on a yes. `Err`: why there is nothing to ask (said aloud).
pub fn question(req: &Request, hwnd: isize) -> Result<(String, Pending), String> {
    if !list_has_focus(hwnd) {
        return Err("Click on the files first, lad, then ask me again.".into());
    }
    let view = read_view(hwnd).unwrap_or_default();
    let place = if is_desktop(hwnd) {
        "the desktop".to_string()
    } else if view.folder.is_empty() {
        "here".to_string()
    } else {
        quote(&view.folder)
    };
    let mut pending = Pending { op: req.op, hwnd, select_all: false, count: 0, what: String::new(), at: Instant::now() };
    if req.op == Op::Paste {
        let Some((files, cut)) = crate::keys::clipboard_files() else {
            return Err("There are no copied files to paste, lad.".into());
        };
        let names: Vec<String> = files.iter().take(1).map(|f| file_name(f)).collect();
        pending.count = files.len();
        pending.what = format!("{} into {}", some_of(&names, files.len()), place);
        let verb = if cut { "Move" } else { "Paste" };
        return Ok((format!("{} {}?", verb, pending.what), pending));
    }
    let (what, count) = if req.all && view.selected < 2 {
        if view.total == 0 {
            return Err("This folder looks empty, lad.".into());
        }
        pending.select_all = true;
        (format!("all {} items in {}", view.total, place), view.total)
    } else if view.selected == 0 {
        return Err("Nothing is selected, lad. Select the files, or say copy all of them.".into());
    } else {
        (some_of(&view.names, view.selected), view.selected)
    };
    pending.count = count;
    pending.what = what.clone();
    let q = match req.op {
        Op::Copy => format!("Copy {}?", what),
        Op::Cut => format!("Cut {} to move?", what),
        Op::Delete => format!("Move {} to the Recycle Bin?", what),
        Op::Paste => unreachable!(),
    };
    Ok((q, pending))
}

fn items(n: usize) -> String {
    if n == 1 { "1 item".into() } else { format!("{} items", n) }
}

/// The yes came: press the keys, if the same window is still in front. Returns the label for the pill.
pub fn carry_out(p: &Pending) -> Result<String, String> {
    if crate::screen::foreground().0 != p.hwnd {
        return Err("The window in front changed, so I left the files alone.".into());
    }
    if !list_has_focus(p.hwnd) {
        return Err("The file list lost the keyboard, so I left the files alone. Click on the files and ask again.".into());
    }
    let ctrl = |key: u16| Combo { mods: vec![CTRL], key };
    let last = match p.op {
        Op::Copy => ctrl(0x43),
        Op::Cut => ctrl(0x58),
        Op::Paste => ctrl(0x56),
        Op::Delete => Combo { mods: vec![], key: DELETE },
    };
    let seq = if p.select_all && p.op != Op::Paste { vec![ctrl(0x41), last] } else { vec![last] };
    crate::keys::perform(&Act::Seq(seq));
    let what = if p.what.is_empty() { items(p.count) } else { p.what.clone() };
    Ok(match p.op {
        Op::Copy => format!("Copied {}. In the folder it goes to, say: paste it here.", what),
        Op::Cut => format!("Cut {}. In the folder it goes to, say: paste it here.", what),
        Op::Paste => format!("Pasting {}", what),
        Op::Delete => format!("Sent {} to the Recycle Bin", what),
    })
}

/// The file list (not the address bar, the search box or the folder tree) has the keyboard.
fn list_has_focus(hwnd: isize) -> bool {
    if cfg!(test) {
        return true;
    }
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd as _, std::ptr::null_mut());
        let mut gti: GUITHREADINFO = std::mem::zeroed();
        gti.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(tid, &mut gti) == 0 || gti.hwndFocus.is_null() {
            return false;
        }
        matches!(crate::keys::class_name(gti.hwndFocus as isize).as_str(), "DirectUIHWND" | "SysListView32")
    }
}

/// The tab in front of a File Explorer window: Windows 11 keeps one hidden window per tab.
fn active_tab(hwnd: isize) -> Option<isize> {
    let class: Vec<u16> = "ShellTabWindowClass\0".encode_utf16().collect();
    let mut after = std::ptr::null_mut();
    for _ in 0..64 {
        let h = unsafe { FindWindowExW(hwnd as _, after, class.as_ptr(), std::ptr::null()) };
        if h.is_null() {
            return None;
        }
        if unsafe { IsWindowVisible(h) } != 0 {
            return Some(h as isize);
        }
        after = h;
    }
    None
}

/// Reads the window on its own COM thread with a time limit, so a busy Explorer cannot freeze Mimir.
fn read_view(hwnd: isize) -> Result<View, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = tx.send(view_on_com(hwnd).map_err(|e| e.message().to_string()));
    });
    rx.recv_timeout(Duration::from_millis(2500)).unwrap_or_else(|_| Err("File Explorer took too long to answer".into()))
}

unsafe fn folder_view(hwnd: isize) -> windows::core::Result<IShellFolderViewDual> {
    let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
    if is_desktop(hwnd) {
        let mut h = 0i32;
        let disp = shell.FindWindowSW(&VARIANT::from(0i32), &VARIANT::default(), SWC_DESKTOP, &mut h, SWFO_NEEDDISPATCH)?;
        let browser: IShellBrowser = disp.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
        let view: IShellView = browser.QueryActiveShellView()?;
        // The background object hands out IDispatch only; the folder view is reached through it
        return view.GetItemObject::<IDispatch>(SVGIO_BACKGROUND)?.cast();
    }
    let tab = active_tab(hwnd);
    let mut fallback = None;
    for i in 0..shell.Count()? {
        let Ok(app) = shell.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowserApp>()) else {
            continue;
        };
        match app.HWND() {
            Ok(h) if h.0 == hwnd => {}
            _ => continue,
        }
        let Ok(view) = app.Document().and_then(|d| d.cast::<IShellFolderViewDual>()) else {
            continue;
        };
        let Some(tab) = tab else {
            return Ok(view);
        };
        let this_tab = app
            .cast::<IServiceProvider>()
            .and_then(|sp| sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser))
            .and_then(|b| b.GetWindow());
        if this_tab.is_ok_and(|t| t.0 == tab) {
            return Ok(view);
        }
        fallback.get_or_insert(view);
    }
    fallback.ok_or_else(|| E_FAIL.into())
}

unsafe fn view_on_com(hwnd: isize) -> windows::core::Result<View> {
    let view = folder_view(hwnd)?;
    let sel = view.SelectedItems()?;
    let selected = sel.Count()?.max(0) as usize;
    let mut names = Vec::new();
    for i in 0..selected.min(2) {
        if let Ok(n) = sel.Item(&VARIANT::from(i as i32)).and_then(|it| it.Name()) {
            names.push(n.to_string());
        }
    }
    let folder = view.Folder()?;
    let total = folder.Items().and_then(|it| it.Count()).unwrap_or(0).max(0) as usize;
    let title = folder.Title().map(|t| t.to_string()).unwrap_or_default();
    Ok(View { names, selected, total, folder: title })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_commands() {
        assert_eq!(parse("copy all these files"), Some(Request { op: Op::Copy, all: true }));
        assert_eq!(parse("Copy this folder."), Some(Request { op: Op::Copy, all: false }));
        assert_eq!(parse("paste it here"), Some(Request { op: Op::Paste, all: false }));
        assert_eq!(parse("move them here"), Some(Request { op: Op::Paste, all: false }));
        assert_eq!(parse("move these files"), Some(Request { op: Op::Cut, all: false }));
        assert_eq!(parse("delete them"), Some(Request { op: Op::Delete, all: false }));
        assert_eq!(parse("copy"), Some(Request { op: Op::Copy, all: false }));
        assert_eq!(parse("copy everything I just wrote"), None);
        assert_eq!(parse("delete my alarm"), None);
        assert_eq!(parse("open the downloads folder"), None);
    }

    #[test]
    fn follow_ups_in_file_explorer_21_dec() {
        use super::At::*;
        let p = |s: &str| parse_place(s).map(|p| p.at);
        let here = |s: &str| parse_place_with(s, true).map(|p| p.at);
        // said at 9:33 PM right after "open File Explorer"
        assert_eq!(p("Now click on local desk E."), Some(Drive('E')));
        assert_eq!(p("Open Downloads then."), Some(Downloads));
        assert_eq!(p("I said open downloads from File Explorer."), Some(Downloads));
        assert_eq!(p("open the downloads in my file explorer"), Some(Downloads));
        // only with File Explorer in front
        assert_eq!(p("open E"), None);
        assert_eq!(here("open E"), Some(Drive('E')));
        assert_eq!(here("go to D."), Some(Drive('D')));
        assert_eq!(here("open music"), Some(Music));
        assert_eq!(here("open a"), None);
        assert_eq!(here("open file explorer"), None);
        assert_eq!(here("open Brave"), None);
    }

    #[test]
    fn names_in_the_folder_in_front() {
        let ask = |n: &str, opens, folder_said, file_said| ItemAsk { name: n.into(), opens, folder_said, file_said };
        assert_eq!(parse_open_item("open Projects"), Some(ask("projects", true, false, false)));
        assert_eq!(parse_open_item("Go into the Mimir folder."), Some(ask("mimir", true, true, false)));
        assert_eq!(parse_open_item("click on the notes file"), Some(ask("notes", false, false, true)));
        assert_eq!(parse_open_item("open it"), None);
        let es: Vec<(String, bool)> = [
            ("Mimir", true), ("mimir.log", false), ("Projects 2026", true), ("notes.txt", false), ("notes.pdf", false),
            ("Spotify.png", false), ("todo.md", false),
        ]
        .iter()
        .map(|(n, d)| (n.to_string(), *d))
        .collect();
        let pick = |s: &str, folder, file| pick_entry(&es, s, folder, file).map(|e| e.0.as_str());
        assert_eq!(pick("mimir", false, false), Some("Mimir"));
        assert_eq!(pick("mimir log", false, false), Some("mimir.log"));
        assert_eq!(pick("projects", false, false), None);
        assert_eq!(pick("projects", true, false), Some("Projects 2026"));
        assert_eq!(pick("notes", false, true), None); // two files called notes
        assert_eq!(pick("notes txt", false, false), Some("notes.txt"));
        assert_eq!(pick("spotify", false, false), None); // the app, not Spotify.png
        assert_eq!(pick("todo", false, true), Some("todo.md"));
        assert!(runs_code("BraveSetup.exe") && !runs_code("notes.txt"));
    }

    #[test]
    fn a_folder_that_was_not_quite_heard() {
        let names: Vec<String> = ["Jellyfin", "Movies", "Music", "Projects 2025", "Projects 2026"].iter().map(|s| s.to_string()).collect();
        let hit = |h: &str| closest_folder(&names, h).map(|s| s.as_str());
        assert_eq!(hit("Jelly"), Some("Jellyfin"));
        assert_eq!(hit("jelly fin"), Some("Jellyfin"));
        assert_eq!(hit("Musik"), Some("Music"));
        assert_eq!(hit("Projects"), None);
        assert_eq!(hit("Mo"), None);
        assert_eq!(hit("Pictures"), None);
        assert_eq!(folder_goal("Open the Jellyfin folder on drive E in File Explorer"), Some(("jellyfin".into(), Some('e'))));
        assert_eq!(folder_goal("Open the notes folder"), Some(("notes".into(), None)));
        for other in [
            "Open the Jellyfin folder and delete the first file", "Open the second folder", "Open the PDF in this folder",
            "Click on the Jellyfin folder", "Open the Jellyfin folder settings",
        ] {
            assert_eq!(folder_goal(other), None, "{}", other);
        }
        assert!(runs_code("setup.exe. ") && runs_code("x.HTA") && !runs_code("notes.txt"));
    }

    /// By hand, opens nothing: MEANT="E:\\Jelly" prints the folder that was meant.
    #[test]
    #[ignore]
    fn live_meant_folder() {
        println!("meant: {:?}", meant_folder(&std::env::var("MEANT").expect("MEANT")));
    }

    #[test]
    fn places_as_said_on_21_dec() {
        use super::At::*;
        let p = |s: &str| parse_place(s).map(|p| (p.at, p.opens_window));
        assert_eq!(p("Open Local Disk E."), Some((Drive('E'), true)));
        assert_eq!(p("Click on Download."), Some((Downloads, false)));
        assert_eq!(p("Click on Downloads."), Some((Downloads, false)));
        assert_eq!(p("open the E drive"), Some((Drive('E'), true)));
        assert_eq!(p("go to drive D please"), Some((Drive('D'), true)));
        assert_eq!(p("Open local disk (C:)"), Some((Drive('C'), true)));
        assert_eq!(p("can you open E colon"), Some((Drive('E'), true)));
        assert_eq!(p("open downloads in file explorer"), Some((Downloads, true)));
        assert_eq!(p("Open my documents."), Some((Documents, true)));
        assert_eq!(p("open this PC"), Some((ThisPc, true)));
        assert_eq!(p("click on music"), Some((Music, false)));
        assert_eq!(p("open the music folder"), Some((Music, true)));
        // an app, a key or plain English, not a place
        assert_eq!(p("open music"), None);
        assert_eq!(p("show desktop"), None);
        assert_eq!(p("open a drive"), None);
        assert_eq!(p("open E"), None);
        assert_eq!(p("open Brave"), None);
        assert_eq!(p("click on local disk"), None);
        assert_eq!(p("open the downloads folder and copy the first file"), None);
        assert_eq!(At::Drive('E').target(), Ok("E:\\".to_string()));
    }

    /// Live, on this PC: moves the File Explorer window in front to Downloads and back again.
    /// (cargo test --bin mimir files::tests::live_navigate -- --ignored --nocapture)
    #[test]
    #[ignore]
    fn live_navigate() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, IsIconic};
        let class: Vec<u16> = "CabinetWClass\0".encode_utf16().collect();
        let mut h = std::ptr::null_mut();
        let hwnd = loop {
            h = unsafe { FindWindowExW(std::ptr::null_mut(), h, class.as_ptr(), std::ptr::null()) };
            assert!(!h.is_null(), "no File Explorer window on screen");
            if unsafe { IsWindowVisible(h) != 0 && IsIconic(h) == 0 } {
                break h as isize;
            }
        };
        let name = || with_tab(hwnd, |a| unsafe { a.LocationName() }.map(|b| b.to_string()));
        let before = name().unwrap();
        navigate(hwnd, &At::Downloads.target().unwrap()).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let there = name();
        let _ = with_tab(hwnd, |a| unsafe { a.GoBack() });
        std::thread::sleep(Duration::from_secs(2));
        let back = name();
        println!("was at {:?}, went to {:?}, came back to {:?}", before, there, back);
        assert_eq!(there.unwrap(), "Downloads");
        assert_eq!(back.unwrap(), before);
    }

    /// Runs `f` on the File Explorer tab in front, on a COM thread, waiting up to 15 s (live tests only).
    fn with_tab<T: Send + 'static>(
        hwnd: isize,
        f: impl FnOnce(&IWebBrowserApp) -> windows::core::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = tx.send(front_tab(hwnd).and_then(|(app, _)| f(&app)).map_err(|e| e.message().to_string()));
        });
        rx.recv_timeout(Duration::from_secs(15)).unwrap_or_else(|_| Err("timed out".into()))
    }

    #[test]
    fn picks_as_said_on_21_dec() {
        let p = parse_pick("Select the first file Team Impala and copy it.").unwrap();
        assert_eq!((p.nth, p.kind, p.name.join(" "), p.then, p.explicit), (Some(1), Kind::File, "team impala".into(), Some(Op::Copy), true));
        let p = parse_pick("select Tame Impala").unwrap();
        assert_eq!((p.nth, p.name.join(" "), p.then, p.explicit), (None, "tame impala".into(), None, false));
        let p = parse_pick("copy the last one").unwrap();
        assert_eq!((p.nth, p.then), (Some(-1), Some(Op::Copy)));
        let p = parse_pick("delete the file called notes").unwrap();
        assert_eq!((p.kind, p.name.join(" "), p.then, p.explicit), (Kind::File, "notes".into(), Some(Op::Delete), true));
        assert_eq!(parse_pick("select the second folder").map(|p| (p.nth, p.kind)), Some((Some(2), Kind::Folder)));
        for not_a_pick in ["copy it", "select all", "copy these files", "paste it here", "select everything", "open Brave"] {
            assert_eq!(parse_pick(not_a_pick), None, "{not_a_pick}");
        }
        let heard = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(name_score(&heard("team impala"), "Tame Impala - Loser.opus").0 >= 0.75);
        assert!(name_score(&heard("loser by tame impala"), "Tame Impala - Loser.opus").0 >= 0.9);
        assert!(name_score(&heard("team impala"), "Arctic Monkeys - 505.mp3").0 < 0.5);
        let (q, p) = question_for(Op::Copy, 7, "Tame Impala - Loser.opus");
        assert_eq!((q.as_str(), p.count), ("Copy “Tame Impala - Loser.opus”?", 1));
    }

    #[test]
    fn answers() {
        assert!(is_yes(Op::Paste, "Pist it."));
        assert!(is_yes(Op::Copy, "Yes."));
        assert!(is_yes(Op::Copy, "Okay, copy them."));
        assert!(is_yes(Op::Copy, "Copy it."));
        assert!(!is_yes(Op::Copy, "Delete it."));
        assert!(!is_yes(Op::Delete, "No, don't delete."));
        assert!(is_yes(Op::Delete, "Delete them."));
        assert!(!is_yes(Op::Paste, "Wait."));
    }

    #[test]
    fn questions_name_the_files() {
        assert_eq!(some_of(&["a.pdf".into()], 1), "“a.pdf”");
        assert_eq!(some_of(&["a.pdf".into(), "b.pdf".into()], 3), "“a.pdf” and 2 more");
        assert_eq!(file_name(r"C:\Users\me\Downloads\report.pdf"), "report.pdf");
        assert_eq!(file_name(r"C:\Users\me\Photos\"), "Photos");
        assert_eq!(items(1), "1 item");
    }

    /// Opens a scratch folder in File Explorer (minimised, not activated), reads it, selects two files
    /// through the view, reads again, and closes the window. Only the scratch folder is touched.
    /// MIMIR_FILES_LIVE=<empty scratch folder> cargo test --bin mimir files::tests::live_explorer -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_explorer_round_trip() {
        let Ok(dir) = std::env::var("MIMIR_FILES_LIVE") else {
            return;
        };
        if !std::path::Path::new(&dir).is_dir() {
            return;
        }
        for n in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(std::path::Path::new(&dir).join(n), "x").unwrap();
        }
        let wide: Vec<u16> = format!("{}\0", dir).encode_utf16().collect();
        let open: Vec<u16> = "open\0".encode_utf16().collect();
        unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                open.as_ptr(),
                wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                7, // SW_SHOWMINNOACTIVE
            );
        }
        // Find the new window through the Shell's list, by folder
        let want = std::path::Path::new(&dir).file_name().unwrap().to_string_lossy().to_string();
        let mut hwnd = 0isize;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(150));
            hwnd = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).unwrap();
                let mut found = 0;
                for i in 0..shell.Count().unwrap_or(0) {
                    if let Ok(app) = shell.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowserApp>()) {
                        if app.LocationName().map(|n| n.to_string() == want).unwrap_or(false) {
                            found = app.HWND().map(|h| h.0).unwrap_or(0);
                        }
                    }
                }
                found
            };
            if hwnd != 0 {
                break;
            }
        }
        println!("window found: {} class {}", hwnd != 0, crate::keys::class_name(hwnd));
        assert!(hwnd != 0);
        println!("tab: {:?}", active_tab(hwnd).is_some());
        let v = read_view(hwnd).unwrap();
        println!("before: selected {} total {} folder {:?}", v.selected, v.total, v.folder);
        assert_eq!((v.selected, v.total), (0, 3));
        assert_eq!(v.folder, want);
        // select two of them through the view (SVSI_SELECT = 1)
        unsafe {
            let view = folder_view(hwnd).unwrap();
            let items = view.Folder().unwrap().Items().unwrap();
            for i in 0..2 {
                let it = items.Item(&VARIANT::from(i)).unwrap();
                let _ = view.SelectItem(&VARIANT::from(windows::core::IUnknown::from(it)), 1);
            }
        }
        std::thread::sleep(Duration::from_millis(300));
        let v = read_view(hwnd).unwrap();
        println!("after: selected {} names {:?}", v.selected, v.names);
        let req = Request { op: Op::Copy, all: false };
        let q = question(&req, hwnd).map(|(q, p)| (q, p.count, p.select_all));
        println!("question: {:?}", q);
        let all = question(&Request { op: Op::Delete, all: true }, hwnd).map(|(q, p)| (q, p.count, p.select_all));
        println!("all (2 selected keeps the selection): {:?}", all);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, 0x0010, 0, 0); // WM_CLOSE
        }
        assert_eq!(v.selected, 2);
    }

    /// Picks in a scratch folder opened in File Explorer (minimised, not activated): by name, by place,
    /// a miss. Only the scratch folder is touched; the window is closed at the end.
    /// MIMIR_FILES_LIVE=<empty scratch folder> cargo test --bin mimir files::tests::live_picks -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_picks() {
        let Ok(dir) = std::env::var("MIMIR_FILES_LIVE") else {
            return;
        };
        let root = std::path::Path::new(&dir);
        if !root.is_dir() {
            return;
        }
        for n in ["Tame Impala - Loser.opus", "Arctic Monkeys - 505.mp3", "notes.txt"] {
            std::fs::write(root.join(n), "x").unwrap();
        }
        std::fs::create_dir_all(root.join("Album")).unwrap();
        let wide: Vec<u16> = format!("{}\0", dir).encode_utf16().collect();
        let open: Vec<u16> = "open\0".encode_utf16().collect();
        unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                open.as_ptr(),
                wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                7, // SW_SHOWMINNOACTIVE
            );
        }
        let want = root.file_name().unwrap().to_string_lossy().to_string();
        let mut hwnd = 0isize;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(150));
            hwnd = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).unwrap();
                let mut found = 0;
                for i in 0..shell.Count().unwrap_or(0) {
                    if let Ok(app) = shell.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowserApp>()) {
                        if app.LocationName().map(|n| n.to_string() == want).unwrap_or(false) {
                            found = app.HWND().map(|h| h.0).unwrap_or(0);
                        }
                    }
                }
                found
            };
            if hwnd != 0 {
                break;
            }
        }
        assert!(hwnd != 0);
        std::thread::sleep(Duration::from_millis(600));
        let run = |p: Pick| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let r = pick_on_com(hwnd, &p);
            std::thread::sleep(Duration::from_millis(250));
            let sel = read_view(hwnd).map(|v| (v.selected, v.names)).unwrap_or_default();
            (r, sel)
        };
        let by_name = |n: &str| parse_pick(&format!("select {}", n)).unwrap();
        let (r, sel) = run(by_name("team impala"));
        println!("team impala -> {:?}, selection {:?}", r, sel);
        assert_eq!(r.as_deref(), Ok("Tame Impala - Loser.opus"));
        assert_eq!(sel, (1, vec!["Tame Impala - Loser.opus".to_string()]));
        let (r, _) = run(by_name("loser by tame impala"));
        assert_eq!(r.as_deref(), Ok("Tame Impala - Loser.opus"));
        let (r, sel) = run(parse_pick("select the first file").unwrap());
        println!("first file -> {:?}, selection {:?}", r, sel);
        assert!(matches!(r.as_deref(), Ok("Arctic Monkeys - 505.mp3" | "notes.txt" | "Tame Impala - Loser.opus")));
        let (r, _) = run(parse_pick("select the first folder").unwrap());
        assert_eq!(r.as_deref(), Ok("Album"));
        let (r, sel) = run(parse_pick("select the last one").unwrap());
        println!("last one -> {:?}, selection {:?}", r, sel);
        let (r, _) = run(by_name("zebra crossing"));
        println!("zebra crossing -> {:?}", r);
        assert!(r.is_err());
        let p = parse_pick("Select the first file Team Impala and copy it.").unwrap();
        let (r, _) = run(p.clone());
        let (q, pending) = question_for(p.then.unwrap(), hwnd, r.as_deref().unwrap());
        println!("with copy -> {:?} / {}", r, q);
        assert_eq!(q, "Copy “Tame Impala - Loser.opus”?");
        assert_eq!(pending.op, Op::Copy);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, 0x0010, 0, 0); // WM_CLOSE
        }
    }

    /// Read-only check on this PC: the desktop's view and any open File Explorer window, without
    /// bringing anything to the front. Prints counts only, no file names.
    /// MIMIR_FILES_LIVE=1 cargo test --bin mimir files::tests::live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_reads_the_desktop_and_explorer() {
        if std::env::var("MIMIR_FILES_LIVE").is_err() {
            return;
        }
        let find = |class: &str| {
            let c: Vec<u16> = format!("{}\0", class).encode_utf16().collect();
            unsafe { FindWindowExW(std::ptr::null_mut(), std::ptr::null_mut(), c.as_ptr(), std::ptr::null()) as isize }
        };
        let show = |label: &str, hwnd: isize| match read_view(hwnd) {
            Ok(v) => println!(
                "{}: class {} file window {} | selected {} names read {} | folder items {} | folder name {} chars",
                label,
                crate::keys::class_name(hwnd),
                is_file_window(hwnd),
                v.selected,
                v.names.len(),
                v.total,
                v.folder.chars().count()
            ),
            Err(e) => println!("{}: error {}", label, e),
        };
        let desk = find("Progman");
        assert!(desk != 0);
        show("desktop", desk);
        let ex = find("CabinetWClass");
        if ex != 0 {
            println!("explorer tab found: {}", active_tab(ex).is_some());
            show("explorer", ex);
        } else {
            println!("no File Explorer window open");
        }
        println!("clipboard files: {:?}", crate::keys::clipboard_files().map(|(f, cut)| (f.len(), cut)));
    }
}
