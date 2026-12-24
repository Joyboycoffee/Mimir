//! What plays on this PC: next, previous, pause and play, through Windows' own media sessions (Spotify, a video in the
//! browser), and a reply that says what really happened. The media keys did not tell, so Mimir said "Skipping to the
//! next track" whether anything skipped or not; and one misheard word ("Previa song", 22 Dec) sent the request to the
//! chat model, which said it was "hitting the back button" and pressed nothing.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Next,
    Previous,
    Pause,
    Play,
    /// "Play pause": the other one of the two.
    Toggle,
}

/// What he named: "the song", "on Spotify", or "the video", "on YouTube".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Music,
    Video,
}

type Ask = (Cmd, Option<Kind>);

/// The words around a request that say nothing about it.
const LEAD: &[&str] = &[
    "i would like you to", "id like you to", "i d like you to", "let s", "i want you to", "i need you to", "i told you to", "i asked you to", "go ahead and",
    "i said", "can you", "could you", "would you", "will you", "you can", "you may", "try to", "lets", "please", "can", "could", "hey",
    "hi", "okay", "ok", "now", "just", "so", "um", "uh", "yeah", "yes", "also", "actually", "kindly", "mimir", "lad", "bro",
    "brother", "man", "you",
];
const TRAIL: &[&str] = &[
    "if you can", "on my computer", "on the computer", "on my pc", "on the pc", "on this pc", "for me", "right now", "real quick",
    "thank you", "can you", "will you", "would you", "please", "now", "thanks", "okay", "ok", "then", "quickly", "here", "there",
    "mimir", "lad", "bro", "brother", "man", "buddy", "already",
];
const ON_MUSIC: &[&str] = &["on spotify", "in spotify", "from spotify", "on the spotify", "on spotify app", "on the spotify app"];
const ON_VIDEO: &[&str] = &["on youtube", "in youtube", "from youtube", "on brave", "in brave", "in the browser", "on the browser"];

/// "song" -> music, "video" -> video, "one" -> either.
fn thing(w: &str) -> Option<Option<Kind>> {
    match w {
        "song" | "songs" | "track" | "tracks" | "music" | "tune" | "tunes" => Some(Some(Kind::Music)),
        "video" | "videos" | "clip" => Some(Some(Kind::Video)),
        "one" => Some(None),
        _ => None,
    }
}

/// What can be paused or played, without "the" and the like: "it", "the music", "the playback". None: something else.
fn object(w: &[&str]) -> Option<Option<Kind>> {
    let w = match w {
        ["the" | "this" | "that" | "my" | "some" | "a", rest @ ..] if !rest.is_empty() => rest,
        _ => w,
    };
    match w {
        ["it" | "this" | "that" | "playback" | "player" | "playing" | "audio" | "everything"] => Some(None),
        ["movie" | "film" | "youtube"] | ["music", "video"] => Some(Some(Kind::Video)),
        ["spotify"] => Some(Some(Kind::Music)),
        [t] if *t != "one" => thing(t),
        _ => None,
    }
}

fn is_next(w: &str) -> bool {
    matches!(w, "next" | "nex" | "nexts" | "necks" | "nest" | "text" | "nexus")
}

/// "previous" as speech-to-text writes it: "previa", "precious", "preview", "previews".
fn is_previous(w: &str) -> bool {
    matches!(w, "previous" | "prev" | "prior")
        || (w.len() >= 5 && ["pre", "pri", "per"].iter().any(|p| w.starts_with(p)) && crate::speech::edit_distance(w, "previous") <= 3)
}

