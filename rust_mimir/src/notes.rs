//! Notes about apps, in the user's own words: "note for Spotify: my playlist is called Chill", "remember for this
//! app that I use dark mode", "in Word, always use British spelling". While that app (or site) is in front, its
//! notes go along with what the chat, the screen questions and the screen agent ask the model.
//!
//! The idea comes from freefall's app notes. Kept in mimir_app_notes.json next to mimir.exe, and small, so a
//! request does not grow: 10 apps, 5 notes each, 200 characters a note.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

const MOST_APPS: usize = 10;
const MOST_NOTES: usize = 5;
const NOTE_LENGTH: usize = 200;

type Notes = BTreeMap<String, Vec<String>>;

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Called once at start-up with the folder mimir.exe runs from.
pub fn init(base: &std::path::Path) {
    let _ = PATH.set(base.join("mimir_app_notes.json"));
}

fn load() -> Notes {
    PATH.get()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn store(all: &Notes) -> Result<(), String> {
    let p = PATH.get().ok_or("app notes are not set up")?;
    let json = serde_json::to_string_pretty(all).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum App {
    /// "this app"
    Front,
    /// "this site", "this page": the site in the browser in front
    FrontSite,
    Named(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ask {
    Add { app: App, note: String },
    List(App),
    Forget { app: App, only_last: bool },
}

fn plain(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn app_named(s: &str) -> Option<App> {
    let mut n = plain(s);
    for lead in ["the ", "my "] {
        n = n.strip_prefix(lead).unwrap_or(&n).to_string();
    }
    match n.as_str() {
        "this app" | "this" | "this window" | "this program" | "this application" | "here" => return Some(App::Front),
        "this site" | "this page" | "this website" => return Some(App::FrontSite),
        _ => {}
    }
    for tail in [" app", " website", " site"] {
        n = n.strip_suffix(tail).unwrap_or(&n).to_string();
    }
    let n = match n.as_str() {
        "vs code" | "vscode" => "visual studio code".to_string(),
        _ => n,
    };
    let count = n.split(' ').count();
    // "what are my notes for tomorrow?" is the calendar's
    const NOT_APPS: &[&str] = &["today", "tomorrow", "tonight", "later", "me", "it", "that", "yesterday", "monday", "sunday", "school", "work"];
    (!n.is_empty() && count <= 4 && !NOT_APPS.contains(&n.as_str())).then_some(App::Named(n))
}

/// "Spotify: my playlist ...", "Spotify, my ...", "Spotify that my ...", "this app I use ..." -> app and note.
fn app_and_note(s: &str) -> Option<(App, String)> {
    let low = s.to_ascii_lowercase();
    let cut = [": ", ", ", ". ", " - ", " that ", " saying ", " to say "]
        .iter()
        .filter_map(|sep| low.find(sep).map(|i| (i, sep.len())))
        .min()
        .filter(|(i, _)| s[..*i].split_whitespace().count() <= 4);
    let (app, note) = match cut {
        Some((i, len)) => (&s[..i], &s[i + len..]),
        // no pause was written down: "this app I use dark mode"
        None => ["this app ", "this site ", "this page ", "this website "].iter().find(|p| low.starts_with(**p)).map(|p| s.split_at(p.len()))?,
    };
    let note = note.trim().trim_start_matches(|c: char| !c.is_alphanumeric());
    let note = if note.to_ascii_lowercase().starts_with("that ") { &note[5..] } else { note };
    (note.split_whitespace().count() >= 2).then(|| app_named(app).map(|a| (a, note.to_string())))?
}

/// A request about the notes for an app. `known`: whether a name is an app Mimir knows, for "in Word, always ...".
pub fn parse(text: &str, known: impl Fn(&str) -> bool) -> Option<Ask> {
    let t = crate::speech::strip_wake_words(text);
    let mut t = t.trim().trim_end_matches(['.', '!', '?', ' ']);
    for lead in ["please ", "can you ", "could you ", "okay ", "ok ", "now ", "and ", "also "] {
        if t.get(..lead.len()).is_some_and(|h| h.eq_ignore_ascii_case(lead)) {
            t = &t[lead.len()..];
        }
    }
    let low = t.to_ascii_lowercase();
    // "... note for X ...", "... notes for X"
    let hit = [" notes for ", " note for ", " notes about ", " note about "]
        .iter()
        .filter_map(|k| format!(" {}", low).find(k).map(|i| (i, i + k.len() - 1)))
        .min();
    if let Some((from, to)) = hit {
        let before: Vec<&str> = low[..from].split_whitespace().collect();
        let rest = &t[to..];
        if before.len() > 5 {
            return None;
        }
        let has = |ws: &[&str]| before.iter().any(|w| ws.contains(w));
        if has(&["forget", "delete", "remove", "clear", "erase"]) {
            return app_named(rest).map(|app| Ask::Forget { app, only_last: before.contains(&"last") });
        }
        if has(&["what", "whats", "what's", "read", "show", "tell", "list", "which", "any"]) || (before.is_empty() && low.starts_with("notes")) {
            return app_named(rest).map(Ask::List);
        }
        if before.is_empty() || has(&["add", "make", "take", "save", "write", "a", "new", "keep", "leave", "put"]) {
            return app_and_note(rest).map(|(app, note)| Ask::Add { app, note });
        }
        return None;
    }
    if low.starts_with("remember for ") {
        return app_and_note(&t["remember for ".len()..]).map(|(app, note)| Ask::Add { app, note });
    }
    // "for this app, remember that ..."
    if low.starts_with("for ") {
        let i = low.find(" remember ")?;
        let note = t[i + " remember ".len()..].trim();
        let note = if note.to_ascii_lowercase().starts_with("that ") { &note[5..] } else { note };
        let app = app_named(t[4..i].trim_end_matches([',', ' ']))?;
        return (note.split_whitespace().count() >= 2).then(|| Ask::Add { app, note: note.to_string() });
    }
    // "in Word, always use British spelling": only for an app Mimir knows
    if low.starts_with("in ") {
        let i = [" always ", " never "].iter().filter_map(|w| low.find(w)).min()?;
        let app = app_named(t[3..i].trim_end_matches([',', ' ']))?;
        let ok = match &app {
            App::Named(n) => known(n),
            _ => true,
        };
        let note = t[i..].trim();
        return (ok && note.split_whitespace().count() >= 3).then(|| Ask::Add { app, note: note.to_string() });
    }
    None
}

/// The app in front: its program ("chrome.exe") and its window title.
fn front() -> (String, String) {
    let (hwnd, title) = crate::screen::foreground();
    (crate::pc::exe_of(hwnd), title)
}

fn title_parts(title: &str) -> Vec<String> {
    title.replace(['\u{2014}', '\u{2013}'], "-").rsplit(" - ").take(2).map(plain).collect()
}

/// Whether the window belongs to `app`: its program, the app's name at the end of the title ("a.txt - Notepad"),
/// or a site's name just before the browser's ("... - YouTube - Brave").
fn fits(app: &str, exe: &str, title: &str) -> bool {
    let exe = plain(exe.trim_end_matches(".exe").trim_end_matches(".EXE"));
    let same = |a: &str| a.replace(' ', "") == app.replace(' ', "");
    same(&exe)
        || title_parts(title)
            .iter()
            .any(|p| same(p) || (p.split(' ').count() <= 4 && format!(" {} ", p).contains(&format!(" {} ", app))))
}

fn name_of(app: &App) -> Option<String> {
    let (exe, title) = front();
    let parts = title_parts(&title);
    match app {
        App::Named(n) => Some(n.clone()),
        App::FrontSite if parts.len() > 1 => parts.get(1).cloned(),
        _ => {
            let label = parts.first().filter(|p| !p.is_empty() && p.split(' ').count() <= 4).cloned();
            label.or_else(|| Some(plain(exe.trim_end_matches(".exe")))).filter(|n| !n.is_empty())
        }
    }
}

fn shown(app: &str) -> String {
    app.split(' ')
        .map(|w| w.chars().next().map_or(String::new(), |c| c.to_uppercase().collect::<String>() + &w[c.len_utf8()..]))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Carries out a request about the notes; the words are the reply.
pub fn handle(ask: Ask) -> String {
    let app = match &ask {
        Ask::Add { app, .. } | Ask::List(app) | Ask::Forget { app, .. } => name_of(app),
    };
    let Some(app) = app else {
        return "I can't tell which app that is, lad. Say its name.".into();
    };
    let mut all = load();
    // "word" and "Microsoft Word" are one app
    let key = all
        .keys()
        .find(|k| **k == app || format!(" {} ", k).contains(&format!(" {} ", app)))
        .cloned()
        .unwrap_or(app);
    let reply = match ask {
        Ask::List(_) => {
            return match all.get(&key).filter(|n| !n.is_empty()) {
                Some(n) => format!("For {}: {}.", shown(&key), n.join("; ")),
                None => format!("There are no notes for {} yet.", shown(&key)),
            }
        }
        Ask::Add { note, .. } => {
            if !all.contains_key(&key) && all.len() >= MOST_APPS {
                return format!("I've notes for {} apps already, lad. Say: forget the notes for one of them first.", MOST_APPS);
            }
            let notes = all.entry(key.clone()).or_default();
            let note: String = note.chars().take(NOTE_LENGTH).collect();
            notes.retain(|n| plain(n) != plain(&note));
            notes.push(note);
            if notes.len() > MOST_NOTES {
                notes.remove(0);
            }
            format!("Noted for {}.", shown(&key))
        }
        Ask::Forget { only_last, .. } => {
            let Some(notes) = all.get_mut(&key) else {
                return format!("There are no notes for {}, lad.", shown(&key));
            };
            if only_last {
                notes.pop();
            } else {
                notes.clear();
            }
            if notes.is_empty() {
                all.remove(&key);
            }
            format!("Forgot {} for {}.", if only_last { "the last note" } else { "the notes" }, shown(&key))
        }
    };
    match store(&all) {
        Ok(()) => reply,
        Err(e) => format!("I couldn't save that: {}.", e),
    }
}

/// The notes for the app in front, for a model's instructions; empty when there are none.
pub fn for_front() -> String {
    let all = load();
    if all.is_empty() {
        return String::new();
    }
    let (exe, title) = front();
    let notes: Vec<String> = all.iter().filter(|(app, _)| fits(app, &exe, &title)).flat_map(|(_, n)| n.clone()).collect();
    if notes.is_empty() {
        return String::new();
    }
    format!("\n{}'s own notes for the app in front (follow them where they fit): {}.", crate::personal::me(), notes.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_he_asks_about_notes() {
        let known = |n: &str| n == "word" || n == "spotify";
        let named = |s: &str| App::Named(s.into());
        let add = |app: App, note: &str| Some(Ask::Add { app, note: note.into() });
        for (t, want) in [
            ("Note for Spotify: my playlist is called Chill.", add(named("spotify"), "my playlist is called Chill")),
            ("Hey Mimir, add a note for VS Code, I use the dark theme", add(named("visual studio code"), "I use the dark theme")),
            ("Make a note for this app that I like big text.", add(App::Front, "I like big text")),
            ("Remember for this app that Ctrl K opens the search", add(App::Front, "Ctrl K opens the search")),
            ("For Brave, remember that I use three profiles.", add(named("brave"), "I use three profiles")),
            ("Remember for this site I am logged in as Alex", add(App::FrontSite, "I am logged in as Alex")),
            ("In Word, always use British spelling.", add(named("word"), "always use British spelling")),
            ("What are my notes for Spotify?", Some(Ask::List(named("spotify")))),
            ("Read the notes for this app", Some(Ask::List(App::Front))),
            ("Forget the notes for Spotify.", Some(Ask::Forget { app: named("spotify"), only_last: false })),
            ("Delete the last note for Word", Some(Ask::Forget { app: named("word"), only_last: true })),
        ] {
            assert_eq!(parse(t, known), want, "{}", t);
        }
        for t in [
            "In London it always rains.",
            "In the morning always wake me at six",
            "Remember that I like tea.",
            "What are my notes for tomorrow?",
            "Open Notepad and write a note for mom",
            "Play a song for me",
            "For now, remember nothing",
            "note for Spotify",
        ] {
            assert_eq!(parse(t, known), None, "{}", t);
        }
    }

    #[test]
    fn notes_belong_to_their_window() {
        for (app, exe, title) in [
            ("spotify", "Spotify.exe", "Tame Impala - Borderline"),
            ("word", "WINWORD.EXE", "Report.docx - Word"),
            ("youtube", "brave.exe", "Some video - YouTube - Brave"),
            ("brave", "brave.exe", "New Tab - Brave"),
            ("file explorer", "explorer.exe", "Downloads - File Explorer"),
            ("visual studio code", "Code.exe", "main.rs - Mimir - Visual Studio Code"),
        ] {
            assert!(fits(app, exe, title), "{} {}", app, title);
        }
        for (app, exe, title) in [
            ("word", "brave.exe", "The word of the day is a very long one - Wordly things to know - Brave"),
            ("spotify", "brave.exe", "New Tab - Brave"),
            ("youtube", "spotify.exe", "YouTube - Song - Artist"),
        ] {
            assert!(!fits(app, exe, title), "{} {}", app, title);
        }
    }
}
