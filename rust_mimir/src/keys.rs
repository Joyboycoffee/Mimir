//! Instant commands: "scroll down", "new tab", "go back", "copy", "undo", "zoom in", "press ctrl shift t",
//! "click", and "again" / "a little more" right after one of them. They are matched on the whole sentence
//! and run as keystrokes or mouse-wheel turns in the app in front, in a few milliseconds, with no model
//! call (ported from opensky's built-in commands and freefall's instant commands).
//!
//! Also the clipboard helpers behind "summarise what I selected": copy the selection with Ctrl+C, read it,
//! then put back what the clipboard held before.

use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::UI::Shell::DragQueryFileW;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetCursorPos, GetForegroundWindow, SetCursorPos, ShowWindowAsync, SW_MAXIMIZE, SW_MINIMIZE,
    SW_RESTORE,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
    MOUSEINPUT,
};

// Virtual-key codes (plain numbers so this file does not depend on how windows-sys types them)
pub(crate) const CTRL: u16 = 0x11;
const SHIFT: u16 = 0x10;
const ALT: u16 = 0x12;
const WIN: u16 = 0x5B;
const TAB: u16 = 0x09;
const ESC: u16 = 0x1B;
const SPACE: u16 = 0x20;
const BACKSPACE: u16 = 0x08;
const ENTER: u16 = 0x0D;
const PGUP: u16 = 0x21;
const PGDN: u16 = 0x22;
const END: u16 = 0x23;
const HOME: u16 = 0x24;
const LEFT: u16 = 0x25;
const UP: u16 = 0x26;
const RIGHT: u16 = 0x27;
const DOWN: u16 = 0x28;
const INSERT: u16 = 0x2D;
pub(crate) const DELETE: u16 = 0x2E;
const F1: u16 = 0x70;
const PLUS: u16 = 0xBB; // the =/+ key: Ctrl+= zooms in
const MINUS: u16 = 0xBD;
const CF_UNICODETEXT: u32 = 13;

/// One key with the modifiers held while it is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Combo {
    pub mods: Vec<u16>,
    pub key: u16,
}