/// "next song", "go to the next one", "skip this", "previous track", "play the song before".
fn step(w: &[&str]) -> Option<Ask> {
    const VERBS: &[&[&str]] = &[
        &["go", "back", "to"], &["skip", "ahead", "to"], &["move", "on", "to"], &["take", "me", "to"], &["go", "to"], &["skip", "to"],
        &["switch", "to"], &["change", "to"], &["jump", "to"], &["move", "to"], &["return", "to"], &["back", "to"], &["put", "on"],
        &["give", "me"], &["play"], &["start"], &["hit"], &["press"], &["bring", "back"], &["go"], &["do"], &["skip"],
    ];
    let verb = VERBS.iter().find(|v| w.starts_with(v) && w.len() > v.len()).copied().unwrap_or(&[]);
    let rest = &w[verb.len()..];
    let rest = match rest {
        ["the" | "my" | "a", r @ ..] => r,
        r => r,
    };
    let back = verb.contains(&"back") || verb == ["return", "to"];
    match rest {
        // "skip to the next", "play next", "next"; "go to the next ..." alone is half a sentence
        ["next"] if matches!(verb.first(), None | Some(&("play" | "skip" | "hit" | "press" | "start" | "put" | "give"))) => {
            return Some((Cmd::Next, None))
        }
        ["next", t] => {
            if let Some(kind) = thing(t) {
                return Some((Cmd::Next, kind));
            }
            // "next sung", "next trek": heard for "song" and "track"
            if ["son", "sung", "sang", "sun", "trek", "truck", "tracked"].contains(t) {
                return Some((Cmd::Next, Some(Kind::Music)));
            }
        }
        [n, t] if is_next(n) && *t != "one" => {
            if let Some(kind) = thing(t) {
                return Some((Cmd::Next, kind));
            }
        }
        ["previous"] => return Some((Cmd::Previous, None)),
        ["previous", "one"] => return Some((Cmd::Previous, None)),
        ["last", "one"] if back => return Some((Cmd::Previous, None)),
        [p, t] if *t != "one" && (is_previous(p) || *p == "last") => {
            if let Some(kind) = thing(t) {
                return Some((Cmd::Previous, kind));
            }
        }
        [t, "before"] | [t, "before", "it" | "this" | "that"] => {
            if let Some(kind) = thing(t) {
                return Some((Cmd::Previous, kind));
            }
        }
        _ => {}
    }
    match w {
        ["skip"] | ["skip", "it" | "this" | "that"] | ["go", "next"] => Some((Cmd::Next, None)),
        ["skip", t] | ["skip" | "change", "the" | "this" | "that", t] if thing(t).is_some() => Some((Cmd::Next, thing(t)?)),
        ["change", "song" | "track" | "music"] => Some((Cmd::Next, Some(Kind::Music))),
        ["another", t @ ("song" | "track" | "video")] => Some((Cmd::Next, thing(t)?)),
        ["play", "another", t] | ["play", "a", "different", t] | ["put", "on", "another", t] => Some((Cmd::Next, thing(t)?)),
        ["play", "something", "else"] | ["put", "on", "something", "else"] | ["put", "something", "else", "on"] => Some((Cmd::Next, None)),
        ["go", "back", "a" | "one", t] | ["back", "a" | "one", t] | ["one", t, "back"] | ["go", "one", t, "back"] if *t != "one" => {
            Some((Cmd::Previous, thing(t)?))
        }
        _ => None,
    }
}

fn pause_or_play(w: &[&str]) -> Option<Ask> {
    match w {
        ["play", "pause" | "pass"] | ["pause", "play"] | ["play", "and" | "or" | "slash", "pause" | "pass" | "paws"] | ["pause", "and" | "or", "play"] => {
            return Some((Cmd::Toggle, None))
        }
        ["toggle", rest @ ..] if matches!(rest, ["play" | "pause"]) || object(rest).is_some() => return Some((Cmd::Toggle, None)),
        ["pause"] | ["stop"] | ["stop", "playing"] => return Some((Cmd::Pause, None)),
        ["stop", "playing", rest @ ..] | ["pause", rest @ ..] => return object(rest).map(|k| (Cmd::Pause, k)),
        ["stop", rest @ ..] if rest != ["everything"] => return object(rest).map(|k| (Cmd::Pause, k)),
        // "pose the music", "pass the song"
        ["pose" | "paws" | "pulse" | "boss" | "bose" | "pores" | "pours" | "pour" | "pass" | "pauses" | "paused", "the", t @ ("music" | "song" | "video" | "playback")] => {
            return Some((Cmd::Pause, thing(t).flatten()))
        }
        ["music", "off"] | ["turn" | "switch" | "shut", "off", "the", "music"] | ["turn" | "switch" | "shut", "the", "music", "off"]
        | ["kill" | "cut" | "hold", "the", "music"] => return Some((Cmd::Pause, Some(Kind::Music))),
        ["play"] | ["resume"] | ["unpause"] | ["resume", "play"] | ["play", "resume"] | ["music", "on"] => return Some((Cmd::Play, None)),
        ["play", "something" | "anything"] => return Some((Cmd::Play, Some(Kind::Music))),
        ["start" | "keep" | "continue" | "resume", "playing"] => return Some((Cmd::Play, None)),
        ["turn" | "switch", "on", "the", "music"] | ["turn" | "switch", "the", "music", "on"] | ["put", "on", "some" | "the", "music"]
        | ["put", "on", "music"] | ["put", "some", "music", "on"] | ["put", "music", "on"] => return Some((Cmd::Play, Some(Kind::Music))),
        ["play" | "resume" | "unpause" | "continue" | "start", rest @ ..] => {
            // "play the music", "resume playing the video"; "start it" and "continue that" can be anything
            let rest = if let ["playing", r @ ..] = rest { r } else { rest };
            let vague = matches!(rest, ["it" | "this" | "that" | "everything" | "youtube" | "spotify" | "audio" | "player"]);
            if let Some(kind) = object(rest).filter(|_| !(vague && matches!(w[0], "continue" | "start"))) {
                return Some((Cmd::Play, kind));
            }
        }
        _ => {}
    }
    // "play some resume some music": he put himself right on the way
    let some_music = w.contains(&"music") || w.contains(&"song") || w.contains(&"songs");
    (some_music && w.contains(&"resume") && w.iter().all(|x| ["play", "playing", "resume", "some", "the", "my", "music", "song", "songs"].contains(x)))
        .then_some((Cmd::Play, Some(Kind::Music)))
}

/// What the whole sentence asks of the player; None when it is anything more or anything else.
pub fn parse(text: &str) -> Option<Ask> {
    let low: String = text.to_lowercase().chars().filter(|c| !matches!(c, '\'' | '’')).map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let all: Vec<&str> = low.split_whitespace().collect();
    if all.is_empty() || all.len() > 14 {
        return None;
    }
    let mut w = &all[..];
    let mut place = None;
    loop {
        let before = w.len();
        for l in LEAD {
            let l: Vec<&str> = l.split(' ').collect();
            if w.len() > l.len() && w.starts_with(&l) {
                w = &w[l.len()..];
            }
        }
        for t in TRAIL {
            let t: Vec<&str> = t.split(' ').collect();
            if w.len() > t.len() && w.ends_with(&t) {
                w = &w[..w.len() - t.len()];
            }
        }
        for (list, kind) in [(ON_MUSIC, Kind::Music), (ON_VIDEO, Kind::Video)] {
            for t in list {
                let t: Vec<&str> = t.split(' ').collect();
                if w.len() > t.len() && w.ends_with(&t) {
                    w = &w[..w.len() - t.len()];
                    place = Some(kind);
                }
            }
        }
        if w.len() == before {
            break;
        }
    }
    let (cmd, kind) = step(w).or_else(|| pause_or_play(w))?;
    // "play some music on YouTube" opens his music there
    if cmd == Cmd::Play && place == Some(Kind::Video) && kind == Some(Kind::Music) {
        return None;
    }
    Some((cmd, place.or(kind)))
}

/// What came of it: whether it worked, the words for it, and what plays now ("Starboy by The Weeknd").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub said: String,
    pub now: String,
    /// Nothing on this PC has played yet, so there was no player to ask.
    pub no_player: bool,
}

/// The title as it can be said: without "(feat. ...)" and "- Remastered 2011", and not in letters the voice cannot read.
fn sayable(title: &str) -> Option<String> {
    let end = [" (", " [", " - ", " | "].iter().filter_map(|p| title.find(p)).filter(|i| *i > 0).min().unwrap_or(title.len());
    let t = title[..end].trim();
    let latin = t.chars().all(|c| (c as u32) < 0x250) && t.chars().any(|c| c.is_alphabetic());
    (latin && t.chars().count() <= 48).then(|| t.to_string())
}

/// One player as Windows lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    app: String,
    playing: bool,
    /// The one Windows gives the media keys to.
    current: bool,
}

fn fits(app: &str, kind: Option<Kind>) -> bool {
    let music = app.to_lowercase().contains("spotify");
    kind.map_or(true, |k| (k == Kind::Music) == music)
}

/// The player he means: one that plays, else the one he named, else the one Windows would take.
fn choose(all: &[Seen], kind: Option<Kind>) -> Option<usize> {
    let find = |f: &dyn Fn(&Seen) -> bool| all.iter().position(f);
    find(&|s| s.playing && kind.is_some() && fits(&s.app, kind))
        .or_else(|| find(&|s| s.playing && s.current))
        .or_else(|| find(&|s| s.playing))
        .or_else(|| find(&|s| kind.is_some() && fits(&s.app, kind)))
        .or_else(|| find(&|s| s.current))
        .or_else(|| (!all.is_empty()).then_some(0))
}