fn combo(mods: &[u16], key: u16) -> Combo {
    Combo { mods: mods.to_vec(), key }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickKind {
    Left,
    Double,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinOp {
    Minimize,
    Maximize,
    Restore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// The combo, pressed `times` times.
    Keys(Combo, u32),
    /// Combos one after the other: Ctrl+A then Delete.
    Seq(Vec<Combo>),
    /// Mouse-wheel notches at the pointer; positive scrolls down.
    Scroll(i32),
    Click(ClickKind),
    /// The window in front
    Window(WinOp),
}

/// Wheel notches for "scroll to the bottom": a page of any length, in under half a second. Ctrl+End only
/// moves the caret when a text box has the keyboard (the Claude app's prompt box, a chat box).
const TO_END: i32 = 200;

fn to_end(down: bool) -> Option<Parsed> {
    Some(Parsed::Do {
        act: Act::Scroll(if down { TO_END } else { -TO_END }),
        label: if down { "bottom of the page" } else { "top of the page" }.into(),
        repeatable: false,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Do { act: Act, label: String, repeatable: bool },
    /// "again", "more", "keep going" (half = "a little more")
    Repeat { half: bool },
    /// A shortcut Mimir will not press by voice, with what to say instead.
    Refused(&'static str),
}

const LEAD_FILLER: &[&str] = &[
    "hey mimir ", "mimir ", "can you please ", "could you please ", "would you please ", "please ", "can you ",
    "could you ", "would you ", "will you ", "go ahead and ", "just ", "now ", "okay ", "ok ", "hey ", "kindly ",
    "and ", "then ", "also ", "i said ", "no i said ", "i told you to ", "i asked you to ", "i want you to ",
    "i need you to ", "i meant ", "so ", "alright ", "all right ",
];
const TRAIL_FILLER: &[&str] = &[
    " please", " for me", " now", " thanks", " thank you", " lad", " mate", " bro", " man", " dude",
    " real quick", " quickly", " again please", " then", " instead", " right now", " already",
];

/// Lowercase words; `+` survives ("ctrl+shift+t"), everything else that is not a letter or digit is a space.
pub fn normalize(text: &str) -> String {
    let flat: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '+' { c } else { ' ' })
        .collect();
    let mut s = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let before = s.len();
        for f in LEAD_FILLER {
            if let Some(rest) = s.strip_prefix(f) {
                s = rest.to_string();
            }
        }
        for f in TRAIL_FILLER {
            if let Some(rest) = s.strip_suffix(f) {
                s = rest.to_string();
            }
        }
        if s.len() == before {
            return s;
        }
    }
}

fn keys(mods: &[u16], key: u16, label: &str, repeatable: bool) -> Option<Parsed> {
    Some(Parsed::Do { act: Act::Keys(combo(mods, key), 1), label: label.to_string(), repeatable })
}

/// Words in front that ask for nothing, tried only when the whole sentence is not a command already
/// ("first tab" stays a command): "first go to the bottom", "let's scroll a bit up".
const SOFT_LEAD: &[&str] = &[
    "first ", "so ", "yeah ", "yes ", "alright ", "let s ", "lets ", "um ", "uh ", "oh ", "well ", "okay so ",
    "ok so ", "and now ",
];

/// What a sentence asks for, if the whole sentence is an instant command. Pure: nothing is pressed.
pub fn parse(text: &str) -> Option<Parsed> {
    let s = normalize(text);
    if s.is_empty() || s.split_whitespace().count() > 9 {
        return None;
    }
    if let Some(p) = parse_words(&s) {
        return Some(p);
    }
    SOFT_LEAD.iter().find_map(|lead| s.strip_prefix(lead)).and_then(|rest| parse_words(&normalize(rest)))
}

fn parse_words(s: &str) -> Option<Parsed> {
    if s.is_empty() {
        return None;
    }
    if let Some(p) = parse_repeat(s) {
        return Some(p);
    }
    if let Some(p) = parse_scroll(s) {
        return Some(p);
    }
    if let Some(p) = parse_text_edit(s) {
        return Some(p);
    }
    if let Some(p) = parse_window(s) {
        return Some(p);
    }
    if let Some(p) = parse_press(s) {
        return Some(p);
    }
    match s {
        "zoom in" | "zoom in a bit" | "zoom in more" | "make it bigger" | "make it larger" | "make the text bigger"
        | "make the page bigger" | "bigger" => keys(&[CTRL], PLUS, "zoom in", true),
        "zoom out" | "zoom out a bit" | "zoom out more" | "make it smaller" | "make the text smaller"
        | "make the page smaller" | "smaller" => keys(&[CTRL], MINUS, "zoom out", true),
        "reset zoom" | "reset the zoom" | "zoom reset" | "normal zoom" | "actual size" | "normal size" => {
            keys(&[CTRL], 0x30, "reset zoom", false)
        }

        "new tab" | "open a new tab" | "open new tab" | "open a tab" | "new browser tab" => {
            keys(&[CTRL], 0x54, "new tab", false)
        }
        "close tab" | "close this tab" | "close the tab" | "close current tab" | "close the current tab" => {
            keys(&[CTRL], 0x57, "close tab", true)
        }
        "reopen tab" | "reopen the tab" | "reopen closed tab" | "reopen the closed tab" | "reopen the last tab"
        | "restore tab" | "restore the tab" | "restore the closed tab" | "bring back the tab"
        | "bring the tab back" | "undo close tab" => keys(&[CTRL, SHIFT], 0x54, "reopen closed tab", true),
        "next tab" | "switch tab" | "switch tabs" | "go to the next tab" | "switch to the next tab" => {
            keys(&[CTRL], TAB, "next tab", true)
        }
        "previous tab" | "prev tab" | "go to the previous tab" | "switch to the previous tab" => {
            keys(&[CTRL, SHIFT], TAB, "previous tab", true)
        }
        "first tab" | "go to the first tab" => keys(&[CTRL], 0x31, "first tab", false),
        "last tab" | "go to the last tab" => keys(&[CTRL], 0x39, "last tab", false),

        "go back" | "back" | "go back a page" | "back a page" | "previous page" | "go to the previous page" => {
            keys(&[ALT], LEFT, "go back", true)
        }
        "go forward" | "forward" | "go forward a page" | "next page" | "go to the next page" => {
            keys(&[ALT], RIGHT, "go forward", true)
        }
        "refresh" | "reload" | "refresh the page" | "reload the page" | "refresh this page" | "reload this page"
        | "refresh page" | "reload page" | "refresh it" | "reload it" => keys(&[], 0x74, "refresh", false),
        "hard refresh" | "hard reload" => keys(&[CTRL], 0x74, "hard refresh", false),
        "full screen" | "fullscreen" | "go full screen" | "go fullscreen" | "make it full screen"
        | "exit full screen" | "exit fullscreen" | "leave full screen" | "toggle full screen" => {
            keys(&[], 0x7A, "full screen", false)
        }
        "address bar" | "go to the address bar" | "focus the address bar" | "select the address bar" => {
            keys(&[CTRL], 0x4C, "address bar", false)
        }
        "new window" | "open a new window" | "open new window" => keys(&[CTRL], 0x4E, "new window", false),
        "incognito" | "new incognito window" | "open incognito" | "open an incognito window"
        | "open incognito window" | "private window" | "new private window" | "open a private window" => {
            keys(&[CTRL, SHIFT], 0x4E, "private window", false)
        }
        "bookmark this" | "bookmark this page" | "bookmark the page" | "bookmark it" => {
            keys(&[CTRL], 0x44, "bookmark", false)
        }
        _ if is_app_switch(s) => keys(&[ALT], TAB, "switch apps", false),
        "go to the top" | "go to the top of the page" | "top of the page" | "back to the top" | "to the top"
        | "jump to the top" | "take me to the top" | "all the way up" | "go all the way up" | "go back to the top"
        | "go up to the top" | "go to the start of the page" | "start of the page" => to_end(false),
        "go to the bottom" | "go to the bottom of the page" | "bottom of the page" | "to the bottom"
        | "jump to the bottom" | "take me to the bottom" | "all the way down" | "go all the way down"
        | "go down to the bottom" | "go to the end of the page" | "end of the page" => to_end(true),
        "open the start menu" | "open start menu" | "start menu" | "open start" => {
            keys(&[], WIN, "start menu", false)
        }
        "show desktop" | "show the desktop" | "go to the desktop" | "go to desktop" => {
            keys(&[WIN], 0x44, "show desktop", false)
        }

        "copy" | "copy that" | "copy this" | "copy it" | "copy the selection" | "copy selection" | "copy the text"
        | "copy selected text" | "copy the selected text" => keys(&[CTRL], 0x43, "copy", false),
        "paste" | "paste it" | "paste that" | "paste here" | "paste it here" => keys(&[CTRL], 0x56, "paste", true),
        "cut" | "cut it" | "cut that" | "cut this" => keys(&[CTRL], 0x58, "cut", false),
        "undo" | "undo that" | "undo it" | "undo the last thing" | "undo this" => keys(&[CTRL], 0x5A, "undo", true),
        "redo" | "redo that" | "redo it" => keys(&[CTRL], 0x59, "redo", true),
        "select all" | "select everything" | "select all the text" | "select all text" => {
            keys(&[CTRL], 0x41, "select all", false)
        }
        "save" | "save it" | "save this" | "save the file" | "save that" | "save the document" => {
            keys(&[CTRL], 0x53, "save", false)
        }
        "print" | "print this" | "print it" | "print the page" | "print this page" => {
            keys(&[CTRL], 0x50, "print dialog", false)
        }
        "find" | "find on page" | "find on this page" | "find in page" | "find on the page" | "search this page"
        | "search the page" | "search on this page" | "search in this page" => {
            keys(&[CTRL], 0x46, "find on page", false)
        }
        "bold" | "make it bold" | "bold that" | "bold this" | "bold it" => keys(&[CTRL], 0x42, "bold", false),
        "italic" | "italics" | "make it italic" | "italic that" | "italicize it" | "italicise it" => {
            keys(&[CTRL], 0x49, "italic", false)
        }
        "underline" | "underline it" | "underline that" | "underline this" => keys(&[CTRL], 0x55, "underline", false),
        "escape" | "hit escape" | "close the menu" | "close the popup" | "close this popup" => {
            keys(&[], ESC, "escape", false)
        }

        "click" | "left click" | "click here" | "click it" | "click that" | "click there" | "click the mouse" => {
            Some(Parsed::Do { act: Act::Click(ClickKind::Left), label: "click".into(), repeatable: false })
        }
        "double click" | "double click here" | "double click it" | "double click that" | "double click there" => {
            Some(Parsed::Do { act: Act::Click(ClickKind::Double), label: "double click".into(), repeatable: false })
        }
        "right click" | "right click here" | "right click it" | "right click that" | "right click there" => {
            Some(Parsed::Do { act: Act::Click(ClickKind::Right), label: "right click".into(), repeatable: false })
        }
        "middle click" | "middle click here" | "middle click it" => {
            Some(Parsed::Do { act: Act::Click(ClickKind::Middle), label: "middle click".into(), repeatable: false })
        }
        _ => None,
    }
}

/// The window that was in front before: "switch applications", "go to the other window", "switch between the two
/// apps", "there are only two applications open, please switch" (23 Dec: the chat model said "doing it now").
fn is_app_switch(s: &str) -> bool {
    if matches!(s, "alt tab" | "switch back") {
        return true;
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    const WINDOWS: &[&str] = &["app", "apps", "application", "applications", "window", "windows", "program", "programs"];
    const VERBS: &[&str] = &["switch", "toggle", "flip", "change", "swap"];
    const OTHER: &[&str] = &["other", "last", "previous", "next", "second", "two", "both", "another", "different"];
    const BESIDES: &[&str] = &[
        "go", "jump", "move", "get", "take", "me", "back", "to", "the", "my", "between", "these", "those", "a", "one", "from", "of", "there", "are",
        "is", "only", "just", "i", "have", "open", "opened", "and", "now", "please", "current", "over", "it", "so", "running", "right",
    ];
    let known = words.iter().all(|w| [WINDOWS, VERBS, OTHER, BESIDES].iter().any(|l| l.contains(w)));
    // "is the other app open?" and "open the next program" ask for something else
    const STARTS: &[&str] = &["go", "jump", "move", "get", "take", "back", "to", "the", "other", "next", "previous", "last", "second"];
    known && has(WINDOWS) && (has(VERBS) || has(OTHER) && STARTS.contains(&words[0]))
}

/// Text in the box in front: "delete everything I wrote", "backspace everything", "remove everything from
/// the text box", "copy everything I just wrote", "delete the last word", "delete that", "paste the text
/// here", "select the text on my window".
fn parse_text_edit(s: &str) -> Option<Parsed> {
    let (verb, rest) = s.split_once(' ').unwrap_or((s, ""));
    let clear = matches!(verb, "delete" | "remove" | "clear" | "erase" | "wipe" | "backspace" | "clean");
    let (copy, cut, paste) = (verb == "copy", verb == "cut", verb == "paste");
    let select = matches!(verb, "select" | "highlight");
    if !(clear || copy || cut || paste || select) {
        return None;
    }
    // "... from the text box", "... in this field": where, not what. Only a text place counts, so "remove
    // everything from my calendar" is not a keystroke
    let mut what = format!(" {} ", rest);
    let cut_at = [" from ", " in ", " inside ", " on ", " out of "]
        .iter()
        .filter_map(|sep| what.find(sep).map(|i| (i, sep.len())))
        .min_by_key(|(i, _)| *i);
    if let Some((i, len)) = cut_at {
        const PLACE: &[&str] = &[
            "the", "this", "that", "my", "a", "text", "texts", "textbox", "textbooks", "mode", "box", "field",
            "input", "prompt", "message", "chat", "search", "bar", "editor", "here", "there", "it", "window", "app",
            "document", "note", "notes", "email", "reply", "page", "screen", "current", "claude",
        ];
        if !what[i + len..].split_whitespace().all(|w| PLACE.contains(&w)) {
            return None;
        }
        what.truncate(i + 1);
    }
    let words: Vec<&str> = what.split_whitespace().collect();
    let only = |allowed: &[&str]| words.iter().all(|w| allowed.contains(w));
    if clear && words.last() == Some(&"word") && only(&["the", "last", "that", "this", "previous", "a", "one", "word"]) {
        return keys(&[CTRL], BACKSPACE, "delete word", true);
    }
    if clear
        && matches!(words.last(), Some(&"letter") | Some(&"character"))
        && only(&["the", "last", "that", "this", "previous", "a", "one", "letter", "character"])
    {
        return keys(&[], BACKSPACE, "backspace", true);
    }
    const OK: &[&str] = &[
        "everything", "all", "of", "it", "the", "text", "whole", "entire", "what", "i", "just", "wrote", "typed",
        "written", "have", "ve", "that", "this", "box", "field", "input", "prompt", "message", "my", "out", "up",
        "here", "there", "thing", "stuff", "words", "selected", "selection",
    ];
    if paste {
        // "paste the text here", "paste what I copied", "paste the link here"
        const PASTE_OK: &[&str] = &[
            "it", "this", "that", "the", "text", "here", "there", "again", "link", "url", "address", "what", "i",
            "copied", "just", "everything", "all", "of", "words", "message", "prompt", "my", "clipboard", "from",
        ];
        return only(PASTE_OK).then(|| keys(&[CTRL], 0x56, "paste", true)).flatten();
    }
    if !only(OK) {
        return None;
    }
    let has = |ws: &[&str]| words.iter().any(|w| ws.contains(w));
    let everything = has(&["everything", "all", "whole", "entire", "wrote", "typed", "written"]);
    let pointed = has(&["this", "that", "selected", "selection"]);
    let texty = has(&["text", "box", "field", "input", "prompt", "message", "words"]);
    let select_then = |key: u16, label: &str| {
        Some(Parsed::Do {
            act: Act::Seq(vec![combo(&[CTRL], 0x41), combo(&[CTRL], key)]),
            label: label.to_string(),
            repeatable: false,
        })
    };
    if select {
        // "select all this text", "select the text on my window"; "select this" alone names nothing
        return (everything || texty).then(|| keys(&[CTRL], 0x41, "select all", false)).flatten();
    }
    if clear {
        let clear_it = verb == "clear" && !words.is_empty() && only(&["it", "this", "that", "the", "box", "field", "input"]);
        if everything || (texty && !pointed) || clear_it {
            return Some(Parsed::Do {
                act: Act::Seq(vec![combo(&[CTRL], 0x41), combo(&[], DELETE)]),
                label: "cleared the text".into(),
                repeatable: false,
            });
        }
        return match (verb, words.as_slice()) {
            ("backspace", []) => keys(&[], BACKSPACE, "backspace", true),
            ("delete", []) => keys(&[], DELETE, "delete", true),
            (_, ws) if pointed || ws == ["it"] => keys(&[], DELETE, "delete", false),
            _ => None,
        };
    }
    if everything {
        return if copy { select_then(0x43, "copied all the text") } else { select_then(0x58, "cut all the text") };
    }
    None // "copy that", "cut it": the list in `parse_words`
}

/// "minimize", "minimise this window", "press the minimize button", "maximize it", "restore the window",
/// "minimize everything".
fn parse_window(s: &str) -> Option<Parsed> {
    let words: Vec<&str> = s.split_whitespace().collect();
    let op = words.iter().find_map(|w| match *w {
        "minimize" | "minimise" | "minimized" | "minimised" => Some(WinOp::Minimize),
        "maximize" | "maximise" | "maximized" | "maximised" => Some(WinOp::Maximize),
        "unmaximize" | "unmaximise" | "restore" => Some(WinOp::Restore),
        _ => None,
    })?;
    let everything = words.iter().any(|w| matches!(*w, "all" | "everything" | "windows"));
    const OK: &[&str] = &[
        "it", "this", "that", "the", "window", "screen", "app", "button", "press", "click", "hit", "tap", "current", "down",
        "all", "everything", "windows", "minimize", "minimise", "minimized", "minimised", "maximize", "maximise",
        "maximized", "maximised", "unmaximize", "unmaximise", "restore",
    ];
    if !words.iter().all(|w| OK.contains(w)) {
        return None;
    }
    if everything {
        return (op == WinOp::Minimize).then(|| keys(&[WIN], 0x44, "show desktop", false)).flatten();
    }
    let label = match op {
        WinOp::Minimize => "minimize window",
        WinOp::Maximize => "maximize window",
        WinOp::Restore => "restore window",
    };
    Some(Parsed::Do { act: Act::Window(op), label: label.into(), repeatable: false })
}

fn parse_repeat(s: &str) -> Option<Parsed> {
    match s {
        "again" | "do it again" | "do that again" | "once more" | "one more time" | "more" | "some more"
        | "keep going" | "go on" | "further" | "even more" | "more more" => Some(Parsed::Repeat { half: false }),
        "a little more" | "little more" | "a bit more" | "bit more" | "just a little more" | "a tiny bit more"
        | "slightly more" => Some(Parsed::Repeat { half: true }),
        _ => None,
    }
}

fn parse_scroll(s: &str) -> Option<Parsed> {
    match s {
        "page down" => return keys(&[], PGDN, "page down", true),
        "page up" => return keys(&[], PGUP, "page up", true),
        _ => {}
    }
    let rest = s.strip_prefix("scroll")?;
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None; // "scrolling ..."
    }
    let mut down: Option<bool> = None;
    let mut notches = 5;
    let mut all_the_way = false;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let mut i = 0;
    while i < words.len() {
        let two = words.get(i + 1).map(|w| format!("{} {}", words[i], w));
        let three = words.get(i + 2).and_then(|w3| two.as_ref().map(|t| format!("{} {}", t, w3)));
        match three.as_deref() {
            Some("all the way") => {
                all_the_way = true;
                i += 3;
                continue;
            }
            Some("a little bit") | Some("a tiny bit") => {
                notches = 2;
                i += 3;
                continue;
            }
            _ => {}
        }
        match two.as_deref() {
            Some("a bit") | Some("a little") | Some("little bit") => {
                notches = 2;
                i += 2;
                continue;
            }
            Some("a lot") | Some("way down") => {
                notches = 12;
                if two.as_deref() == Some("way down") {
                    down = Some(true);
                }
                i += 2;
                continue;
            }
            Some("way up") => {
                notches = 12;
                down = Some(false);
                i += 2;
                continue;
            }
            _ => {}
        }
        match words[i] {
            "down" | "downwards" | "lower" => down = Some(true),
            "up" | "upwards" => down = Some(false),
            "top" => {
                down = Some(false);
                all_the_way = true;
            }
            "bottom" => {
                down = Some(true);
                all_the_way = true;
            }
            "end" => {
                down = Some(true);
                all_the_way = true;
            }
            // "to the water" was "to the bottom" (22 Dec), and "to the stop" is "to the top"
            "water" | "button" | "bottle" | "butter" | "border" | "bottoms" | "boredom" | "botham"
                if i > 0 && matches!(words[i - 1], "the" | "to") && down != Some(false) =>
            {
                down = Some(true);
                all_the_way = true;
            }
            "stop" | "tap" | "talk" | "tops" | "tub" if i > 0 && matches!(words[i - 1], "the" | "to") && down != Some(true) => {
                down = Some(false);
                all_the_way = true;
            }
            "start" | "beginning" => {
                down = Some(false);
                all_the_way = true;
            }
            "slightly" | "bit" | "little" => notches = 2,
            "more" | "further" => notches = notches.max(5),
            "lots" | "much" => notches = 12,
            "the" | "page" | "this" | "it" | "to" | "a" | "of" | "on" | "screen" | "window" | "very" | "back"
            | "right" | "please" => {}
            _ => return None,
        }
        i += 1;
    }
    let down = down.unwrap_or(true);
    if all_the_way {
        return to_end(down);
    }
    let notches = if down { notches } else { -notches };
    Some(Parsed::Do {
        act: Act::Scroll(notches),
        label: if down { "scroll down" } else { "scroll up" }.into(),
        repeatable: true,
    })
}

fn key_token(t: &str) -> Option<(u16, bool)> {
    // (virtual key, is a modifier)
    let k = match t {
        "ctrl" | "control" | "ctl" | "command" | "cmd" => return Some((CTRL, true)),
        "shift" => return Some((SHIFT, true)),
        "alt" | "option" => return Some((ALT, true)),
        "windows" | "win" | "super" | "start" => return Some((WIN, true)),
        "escape" | "esc" => ESC,
        "tab" => TAB,
        "space" | "spacebar" => SPACE,
        "backspace" => BACKSPACE,
        "delete" | "del" => DELETE,
        "insert" => INSERT,
        "home" => HOME,
        "end" => END,
        "pageup" => PGUP,
        "pagedown" => PGDN,
        "up" | "uparrow" => UP,
        "down" | "downarrow" => DOWN,
        "left" | "leftarrow" => LEFT,
        "right" | "rightarrow" => RIGHT,
        "enter" | "return" => ENTER,
        "plus" | "equals" => PLUS,
        "minus" | "dash" | "hyphen" => MINUS,
        _ => {
            if t.len() == 1 {
                let c = t.as_bytes()[0];
                if c.is_ascii_lowercase() {
                    return Some(((c - b'a' + 0x41) as u16, false));
                }
                if c.is_ascii_digit() {
                    return Some(((c - b'0' + 0x30) as u16, false));
                }
                return None;
            }
            if let Some(n) = t.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
                if (1..=12).contains(&n) {
                    return Some((F1 + n - 1, false));
                }
            }
            return None;
        }
    };
    Some((k, false))
}

fn count_word(w: &str) -> Option<u32> {
    match w {
        "once" => Some(1),
        "twice" => Some(2),
        "thrice" => Some(3),
        _ => None,
    }
}

fn number_word(w: &str) -> Option<u32> {
    match w {
        "one" => Some(1),
        "two" => Some(2),
        "three" => Some(3),
        "four" => Some(4),
        "five" => Some(5),
        "six" => Some(6),
        "seven" => Some(7),
        "eight" => Some(8),
        "nine" => Some(9),
        "ten" => Some(10),
        _ => w.parse::<u32>().ok().filter(|n| (1..=20).contains(n)),
    }
}

/// "press ctrl shift t", "hit escape twice", "press the down arrow 3 times", "press f5"
fn parse_press(s: &str) -> Option<Parsed> {
    let rest = match ["press ", "hit ", "push "].iter().find_map(|p| s.strip_prefix(p)) {
        Some(r) => r,
        None if s.starts_with("backspace") => s, // "backspace twice"
        None => return None,
    };
    if rest.contains("button") {
        return None; // "press the Save button" is a control on screen
    }
    let mut r = format!(" {} ", rest);
    for (from, to) in [
        (" page up ", " pageup "),
        (" page down ", " pagedown "),
        (" up arrow ", " uparrow "),
        (" down arrow ", " downarrow "),
        (" left arrow ", " leftarrow "),
        (" right arrow ", " rightarrow "),
        (" arrow up ", " uparrow "),
        (" arrow down ", " downarrow "),
        (" arrow left ", " leftarrow "),
        (" arrow right ", " rightarrow "),
        (" space bar ", " spacebar "),
        (" back space ", " backspace "),
        (" the ", " "),
        (" key ", " "),
        (" keys ", " "),
        (" and ", " "),
        (" plus ", " + "),
    ] {
        while r.contains(from) {
            r = r.replacen(from, to, 1);
        }
    }
    let mut toks: Vec<String> = r.replace('+', " ").split_whitespace().map(str::to_string).collect();
    // how many times
    let mut times = 1u32;
    if let Some(last) = toks.last().cloned() {
        if let Some(n) = count_word(&last) {
            times = n;
            toks.pop();
        } else if last == "times" || last == "time" {
            toks.pop();
            let n = toks.pop().and_then(|w| number_word(&w))?;
            times = n;
        }
    }
    // "f 5" -> "f5"
    let mut merged: Vec<String> = Vec::new();
    for t in toks {
        if let Some(prev) = merged.last() {
            if prev == "f" && t.parse::<u16>().is_ok() {
                let joined = format!("f{}", t);
                merged.pop();
                merged.push(joined);
                continue;
            }
        }
        merged.push(t);
    }
    let mut mods: Vec<u16> = Vec::new();
    let mut key: Option<u16> = None;
    for t in &merged {
        let (vk, is_mod) = key_token(t)?;
        if is_mod {
            if !mods.contains(&vk) {
                mods.push(vk);
            }
        } else if key.is_some() {
            return None; // one key per shortcut
        } else {
            key = Some(vk);
        }
    }
    // "press the Windows key", "press alt": Windows or Alt on its own (Start menu, menu bar)
    let key = match key {
        Some(k) => k,
        None if mods == [WIN] || mods == [ALT] => mods.pop().unwrap(),
        None => return None,
    };
    if mods.contains(&ALT) && key == F1 + 3 {
        return Some(Parsed::Refused("I won't press Alt F4 by voice, lad. Say close and the app's name instead."));
    }
    if mods.contains(&CTRL) && mods.contains(&ALT) && key == DELETE {
        return Some(Parsed::Refused("Windows doesn't let any app press Control Alt Delete, lad."));
    }
    if mods.is_empty() && key == ENTER && times == 1 {
        return None; // "press enter" keeps its own handler
    }
    let mut label = merged.join("+");
    if times > 1 {
        label = format!("{} x{}", label, times);
    }
    Some(Parsed::Do { act: Act::Keys(Combo { mods, key }, times.min(20)), label: format!("press {}", label), repeatable: true })
}

/// The last repeatable instant command, for "again" / "a little more" within 15 s.
static LAST: Mutex<Option<(Act, String, Instant)>> = Mutex::new(None);
const REPEAT_WINDOW: Duration = Duration::from_secs(15);


/// Runs `text` if it is an instant command. Returns what was done, for the log, or the refusal to speak
/// as `Err`. `None`: not an instant command (or "again" with nothing recent to repeat).
pub fn run_instant(text: &str) -> Option<Result<String, String>> {
    let parsed = parse(text)?;
    let (act, label, repeatable) = match parsed {
        Parsed::Refused(msg) => return Some(Err(msg.to_string())),
        Parsed::Do { act, .. } if touches_files(&act) && crate::files::is_file_window(crate::screen::foreground().0) => {
            return Some(Err("In File Explorer, say copy, paste or delete these files, lad, and I'll ask first.".into()));
        }
        Parsed::Do { act, label, repeatable } => (act, label, repeatable),
        Parsed::Repeat { half } => {
            let mut last = LAST.lock().unwrap();
            let (act, label, _) = last.as_ref().filter(|(_, _, at)| at.elapsed() < REPEAT_WINDOW)?.clone();
            let act = match (act, half) {
                (Act::Scroll(n), true) => Act::Scroll(if n.abs() >= 2 { n / 2 } else { n }),
                (a, _) => a,
            };
            *last = Some((act.clone(), label.clone(), Instant::now()));
            drop(last);
            perform(&act);
            return Some(Ok(if half { format!("{} a little more", label) } else { format!("{} again", label) }));
        }
    };
    perform(&act);
    if repeatable {
        *LAST.lock().unwrap() = Some((act, label.clone(), Instant::now()));
    }
    Some(Ok(label))
}

fn is_extended(vk: u16) -> bool {
    matches!(vk, PGUP | PGDN | END | HOME | LEFT | UP | RIGHT | DOWN | INSERT | DELETE | WIN)
}

fn key_input(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk as _, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn mouse_input(flags: u32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data as _, dwFlags: flags as _, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn send(inputs: &[INPUT]) {
    if cfg!(test) || inputs.is_empty() {
        return; // tests never press keys on the user's desktop
    }
    unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    }
}

/// Presses `c` once: modifiers down, key down and up, modifiers up in reverse order.
pub fn press_combo(c: &Combo) {
    let mut v: Vec<INPUT> = Vec::with_capacity(c.mods.len() * 2 + 2);
    for m in &c.mods {
        v.push(key_input(*m, false));
    }
    v.push(key_input(c.key, false));
    v.push(key_input(c.key, true));
    for m in c.mods.iter().rev() {
        v.push(key_input(*m, true));
    }
    send(&v);
}

/// Waits (up to 600 ms) until the user lets go of Ctrl/Shift/Alt/Win, so a held key does not join the combo.
fn wait_modifiers_released() {
    if cfg!(test) {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < deadline {
        let held = [CTRL, SHIFT, ALT, WIN, 0x5C]
            .iter()
            .any(|vk| unsafe { GetAsyncKeyState(*vk as i32) } as u16 & 0x8000 != 0);
        if !held {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A shortcut written like "ctrl+l", "alt+left", "enter" or "ctrl shift t", for the screen agent. Alt+F4 and
/// Ctrl+Alt+Delete are refused, as by voice.
pub fn combo_from_spec(spec: &str) -> Result<Combo, String> {
    let low = spec.to_lowercase().replace(['+', '-', ','], " ");
    let mut mods: Vec<u16> = Vec::new();
    let mut key: Option<u16> = None;
    for t in low.split_whitespace() {
        let t = match t {
            "page" => continue,
            "up" if key.is_none() && low.contains("page up") => "pageup",
            "down" if key.is_none() && low.contains("page down") => "pagedown",
            _ => t,
        };
        let (vk, is_mod) = key_token(t).ok_or_else(|| format!("unknown key {}", t))?;
        if is_mod {
            if !mods.contains(&vk) {
                mods.push(vk);
            }
        } else if key.replace(vk).is_some() {
            return Err(format!("more than one key in {}", spec));
        }
    }
    let key = match key {
        Some(k) => k,
        // "ctrl" alone, "win": the last modifier is the key
        None => mods.pop().ok_or_else(|| "no key given".to_string())?,
    };
    if key == F1 + 3 && mods.contains(&ALT) {
        return Err("Alt+F4 is not pressed by Mimir".into());
    }
    if key == DELETE && mods.contains(&CTRL) && mods.contains(&ALT) {
        return Err("Windows doesn't let any app press Control Alt Delete".into());
    }
    Ok(combo(&mods, key))
}

/// Types `text` into whatever has the keyboard, as characters (any language); a new line is Enter.
pub fn type_text(text: &str) {
    wait_modifiers_released();
    let mut v: Vec<INPUT> = Vec::new();
    for ch in text.chars() {
        if ch == '\n' {
            v.push(key_input(ENTER, false));
            v.push(key_input(ENTER, true));
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf).iter() {
            for up in [false, true] {
                v.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: 0,
                            wScan: *unit,
                            dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
        }
    }
    // in pieces: some apps drop characters from one very long burst
    for chunk in v.chunks(64) {
        send(chunk);
        if !cfg!(test) {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

/// "scroll down", "page up", "go to the top": the page moves, so numbers drawn over it must be drawn again.
pub fn moves_the_page(text: &str) -> bool {
    match parse(text) {
        Some(Parsed::Do { act: Act::Scroll(_), .. }) => true,
        Some(Parsed::Do { label, .. }) => label.contains("page") && !label.contains("tab"),
        _ => false,
    }
}

/// The mouse pointer, in the calling thread's pixels.
pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// The user's mouse while Mimir has it.
#[derive(Clone, Copy, Default)]
struct Lent {
    /// `MouseBack`s that are open
    held: u32,
    home: (i32, i32),
    /// Where Mimir put it last
    left: Option<(i32, i32)>,
}

thread_local! {
    static LENT: std::cell::Cell<Lent> = const { std::cell::Cell::new(Lent { held: 0, home: (0, 0), left: None }) };
}

/// A click needs the user's own mouse for a moment. It goes back to where it was when this is dropped, unless the user has
/// moved it since. One inside another counts as one: the screen agent keeps the mouse until it is done, as some menus
/// close when it leaves them.
pub struct MouseBack;

impl MouseBack {
    pub fn new() -> Self {
        let l = LENT.get();
        LENT.set(if l.held == 0 { Lent { held: 1, home: cursor_pos(), left: None } } else { Lent { held: l.held + 1, ..l } });
        MouseBack
    }
}

impl Drop for MouseBack {
    fn drop(&mut self) {
        let l = LENT.get();
        LENT.set(Lent { held: l.held.saturating_sub(1), ..l });
        if l.held > 1 || cfg!(test) {
            return;
        }
        if let Some((x, y)) = l.left {
            let (cx, cy) = cursor_pos();
            if (cx - x).abs() <= 48 && (cy - y).abs() <= 48 {
                unsafe { SetCursorPos(l.home.0, l.home.1) };
            }
        }
    }
}

fn take_mouse_to(x: i32, y: i32) {
    unsafe { SetCursorPos(x, y) };
    LENT.set(Lent { left: Some((x, y)), ..LENT.get() });
}

/// Clicks at (x, y), and gives the mouse back.
pub fn click_at(x: i32, y: i32, kind: ClickKind) {
    if cfg!(test) {
        return;
    }
    let _mouse = MouseBack::new();
    crate::pointer::go_to(x, y);
    wait_modifiers_released();
    take_mouse_to(x, y);
    std::thread::sleep(Duration::from_millis(40));
    perform(&Act::Click(kind));
    // a program looks where the mouse is when the click reaches it
    std::thread::sleep(Duration::from_millis(130));
}

/// Wheel notches over (x, y): positive scrolls down.
pub fn scroll_at(x: i32, y: i32, notches: i32) {
    if cfg!(test) {
        return;
    }
    let _mouse = MouseBack::new();
    crate::pointer::go_to(x, y);
    take_mouse_to(x, y);
    std::thread::sleep(Duration::from_millis(30));
    perform(&Act::Scroll(notches));
    std::thread::sleep(Duration::from_millis(100));
}

/// The class of window `hwnd` ("CabinetWClass" is File Explorer).
pub fn class_name(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd as _, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn window_op(op: WinOp) {
    if cfg!(test) {
        return;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return;
    }
    // The desktop and the taskbar are not windows to minimise
    if matches!(class_name(hwnd as isize).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
        return;
    }
    let cmd = match op {
        WinOp::Minimize => SW_MINIMIZE,
        WinOp::Maximize => SW_MAXIMIZE,
        WinOp::Restore => SW_RESTORE,
    };
    // Async: an app that hangs cannot hold Mimir up
    unsafe { ShowWindowAsync(hwnd, cmd) };
}

/// Deletes, cuts or pastes: in File Explorer those act on files, which are only touched after a yes.
fn touches_files(act: &Act) -> bool {
    let risky = |c: &Combo| c.key == DELETE || (c.mods == [CTRL] && (c.key == 0x58 || c.key == 0x56));
    match act {
        Act::Keys(c, _) => risky(c),
        Act::Seq(cs) => cs.iter().any(risky),
        _ => false,
    }
}

pub fn perform(act: &Act) {
    wait_modifiers_released();
    match act {
        Act::Keys(c, times) => {
            for i in 0..*times {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(40));
                }
                press_combo(c);
            }
        }
        Act::Seq(combos) => {
            for (i, c) in combos.iter().enumerate() {
                if i > 0 && !cfg!(test) {
                    std::thread::sleep(Duration::from_millis(60));
                }
                press_combo(c);
            }
        }
        Act::Window(op) => window_op(*op),
        Act::Scroll(n) if n.unsigned_abs() > 24 => {
            // All the way: five notches an event, 8 ms apart (200 notches in about 0.3 s)
            let step = if *n > 0 { -600 } else { 600 };
            for i in 0..n.unsigned_abs().div_ceil(5) {
                if i > 0 && !cfg!(test) {
                    std::thread::sleep(Duration::from_millis(8));
                }
                send(&[mouse_input(MOUSEEVENTF_WHEEL as u32, step)]);
            }
        }
        Act::Scroll(n) => {
            // One notch per event with a short gap: apps with smooth scrolling take every notch
            let step = if *n > 0 { -120 } else { 120 };
            for i in 0..n.unsigned_abs() {
                if i > 0 && !cfg!(test) {
                    std::thread::sleep(Duration::from_millis(12));
                }
                send(&[mouse_input(MOUSEEVENTF_WHEEL as u32, step)]);
            }
        }
        Act::Click(kind) => {
            crate::pointer::press(*kind);
            let (down, up) = match kind {
                ClickKind::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                ClickKind::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            };
            let clicks = if *kind == ClickKind::Double { 2 } else { 1 };
            for i in 0..clicks {
                if i > 0 && !cfg!(test) {
                    std::thread::sleep(Duration::from_millis(60));
                }
                send(&[mouse_input(down as u32, 0), mouse_input(up as u32, 0)]);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Clipboard

/// The clipboard's text, if it holds text.
pub fn clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if !open_clipboard() {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let mut out = None;
        if !h.is_null() {
            let p = GlobalLock(h as _) as *const u16;
            if !p.is_null() {
                let mut len = 0usize;
                while *p.add(len) != 0 && len < 4_000_000 {
                    len += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                GlobalUnlock(h as _);
            }
        }
        CloseClipboard();
        out
    }
}

fn open_clipboard() -> bool {
    // Another app can hold the clipboard for a moment
    for _ in 0..10 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    false
}

/// The files on the clipboard (a File Explorer copy or cut), and whether they were cut, so a paste moves
/// them.
pub fn clipboard_files() -> Option<(Vec<String>, bool)> {
    const CF_HDROP: u32 = 15;
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 || !open_clipboard() {
            return None;
        }
        let mut files = Vec::new();
        let h = GetClipboardData(CF_HDROP);
        if !h.is_null() {
            let n = DragQueryFileW(h as _, u32::MAX, std::ptr::null_mut(), 0);
            for i in 0..n.min(100_000) {
                let len = DragQueryFileW(h as _, i, std::ptr::null_mut(), 0);
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(h as _, i, buf.as_mut_ptr(), buf.len() as u32);
                files.push(String::from_utf16_lossy(&buf[..got as usize]));
            }
        }
        // Explorer marks a cut with DROPEFFECT_MOVE (2); a copy is 5 (copy + link)
        let name: Vec<u16> = "Preferred DropEffect\0".encode_utf16().collect();
        let fmt = RegisterClipboardFormatW(name.as_ptr());
        let mut cut = false;
        if fmt != 0 && IsClipboardFormatAvailable(fmt) != 0 {
            let e = GetClipboardData(fmt);
            if !e.is_null() {
                let p = GlobalLock(e as _) as *const u32;
                if !p.is_null() {
                    cut = *p & 2 != 0 && *p & 1 == 0;
                    GlobalUnlock(e as _);
                }
            }
        }
        CloseClipboard();
        (!files.is_empty()).then_some((files, cut))
    }
}

/// Puts `text` on the clipboard (None empties it).
pub fn set_clipboard_text(text: Option<&str>) -> bool {
    unsafe {
        if !open_clipboard() {
            return false;
        }
        EmptyClipboard();
        let mut ok = true;
        if let Some(t) = text {
            let wide: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = wide.len() * 2;
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
            ok = !h.is_null();
            if ok {
                let p = GlobalLock(h) as *mut u16;
                if p.is_null() {
                    ok = false;
                } else {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                    GlobalUnlock(h);
                    ok = !SetClipboardData(CF_UNICODETEXT, h as _).is_null();
                }
            }
        }
        CloseClipboard();
        ok
    }
}

/// The text selected in the app in front: Ctrl+C, read the clipboard, then put back what it held before
/// (text is restored; an empty clipboard stays empty; a picture that was there cannot be put back).
pub fn grab_selection() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let before_seq = unsafe { GetClipboardSequenceNumber() };
    let had_formats = unsafe { CountClipboardFormats() } > 0;
    let old_text = clipboard_text();
    wait_modifiers_released();
    press_combo(&combo(&[CTRL], 0x43));
    let deadline = Instant::now() + Duration::from_millis(700);
    let mut changed = false;
    while Instant::now() < deadline {
        if unsafe { GetClipboardSequenceNumber() } != before_seq {
            changed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if !changed {
        return None; // nothing selected, or the app does not copy text
    }
    std::thread::sleep(Duration::from_millis(30)); // let delayed renders finish
    let copied = clipboard_text();
    match old_text {
        Some(t) => {
            set_clipboard_text(Some(&t));
        }
        None if !had_formats => {
            set_clipboard_text(None);
        }
        None => {}
    }
    copied.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(text: &str) -> Option<Act> {
        match parse(text)? {
            Parsed::Do { act, .. } => Some(act),
            _ => None,
        }
    }

    #[test]
    fn scrolls_and_amounts() {
        assert_eq!(act("Scroll down."), Some(Act::Scroll(5)));
        assert_eq!(act("Hey Mimir, can you scroll up a bit please?"), Some(Act::Scroll(-2)));
        assert_eq!(act("scroll the page down a lot"), Some(Act::Scroll(12)));
        assert_eq!(act("Scroll to the top."), Some(Act::Scroll(-TO_END)));
        assert_eq!(act("scroll all the way down"), Some(Act::Scroll(TO_END)));
        assert_eq!(act("page down"), Some(Act::Keys(combo(&[], PGDN), 1)));
        assert_eq!(act("scroll down to the comments"), None);
    }

    #[test]
    fn browser_and_editing_shortcuts() {
        assert_eq!(act("New tab."), Some(Act::Keys(combo(&[CTRL], 0x54), 1)));
        assert_eq!(act("close this tab"), Some(Act::Keys(combo(&[CTRL], 0x57), 1)));
        assert_eq!(act("Go back."), Some(Act::Keys(combo(&[ALT], LEFT), 1)));
        assert_eq!(act("Undo that."), Some(Act::Keys(combo(&[CTRL], 0x5A), 1)));
        assert_eq!(act("Zoom in."), Some(Act::Keys(combo(&[CTRL], PLUS), 1)));
        assert_eq!(act("reopen the closed tab"), Some(Act::Keys(combo(&[CTRL, SHIFT], 0x54), 1)));
        assert_eq!(act("Click."), Some(Act::Click(ClickKind::Left)));
        assert_eq!(act("right click"), Some(Act::Click(ClickKind::Right)));
    }

    #[test]
    fn press_shortcuts() {
        assert_eq!(act("Press Ctrl+Shift+T."), Some(Act::Keys(combo(&[CTRL, SHIFT], 0x54), 1)));
        assert_eq!(act("press control c"), Some(Act::Keys(combo(&[CTRL], 0x43), 1)));
        assert_eq!(act("hit escape twice"), Some(Act::Keys(combo(&[], ESC), 2)));
        assert_eq!(act("press the down arrow 3 times"), Some(Act::Keys(combo(&[], DOWN), 3)));
        assert_eq!(act("press F 5"), Some(Act::Keys(combo(&[], 0x74), 1)));
        assert_eq!(act("press f11"), Some(Act::Keys(combo(&[], 0x7A), 1)));
        assert_eq!(act("press the save button"), None);
        assert_eq!(act("press play"), None);
        assert_eq!(act("press enter"), None);
        assert_eq!(act("press control"), None);
        assert!(matches!(parse("press alt f4"), Some(Parsed::Refused(_))));
    }

    #[test]
    fn paste_and_select_as_said_on_21_dec() {
        let label = |t: &str| match parse(t) {
            Some(Parsed::Do { label, .. }) => label,
            other => format!("{:?}", other),
        };
        assert_eq!(label("Paste the text here."), "paste");
        assert_eq!(label("paste it in the text box"), "paste");
        assert_eq!(label("paste what I copied"), "paste");
        assert_eq!(label("select the text on my window."), "select all");
        assert_eq!(label("select all this text"), "select all");
        assert_eq!(label("select everything"), "select all");
        assert_eq!(parse("select this"), None);
        assert_eq!(parse("select the first file"), None);
        assert_eq!(parse("paste the file into my downloads folder"), None);
    }

    #[test]
    fn text_box_commands() {
        let clear = Some(Act::Seq(vec![combo(&[CTRL], 0x41), combo(&[], DELETE)]));
        assert_eq!(act("Remove everything from the text mode."), clear);
        assert_eq!(act("Remove everything from the textbooks."), clear);
        assert_eq!(act("Backspace everything."), clear);
        assert_eq!(act("delete everything I wrote"), clear);
        assert_eq!(act("clear the text box"), clear);
        assert_eq!(act("copy everything I just wrote."), Some(Act::Seq(vec![combo(&[CTRL], 0x41), combo(&[CTRL], 0x43)])));
        assert_eq!(act("delete the last word"), Some(Act::Keys(combo(&[CTRL], BACKSPACE), 1)));
        assert_eq!(act("delete this"), Some(Act::Keys(combo(&[], DELETE), 1)));
        assert_eq!(act("backspace twice"), Some(Act::Keys(combo(&[], BACKSPACE), 2)));
        assert_eq!(act("copy that"), Some(Act::Keys(combo(&[CTRL], 0x43), 1)));
        assert_eq!(act("remove everything from my calendar"), None);
        assert_eq!(act("delete the meeting"), None);
    }

    #[test]
    fn page_ends_windows_and_the_windows_key() {
        assert_eq!(act("Scroll to the bottom."), Some(Act::Scroll(TO_END)));
        assert_eq!(act("Scroll to the bottom of the page."), Some(Act::Scroll(TO_END)));
        assert_eq!(act("First go to the bottom."), Some(Act::Scroll(TO_END)));
        assert_eq!(act("Let's scroll a bit up."), Some(Act::Scroll(-2)));
        assert_eq!(act("first tab"), Some(Act::Keys(combo(&[CTRL], 0x31), 1)));
        assert_eq!(act("Minimize button press."), Some(Act::Window(WinOp::Minimize)));
        assert_eq!(act("press the minimize button"), Some(Act::Window(WinOp::Minimize)));
        assert_eq!(act("maximize this window"), Some(Act::Window(WinOp::Maximize)));
        assert_eq!(act("minimize everything"), Some(Act::Keys(combo(&[WIN], 0x44), 1)));
        assert_eq!(act("Press Windows key."), Some(Act::Keys(combo(&[], WIN), 1)));
        assert_eq!(act("minimize the meeting notes"), None);
        assert_eq!(act("reopen the closed tab"), Some(Act::Keys(combo(&[CTRL, SHIFT], 0x54), 1)));
    }

    /// 22 and 23 Dec, neutral wording.
    #[test]
    fn misheard_ends_and_the_other_window() {
        for t in ["Scroll down to the water.", "scroll to the button", "Scroll down to the bottle", "scroll all the way to the border"] {
            assert_eq!(act(t), Some(Act::Scroll(TO_END)), "{}", t);
        }
        for t in ["Scroll up to the stop.", "scroll up to the talk", "scroll to the tap"] {
            assert_eq!(act(t), Some(Act::Scroll(-TO_END)), "{}", t);
        }
        assert_eq!(act("scroll down to the pictures"), None);
        let other = Some(Act::Keys(combo(&[ALT], TAB), 1));
        for t in [
            "Switch Applications.",
            "switch apps",
            "Switch between the two windows.",
            "Go to the other window.",
            "switch back to the last application",
            "There are only two applications open. Please switch.",
            "next window",
            "switch back",
        ] {
            assert_eq!(act(t), other, "{}", t);
        }
        for t in [
            "Is the other app running?",
            "I have two windows open",
            "open another app",
            "close the other window",
            "switch the light on",
            "switch to the other light",
            "close both windows",
            "change the song",
        ] {
            assert_ne!(act(t), other, "{}", t);
        }
    }

    #[test]
    fn chat_is_not_a_command() {
        for t in [
            "Who are you?",
            "Open Spotify",
            "pause",
            "turn the tube light off",
            "what did you just say",
            "can you go back to standby",
            "type hello world",
            "save my name as Alex",
        ] {
            assert_eq!(parse(t), None, "{}", t);
        }
    }

    #[test]
    fn repeat_needs_a_recent_command() {
        *LAST.lock().unwrap() = None;
        assert!(run_instant("again").is_none());
        assert!(matches!(run_instant("scroll down"), Some(Ok(_))));
        assert!(matches!(run_instant("a little more"), Some(Ok(_))));
        assert_eq!(LAST.lock().unwrap().as_ref().map(|(a, _, _)| a.clone()), Some(Act::Scroll(2)));
        *LAST.lock().unwrap() = None;
    }
}