/// "The song which is playing on YouTube right now, can you play it on Spotify?", "play this song on Spotify": the song of the
/// video that runs, not a search for these words (24 Dec: he resumed Spotify). What he hears after it may be the song itself.
pub fn same_on_spotify(text: &str) -> bool {
    let w: Vec<String> = text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect();
    let Some(at) = w.windows(2).position(|p| matches!(p[0].as_str(), "on" | "in") && p[1] == "spotify") else { return false };
    let said = format!(" {} ", w[..at].join(" "));
    let has = |list: &[&str]| list.iter().any(|p| said.contains(&format!(" {} ", p)));
    if !has(&["play", "put", "start", "open", "find", "resume", "continue"]) || has(&["dont", "don t", "pause", "stop", "why", "did"]) {
        return false;
    }
    let end = said.trim_end_matches(" now ").trim_end_matches(" right").trim_end_matches(" instead").trim();
    let points = ["it", "this", "that", "this one", "that one", "same", "same one", "same song", "same thing", "this song", "that song", "this track", "this music"]
        .iter()
        .any(|p| end.ends_with(&format!(" {}", p)));
    let from_video = has(&[
        "playing on youtube", "playing in youtube", "playing on brave", "playing in brave", "playing on the browser", "playing in the browser", "from youtube",
        "running on youtube", "in this video", "in the video", "of this video", "from this video",
    ]);
    let song = has(&["song", "track", "music", "one", "it", "that", "this"]);
    (from_video && song && (points || end.ends_with("youtube") || end.ends_with("video") || end.ends_with("brave") || end.ends_with("browser")))
        || ["this song", "that song", "same song", "this track", "this music"].iter().any(|p| end.ends_with(p))
}

/// What to look for in Spotify, from a video's title and its channel: "Someone - Song (Official Video) | Label" is
/// "Song by Someone".
pub fn song_of_video(title: &str, channel: &str) -> Option<String> {
    let cut = |t: &str, at: &[&str]| -> String {
        let low = t.to_ascii_lowercase();
        let end = at.iter().filter_map(|p| low.find(p)).filter(|i| *i > 0).min().unwrap_or(t.len());
        t[..end].trim().trim_matches(['"', '\'', '\u{201c}', '\u{201d}']).trim().to_string()
    };
    const NOISE: &[&str] = &[" (", " [", " | ", " ft.", " ft ", " feat", " official", " lyric", " full video", " #"];
    // "- YouTube" is the browser's
    let title = title.trim().trim_end_matches(" - YouTube").trim();
    let artist = channel.trim();
    let artist = artist.trim_end_matches(" - Topic").trim_end_matches("VEVO").trim();
    let song = match title.split_once(" - ").or_else(|| title.split_once(" \u{2013} ")) {
        // the channel says which half is the artist when it is in the second
        Some((a, b)) if !artist.is_empty() && cut(b, NOISE).eq_ignore_ascii_case(artist) => format!("{} by {}", cut(a, NOISE), artist),
        Some((a, b)) => format!("{} by {}", cut(b, NOISE), cut(a, &[" ft.", " feat", " (", " [", " x ", " & ", ", "])),
        None if channel.contains(" - Topic") || channel.ends_with("VEVO") => format!("{} by {}", cut(title, NOISE), artist),
        None => cut(title, NOISE),
    };
    let named = song.split(" by ").next().is_some_and(|t| !t.trim().is_empty());
    (named && !song.trim_end().ends_with(" by")).then(|| song.trim().to_string())
}

/// Messages for a moment when nobody talks: what was still under way when the answer was given ("Spotify won't play").
static LATER: Mutex<Vec<(Instant, String)>> = Mutex::new(Vec::new());

pub fn say_later(text: impl Into<String>) {
    let mut l = LATER.lock().unwrap_or_else(|e| e.into_inner());
    l.clear();
    l.push((Instant::now(), text.into()));
}

/// The message to say now; one older than a minute is no news any more.
pub fn take_later() -> Option<String> {
    let mut l = LATER.lock().unwrap_or_else(|e| e.into_inner());
    l.pop().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)).map(|(_, t)| t)
}

pub use live::{is_playing, run, spotify_play, spotify_state, video_track};

/// Whether something may be playing, for the thread that listens: it waits 0.3 s at most, and "maybe" is a yes.
pub fn may_be_playing() -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(is_playing()));
    rx.recv_timeout(Duration::from_millis(300)).unwrap_or(true)
}

#[cfg(test)]
mod live {
    //! Tests touch no player: every command works and says what it always said.
    use super::*;

    pub fn run(cmd: Cmd, _: Option<Kind>) -> Outcome {
        let said = match cmd {
            Cmd::Next => "Skipping to the next track.",
            Cmd::Previous => "Playing previous track.",
            Cmd::Pause => "Pausing playback.",
            Cmd::Play => "Resuming playback.",
            Cmd::Toggle => "Play or pause.",
        };
        Outcome { ok: true, said: said.into(), ..Default::default() }
    }

    pub fn is_playing() -> bool {
        false
    }

    pub fn spotify_state() -> (String, String) {
        ("NONE".into(), String::new())
    }

    pub fn spotify_play() -> Option<Outcome> {
        None
    }

    pub fn video_track() -> Option<(String, String)> {
        None
    }
}

#[cfg(not(test))]
use real as live;

/// The players themselves.
#[cfg_attr(test, allow(dead_code))]
mod real {
    use super::*;
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    /// Runs `f` with the players Windows lists (those whose app `wanted` accepts); None when Windows does not answer.
    pub(super) fn with_players<T: Send + 'static>(
        wanted: impl Fn(&str) -> bool + Send + 'static,
        f: impl FnOnce(Vec<(Session, Seen)>) -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let list = || -> windows::core::Result<Vec<(Session, Seen)>> {
                let manager = Manager::RequestAsync()?.get()?;
                let current = manager.GetCurrentSession().ok().and_then(|s| s.SourceAppUserModelId().ok()).map(|a| a.to_string());
                let mut out = Vec::new();
                for s in manager.GetSessions()? {
                    let app = s.SourceAppUserModelId().map(|a| a.to_string()).unwrap_or_default();
                    if wanted(&app) {
                        let seen = Seen { playing: plays(&s), current: current.as_ref() == Some(&app), app };
                        out.push((s, seen));
                    }
                }
                Ok(out)
            };
            if let Ok(all) = list() {
                let _ = tx.send(f(all));
            }
        });
        rx.recv_timeout(Duration::from_secs(12)).ok()
    }

    fn plays(s: &Session) -> bool {
        s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).is_ok_and(|p| p == Status::Playing)
    }

    /// Title and artist.
    fn track(s: &Session) -> (String, String) {
        s.TryGetMediaPropertiesAsync()
            .and_then(|a| a.get())
            .map(|p| (p.Title().unwrap_or_default().to_string(), p.Artist().unwrap_or_default().to_string()))
            .unwrap_or_default()
    }

    /// Seconds into the song.
    fn position(s: &Session) -> f64 {
        s.GetTimelineProperties().and_then(|t| t.Position()).map_or(-1.0, |p| p.Duration as f64 / 1e7)
    }

    fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
        let t0 = Instant::now();
        loop {
            if f() {
                return true;
            }
            if t0.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(90));
        }
    }

    fn named((title, artist): &(String, String)) -> String {
        if artist.is_empty() { title.clone() } else { format!("{} by {}", title, artist) }
    }

    fn done(ok: bool, said: impl Into<String>, s: &Session) -> Outcome {
        Outcome { ok, said: said.into(), now: named(&track(s)), no_player: false }
    }

    fn skip(s: &Session, app: &str, back: bool) -> Outcome {
        let before = track(s);
        let at = position(s);
        let press = || {
            let asked = if back { s.TrySkipPreviousAsync() } else { s.TrySkipNextAsync() };
            asked.and_then(|a| a.get()).unwrap_or(false)
        };
        let moved = |limit: u64| {
            wait_until(Duration::from_millis(limit), || {
                let now = track(s);
                !now.0.is_empty() && now != before
            })
        };
        let music = fits(app, Some(Kind::Music));
        // a video page loads anew, a song is there at once
        let limit = if music { 2200 } else { 4000 };
        let mut ok = if press() {
            // Spotify, some seconds into a song, starts it again first: a second press goes to the one before
            let again = back && music && !(0.0..3.0).contains(&at);
            moved(if again { 900 } else { limit }) || (again && press() && moved(limit))
        } else {
            // the player offers no such button: the key on the keyboard is the other way to ask
            crate::pc::tap_media(if back { Cmd::Previous } else { Cmd::Next });
            moved(limit)
        };
        // the same song twice in a row, or one on repeat: it went on when it is at its start again
        ok |= !back && at > 5.0 && (0.0..3.0).contains(&position(s)) && plays(s);
        let title = sayable(&track(s).0);
        let said = match (ok, back, title) {
            (true, false, Some(t)) => format!("Next up, {}.", t),
            (true, false, None) => "Next one's on, lad.".into(),
            (true, true, Some(t)) => format!("Back to {}.", t),
            (true, true, None) => "Back to the one before, lad.".into(),
            (false, false, _) => "It didn't skip, lad. Nothing seems to come after this one.".into(),
            (false, true, _) => "It didn't go back, lad. There's nothing before this one.".into(),
        };
        done(ok, said, s)
    }

    fn pause(all: &[(Session, Seen)], kind: Option<Kind>) -> Outcome {
        let playing: Vec<&(Session, Seen)> = all.iter().filter(|(_, s)| s.playing).collect();
        // "pause the song" with a video running too: only the song. "Pause": all of it
        let named: Vec<&(Session, Seen)> = playing.iter().copied().filter(|(_, s)| fits(&s.app, kind)).collect();
        let these = if named.is_empty() { playing } else { named };
        let Some((first, _)) = these.first() else {
            let Some((s, _)) = all.first() else {
                return Outcome { said: "Nothing's playing, lad.".into(), no_player: true, ..Default::default() };
            };
            return done(true, "It's paused already, lad.", s);
        };
        for (s, _) in &these {
            let _ = s.TryPauseAsync().and_then(|a| a.get());
        }
        let quiet = |limit: u64| wait_until(Duration::from_millis(limit), || !these.iter().any(|(s, _)| plays(s)));
        let mut ok = quiet(1500);
        if !ok && these.len() == 1 && these[0].1.current {
            crate::pc::tap_media(Cmd::Toggle); // it plays, so the key pauses
            ok = quiet(1000);
        }
        done(ok, if ok { "Paused." } else { "It won't pause, lad." }, first)
    }

    fn play(all: &[(Session, Seen)], kind: Option<Kind>) -> Outcome {
        let seen: Vec<Seen> = all.iter().map(|(_, s)| s.clone()).collect();
        // "play the music" with a video running: the music
        let named = kind.and_then(|_| seen.iter().position(|s| fits(&s.app, kind)));
        let Some(i) = named.or_else(|| choose(&seen, kind)) else {
            return Outcome { said: "Nothing has played yet, lad.".into(), no_player: true, ..Default::default() };
        };
        let (s, was) = &all[i];
        if was.playing {
            return done(true, "It's playing already, lad.", s);
        }
        let _ = s.TryPlayAsync().and_then(|a| a.get());
        let mut ok = wait_until(Duration::from_millis(2000), || plays(s));
        if !ok && was.current {
            crate::pc::tap_media(Cmd::Toggle); // it does not play, so the key plays
            ok = wait_until(Duration::from_millis(1200), || plays(s));
        }
        let said = match (ok, sayable(&track(s).0)) {
            (true, Some(t)) => format!("Playing {}.", t),
            (true, None) => "It's playing, lad.".into(),
            (false, _) => "The player won't start, lad.".into(),
        };
        done(ok, said, s)
    }

    pub(super) fn run_on(all: Vec<(Session, Seen)>, cmd: Cmd, kind: Option<Kind>) -> Outcome {
        let cmd = match cmd {
            Cmd::Toggle if all.iter().any(|(_, s)| s.playing) => Cmd::Pause,
            Cmd::Toggle => Cmd::Play,
            c => c,
        };
        match cmd {
            Cmd::Pause => pause(&all, kind),
            Cmd::Play => play(&all, kind),
            _ => {
                let seen: Vec<Seen> = all.iter().map(|(_, s)| s.clone()).collect();
                match choose(&seen, kind) {
                    Some(i) => skip(&all[i].0, &seen[i].app, cmd == Cmd::Previous),
                    None => Outcome { said: "Nothing's playing, lad.".into(), no_player: true, ..Default::default() },
                }
            }
        }
    }

    /// Does it and says how it went, a second or two later.
    pub fn run(cmd: Cmd, kind: Option<Kind>) -> Outcome {
        // VLC tells Windows nothing, but takes the key when it is in front
        if crate::pc::vlc_in_front() && !is_playing() {
            crate::pc::tap_media(if matches!(cmd, Cmd::Next | Cmd::Previous) { cmd } else { Cmd::Toggle });
            return Outcome { ok: true, said: "Pressed it in VLC.".into(), ..Default::default() };
        }
        let out = with_players(|_| true, move |all| run_on(all, cmd, kind)).unwrap_or_else(|| Outcome {
            said: "The player isn't answering, lad.".into(),
            ..Default::default()
        });
        crate::log(&format!("Media {:?} {:?}: {} ({})", cmd, kind, out.said, if out.now.is_empty() { "nothing" } else { &out.now }));
        out
    }

    pub fn is_playing() -> bool {
        with_players(|_| true, |all| all.iter().any(|(_, s)| s.playing)).unwrap_or(false)
    }

    /// Spotify's own player: "Playing", "Paused" ... ("NONE": it has none yet) and "Artist - Title".
    pub fn spotify_state() -> (String, String) {
        let seen = with_players(
            |app| fits(app, Some(Kind::Music)),
            |all| {
                all.first().map(|(s, seen)| {
                    let (title, artist) = track(s);
                    (if seen.playing { "Playing" } else { "Paused" }.to_string(), format!("{} - {}", artist, title))
                })
            },
        );
        seen.flatten().unwrap_or(("NONE".into(), String::new()))
    }

    /// Plays on Spotify's own player, never on a video in the browser. None: Spotify has no player yet.
    pub fn spotify_play() -> Option<Outcome> {
        with_players(
            |app| fits(app, Some(Kind::Music)),
            |all| (!all.is_empty()).then(|| play(&all, Some(Kind::Music))),
        )
        .flatten()
    }

    /// Title and channel of the video in the browser: the one that plays, else the one that was paused last.
    pub fn video_track() -> Option<(String, String)> {
        with_players(
            |app| !fits(app, Some(Kind::Music)),
            |all| {
                let seen: Vec<Seen> = all.iter().map(|(_, s)| s.clone()).collect();
                choose(&seen, None).map(|i| track(&all[i].0)).filter(|(t, _)| !t.trim().is_empty())
            },
        )
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(s: &str) -> Option<Cmd> {
        parse(s).map(|(c, _)| c)
    }

    #[test]
    fn the_song_of_the_video() {
        for s in [
            "The song which is playing on YouTube right now, can you play it on Spotify? Say you walk down the street and show me your hands.",
            "Play this song on Spotify.", "Can you play the song that's playing on YouTube on Spotify?", "play the same song on Spotify",
            "The music in this video, put it on Spotify.",
        ] {
            assert!(same_on_spotify(s), "{s}");
        }
        for s in [
            "Play starboy on Spotify.", "Resume playing on Spotify.", "Can you play some resume some music on Spotify?", "Pause YouTube and play believer on Spotify.",
            "open youtube and play music on Spotify", "Play some music on Spotify.", "What song is playing on Spotify?", "Play it.", "Open Spotify.",
            "play that girl on Spotify", "Next song on Spotify.", "Pause this song on Spotify.", "Did you play this song on Spotify?",
        ] {
            assert!(!same_on_spotify(s), "{s}");
        }
        for (t, c, want) in [
            ("The Weeknd - Blinding Lights (Official Video)", "TheWeekndVEVO", "Blinding Lights by The Weeknd"),
            ("Blinding Lights", "The Weeknd - Topic", "Blinding Lights by The Weeknd"),
            ("Lost in Time - Talha Anjum", "Talha Anjum", "Lost in Time by Talha Anjum"),
            ("Someone feat. Another - A Song [Official Audio] | A Label", "A Label", "A Song by Someone"),
            ("Believer lyrics", "Some Channel", "Believer"),
        ] {
            assert_eq!(song_of_video(t, c).as_deref(), Some(want), "{t}");
        }
        assert_eq!(song_of_video("  ", "x"), None);
    }

    /// What the video in the browser is, and what he would look for; plays nothing.
    #[test]
    #[ignore]
    fn live_video_track() {
        let seen = super::real::video_track();
        println!("{:?} -> {:?}", seen, seen.as_ref().and_then(|(t, c)| song_of_video(t, c)));
    }

    #[test]
    fn next_and_skip() {
        for s in [
            "Next.", "Next song.", "Next one please.", "next track", "Next song, please.", "skip this song", "Skip.", "skip it", "Skip the song.",
            "Play the next song.", "Go to the next song.", "go to the next one", "Can you skip this one?", "Skip to the next track please.",
            "Change the song.", "Play another song.", "Next video.", "Go to the next video.", "Play something else.", "text song", "Next sung.",
            "Can you please play the next one, bro?", "I said next song.", "Next song on Spotify.", "Play next.",
        ] {
            assert_eq!(cmd(s), Some(Cmd::Next), "{s}");
        }
    }

    #[test]
    fn the_one_before_also_when_misheard() {
        for s in [
            "Previous song.", "Previa song, please.", "precious song", "Preview song.", "previous", "Previous one.", "Play the previous song.",
            "Go back to the previous track.", "Go back a song.", "Play the last song.", "play the song before", "Go back to the last one.", "last song",
            "the song before this", "Can you play the previous one?", "Previous video.",
        ] {
            assert_eq!(cmd(s), Some(Cmd::Previous), "{s}");
        }
    }

    #[test]
    fn pause_and_play() {
        for s in [
            "Pause.", "Pause the music.", "Stop.", "Stop it.", "Stop the playback.", "Stop playing.", "pause the video", "Can you pause it, please?",
            "Stop the song.", "Music off.", "Turn off the music.", "Pose the music.", "Stop playing music.", "Pause this.", "Pause Spotify.",
        ] {
            assert_eq!(cmd(s), Some(Cmd::Pause), "{s}");
        }
        for s in [
            "Play.", "Can you play?", "Resume.", "Resume the music.", "Play music.", "Play some music.", "Continue playing.", "Play the video.", "Unpause it.",
            "Resume playing on Spotify.", "Can you play some resume some music on Spotify?", "Resume playback.", "Put on some music.", "Play it.", "Keep playing.",
        ] {
            assert_eq!(cmd(s), Some(Cmd::Play), "{s}");
        }
        for s in ["Play pause.", "Play and pass.", "Play and pause.", "pause or play"] {
            assert_eq!(cmd(s), Some(Cmd::Toggle), "{s}");
        }
        assert_eq!(parse("Pause the video."), Some((Cmd::Pause, Some(Kind::Video))));
        assert_eq!(parse("Next song."), Some((Cmd::Next, Some(Kind::Music))));
        assert_eq!(parse("resume on YouTube"), Some((Cmd::Play, Some(Kind::Video))));
        assert_eq!(parse("Next one."), Some((Cmd::Next, None)));
    }

    #[test]
    fn anything_more_is_not_for_the_player() {
        for s in [
            "And then next.", "see you on the next.", "Go to the next door.", "next tab", "Next page.", "go back", "Previous page.", "Next week.",
            "What's the next song?", "Play Starboy.", "Play the next episode of the show.", "Stop the timer.", "Stop everything.", "Skip the queue.",
            "Play some music on YouTube.", "Continue.", "Start it.", "I like this song.", "Stop talking.", "Preview the page.", "Precious one.",
            "Play my favourite song.", "Pause for a second and think.", "Text mom.", "The last one.", "Go to the next.", "Turn off the light.",
            "Play a baby, baby.", "",
        ] {
            assert_eq!(parse(s), None, "{s}");
        }
    }

    #[test]
    fn the_player_that_plays_is_meant() {
        let p = |app: &str, playing, current| Seen { app: app.into(), playing, current };
        let both = [p("Spotify.exe", false, false), p("Brave.X", true, true)];
        // "next song" while a video plays and Spotify is paused: what he hears
        assert_eq!(choose(&both, Some(Kind::Music)), Some(1));
        assert_eq!(choose(&[p("Brave.X", true, true), p("Spotify.exe", true, false)], Some(Kind::Music)), Some(1));
        assert_eq!(choose(&[p("Brave.X", true, true), p("Spotify.exe", true, false)], None), Some(0));
        // nothing plays: the one he names, else Windows' own choice
        assert_eq!(choose(&[p("Brave.X", false, true), p("Spotify.exe", false, false)], Some(Kind::Music)), Some(1));
        assert_eq!(choose(&[p("Spotify.exe", false, false), p("Brave.X", false, true)], None), Some(1));
        assert_eq!(choose(&[], None), None);
    }

    #[test]
    fn titles_are_said_short_or_not_at_all() {
        assert_eq!(sayable("Starboy (feat. Daft Punk)").as_deref(), Some("Starboy"));
        assert_eq!(sayable("Stand by Me - Remastered 2011").as_deref(), Some("Stand by Me"));
        assert_eq!(sayable("तेरे लिये"), None);
        assert_eq!(sayable(""), None);
    }

    #[test]
    fn a_late_message_is_said_once() {
        say_later("Spotify wouldn't play it.");
        assert_eq!(take_later().as_deref(), Some("Spotify wouldn't play it."));
        assert_eq!(take_later(), None);
    }

    /// The players Windows lists now. Reads only.
    #[test]
    #[ignore]
    fn live_players() {
        let t = Instant::now();
        println!("something plays: {:?} after {} ms", real::with_players(|_| true, |all| all.iter().any(|(_, s)| s.playing)), t.elapsed().as_millis());
        let t = Instant::now();
        let all = real::with_players(|_| true, |all| all.into_iter().map(|(_, s)| s).collect::<Vec<_>>());
        println!("{:?} in {:?}; Spotify {:?}", all, t.elapsed(), real::spotify_state());
    }

    /// MEDIA_DO ("next;previous;pause;play;toggle") on the players whose app name holds MEDIA_APP, a silent one made for it.
    #[test]
    #[ignore]
    fn live_media() {
        let app = std::env::var("MEDIA_APP").expect("MEDIA_APP");
        assert!(app.len() > 3 && !app.to_lowercase().contains("spotify") && !app.to_lowercase().contains("brave"));
        for what in std::env::var("MEDIA_DO").unwrap().split(';') {
            let cmd = parse(what).expect(what).0;
            let (app, t) = (app.clone(), Instant::now());
            let out = real::with_players(move |a| a.contains(&app), move |all| real::run_on(all, cmd, None));
            println!("{what}: {:?} in {:?}", out, t.elapsed());
        }
    }
}
