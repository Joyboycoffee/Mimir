//! Repairs for how speech-to-text mishears the words Mimir depends on: the wake word at the start of a
//! request ("Hey Mamayr.", "Hey my man,") and app names ("open anti-revity", "resume playing on spot").
//! Only text is rewritten here; audio, the wake-word model and transcription are untouched.

/// Levenshtein distance between two short ASCII words.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

const GREETINGS: &[&str] = &["hey", "hi", "hay", "hei", "hello", "okay", "ok"];

/// Real words that only look like a misheard "Mimir": "Hey mute my mic" is a command, not the wake word.
const NOT_MIMIR: &[&str] = &[
    "mute", "unmute", "mic", "mics", "microphone", "music", "media", "mode", "monitor", "max", "maximize",
    "maximise", "min", "minimize", "minimise", "minute", "minutes", "more", "make", "movie", "movies", "maps",
    "mail", "message", "messages", "meeting", "memory", "morning", "money", "mouse", "mobile", "mark", "mean",
    "open", "play", "pause", "stop", "start", "launch", "close", "turn", "set", "search", "type", "write",
    "tell", "show", "what", "who", "how", "why", "when", "where", "can", "could", "would", "will", "is", "are",
    "do", "does", "did", "the", "a", "an", "to", "on", "in", "it", "i", "you",
];

/// Does this one- or two-word name sound like "Mimir" ("mamayr", "my man", "memer", "nimir")?
fn sounds_like_mimir(words: &[&str], punctuated: bool) -> bool {
    if words.iter().any(|w| NOT_MIMIR.contains(w)) {
        return false;
    }
    let joined: String = words.concat();
    if !(3..=8).contains(&joined.len()) || !joined.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    let two_ms = joined.starts_with('m') && joined.matches('m').count() >= 2;
    // a looser match only when speech-to-text set the name off with punctuation ("Hey Nimir, ...", "MML?")
    two_ms || (punctuated && (edit_distance(&joined, "mimir") <= 2 || matches!(joined.as_str(), "mml" | "mimic" | "mimish" | "mimich")))
}

/// Strip one spoken wake word the fixed list in `brain::strip_wake_prefix` does not know:
/// "Hey Mamayr. ...", "Hey my man, ...", "MML? ...", or a bare "Hey, ...". `None` when the text does not start so.
pub fn strip_spoken_wake(text: &str) -> Option<String> {
    let t = text.trim_start();
    let lower = t.to_ascii_lowercase();
    let is_sep = |c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | ';' | '-');
    let rest_from = |pos: usize| -> String {
        let rest = lower[pos..].trim_start_matches(is_sep);
        t[t.len() - rest.len()..].to_string()
    };
    // "Hey Mimir" run together and heard as the photo app: "Immich, scroll down.", "Himmich, Skuldaun."
    for w in ["himmich", "immich", "hemich", "himich", "hemmich", "emmich", "immish", "himmish"] {
        if let Some(after) = lower.strip_prefix(w) {
            if after.starts_with([',', '.', '!', '?']) {
                return Some(rest_from(w.len()));
            }
        }
    }
    if let Some(after_mml) = lower.strip_prefix("mml") {
        if let Some(first) = after_mml.as_bytes().first() {
            if matches!(first, b'?' | b',' | b'.' | b'!') {
                return Some(rest_from(3));
            }
        }
    }
    let g = GREETINGS
        .iter()
        .find(|g| lower.starts_with(**g) && !lower[g.len()..].starts_with(|c: char| c.is_ascii_alphanumeric()))?;
    let bytes = lower.as_bytes();
    let is_punct = |b: u8| matches!(b, b',' | b'.' | b'!' | b'?' | b':' | b';');
    let mut i = g.len();
    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
    }
    // "Hey, open Spotify": the greeting was set off by punctuation, so it was said on its own
    let bare = i < bytes.len() && is_punct(bytes[i]);
    while i < bytes.len() && (bytes[i] == b' ' || is_punct(bytes[i])) {
        i += 1;
    }
    // the next one or two words, each ended by a space or punctuation
    let mut words: Vec<(usize, usize)> = Vec::new();
    while words.len() < 2 {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i == start || (i < bytes.len() && !matches!(bytes[i], b' ' | b',' | b'.' | b'!' | b'?' | b':' | b';')) {
            break; // digits, apostrophes ("Hey Mimir's ...") or nothing: not a plain name
        }
        words.push((start, i));
        if i < bytes.len() && bytes[i] != b' ' {
            break; // punctuation ends the name
        }
    }
    for n in 1..=words.len() {
        let end = words[n - 1].1;
        let punctuated = end < bytes.len() && bytes[end] != b' ';
        let ws: Vec<&str> = words[..n].iter().map(|&(s, e)| &lower[s..e]).collect();
        if sounds_like_mimir(&ws, punctuated) {
            return Some(rest_from(end));
        }
    }
    bare.then(|| rest_from(g.len()))
}

/// The request without the wake words in front of it, misheard ones included:
/// "Hey Mamayr. Hey Mamayr. Who did you call lazy?" -> "Who did you call lazy?".
/// Only for requests: an answer to "What should I type?" keeps a leading "Hey Mom, ...".
pub fn strip_wake_words(text: &str) -> String {
    let mut cur = crate::brain::strip_wake_prefix(text);
    for _ in 0..4 {
        match strip_spoken_wake(&cur) {
            Some(rest) if rest.len() < cur.len() => cur = crate::brain::strip_wake_prefix(&rest),
            _ => break,
        }
    }
    cur
}

const ANTI_WORDS: &[&str] = &["anti", "auntie", "aunty", "anty", "ante", "andy", "empty", "entity", "antique", "antic"];
const SPOTIFY_TOKENS: &[&str] = &[
    "spotify", "spotty", "spoty", "spotti", "spotif", "spotifi", "spotfy", "spotifys", "spotifies", "spotiphy",
    "sportify", "spotfiy", "spotifye",
];
/// Words after which a misheard "Spotify" names the app ("resume playing on spot", "open spotty").
const SPOTIFY_LEADS: &[&str] = &["on", "in", "from", "with", "open", "launch", "start", "to", "my"];
const MUSIC_WORDS: &[&str] = &[
    "play", "playing", "resume", "pause", "music", "song", "songs", "playlist", "open", "launch", "start",
];

/// "revity", "gravity", "gality", "gravitty": the second half of a misheard "Antigravity".
fn gravity_like(w: &str) -> bool {
    (4..=9).contains(&w.len()) && edit_distance(w, "gravity") <= 2
}

/// Rewrite misheard app names in lowercase, single-spaced text (hyphens already turned into spaces):
/// "open anti revity" -> "open antigravity", "resume playing on spot" -> "resume playing on spotify".
/// Spotify is only rewritten where it is clearly the app (after "on", "open", ... in a music request),
/// so "search for a parking spot" or "play spotty dog on youtube" stay as they are.
pub fn fix_misheard_names(norm: &str) -> String {
    let words: Vec<&str> = norm.split(' ').filter(|w| !w.is_empty()).collect();
    let music = words.iter().any(|w| MUSIC_WORDS.contains(w));
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let next = words.get(i + 1).copied();
        if ANTI_WORDS.contains(&w) && next.is_some_and(gravity_like) {
            out.push("antigravity".into());
            i += 2;
            continue;
        }
        if w != "antigravity" && w.strip_prefix("anti").is_some_and(gravity_like) {
            out.push("antigravity".into());
            i += 1;
            continue;
        }
        let lead = out.last().is_some_and(|p| SPOTIFY_LEADS.contains(&p.as_str()));
        if music && lead {
            if SPOTIFY_TOKENS.contains(&w) {
                out.push("spotify".into());
                i += 1;
                continue;
            }
            if w == "spot" {
                let n2 = words.get(i + 2).copied();
                let used = match (next, n2) {
                    (Some("if"), Some("i" | "y" | "ie")) | (Some("a"), Some("fly" | "fi" | "fy")) | (Some("of"), Some("i")) => 3,
                    (Some("ify" | "fy" | "fi" | "if"), _) => 2,
                    (None | Some("please" | "now" | "app"), _) => 1,
                    _ => 0,
                };
                if used > 0 {
                    out.push("spotify".into());
                    i += used;
                    continue;
                }
            }
        }
        // "open NTGFT again": the letters it heard in "Antigravity"
        if matches!(w, "ntgft" | "ntgvt" | "ntgrvt" | "ntgt") {
            out.push("antigravity".into());
            i += 1;
            continue;
        }
        let opens = out.last().is_some_and(|p| matches!(p.as_str(), "open" | "launch" | "start" | "reopen"));
        // "Open brains and type ..." (21 Dec): Brave, right after open / launch / start, or where a search is to happen
        const BRAVE: &[&str] = &["brains", "brain", "braves", "breve", "grave", "brev", "braids", "braid", "braille", "brayed", "braved"];
        let search = words.iter().any(|w| matches!(*w, "search" | "google" | "look")) && next.is_none();
        if BRAVE.contains(&w) && (opens || (search && out.last().is_some_and(|p| matches!(p.as_str(), "on" | "in" | "using")))) {
            out.push("brave".into());
            i += 1;
            continue;
        }
        // "open room assistant": Home Assistant
        if opens
            && matches!(w, "room" | "rome" | "whom" | "hom" | "home" | "homes" | "form" | "comb")
            && matches!(next, Some("assistant" | "assistance" | "assistants" | "assist" | "assistent" | "existent" | "resistant"))
        {
            out.push("home".into());
            out.push("assistant".into());
            i += 2;
            continue;
        }
        if w == "door" && matches!(next, Some("load" | "nod" | "known")) {
            out.push("door".into());
            out.push("node".into());
            i += 2;
            continue;
        }
        if w == "low"
            && next == Some("light")
            && words.get(i + 2).copied() == Some("all")
            && words.get(i + 3).copied() == Some("day")
        {
            out.push("door".into());
            out.push("light".into());
            out.push("all".into());
            out.push("day".into());
            i += 4;
            continue;
        }
        let bare = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        if bare(w) == "tubular" && next.is_some_and(|n| matches!(bare(n).as_str(), "tops" | "top" | "off")) {
            out.push("tubelight".into());
            out.push("off".into());
            i += 2;
            continue;
        }
        out.push(w.to_string());
        i += 1;
    }
    out.join(" ")
}

/// The app a misheard name stands for when the whole name is one ("anti-revity", "spotty").
pub fn canonical_app_name(name: &str) -> Option<&'static str> {
    let n = name
        .to_ascii_lowercase()
        .replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let fixed = fix_misheard_names(&format!("open {}", n));
    match fixed.strip_prefix("open ") {
        Some("antigravity") if n != "antigravity" => Some("antigravity"),
        Some("spotify") if n != "spotify" => Some("spotify"),
        Some("brave") if n != "brave" => Some("brave"),
        _ => None,
    }
}

/// How speech-to-text wrote the user's "paste" on 21 Dec: "Pist it here.", "Pace the file here.", "Pace the
/// five here.".
const PASTE_HEARD: &[&str] = &[
    "paste", "pace", "paced", "pist", "piste", "pest", "peste", "paist", "peist", "pased", "past", "pastes", "pasted",
    // what Whisper turbo made of a clear "paste it here" (local tests, 21 Dec)
    "paces", "taste", "tasted", "pasta",
];

/// "Pist it here." -> "paste it here": a misheard "paste" in front of what a paste takes (it, the file,
/// here). Anything else is left as it was ("pace yourself", "the past two days").
pub fn fix_command_verbs(text: &str) -> String {
    let plain = plain_words(text);
    let words: Vec<&str> = plain.split(' ').filter(|w| !w.is_empty()).collect();
    let lead = words
        .iter()
        .take_while(|w| matches!(**w, "okay" | "ok" | "now" | "and" | "then" | "so" | "please" | "just" | "yeah"))
        .count();
    let Some((first, rest)) = words.get(lead..).and_then(|w| w.split_first()) else {
        return text.to_string();
    };
    if !PASTE_HEARD.contains(first) || *first == "paste" || rest.is_empty() || rest.len() > 5 {
        return text.to_string();
    }
    const TAKES: &[&str] = &[
        "it", "this", "that", "these", "those", "them", "the", "a", "file", "files", "five", "fives", "fine", "folder",
        "folders", "text", "here", "there", "in", "into", "inside", "all", "everything", "item", "items", "one", "now",
        "please", "over", "again", "photo", "photos",
    ];
    if !rest.iter().all(|w| TAKES.contains(w)) {
        return text.to_string();
    }
    let here = rest.iter().any(|w| matches!(*w, "here" | "there" | "in" | "into" | "inside"));
    let object = rest.iter().any(|w| matches!(*w, "it" | "them" | "file" | "files" | "five" | "fives" | "folder" | "text"));
    if !(here || object) {
        return text.to_string();
    }
    let fixed: Vec<&str> = rest
        .iter()
        .map(|w| match *w {
            "five" | "fine" => "file",
            "fives" => "files",
            other => other,
        })
        .collect();
    format!("paste {}", fixed.join(" "))
}

/// Words that can only be misheard here, put right before anything looks at the request: "Klaud" is Claude, and "Press
/// the microphone, I can't." was "press the microphone icon" (23 Dec).
pub fn mend(text: &str) -> String {
    const CLAUDE: &[&str] = &["klaud", "klaude", "klawd", "claud", "clawd", "klod"];
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars().chain([' ']) {
        if c.is_alphanumeric() {
            word.push(c);
            continue;
        }
        out.push_str(if CLAUDE.contains(&word.to_lowercase().as_str()) { "Claude" } else { &word });
        word.clear();
        out.push(c);
    }
    out.pop();
    let out = icon_heard(&out).or_else(|| play_heard(&out)).unwrap_or(out);
    // "Hey Mimir, starter time of 10 seconds."
    let low = out.to_ascii_lowercase();
    match ["starter timer of ", "starter time of ", "starter timer for ", "starter time for "].iter().find_map(|p| low.find(p).map(|i| (i, p.len()))) {
        Some((i, n)) if i == 0 || low[..i].ends_with(' ') => format!("{}start a timer of {}", &out[..i], &out[i + n..]),
        _ => out,
    }
}

/// "Try turning off the light now.", "would you mind closing Spotify?": the order in it, "turn off the light now." (24 Dec: no
/// rule knew it, and the chat model answered that it is a language model and cannot switch anything).
pub fn plain_order(text: &str) -> String {
    const POLITE: &[&str] = &["okay", "ok", "now", "and", "then", "so", "please", "just", "yeah", "well", "no", "can", "could", "will", "would", "you", "hey", "mimir", "lad", "bro", "man", "also"];
    const DOING: &[(&str, &str)] = &[
        ("turning", "turn"), ("switching", "switch"), ("putting", "put"), ("opening", "open"), ("closing", "close"), ("playing", "play"), ("pausing", "pause"),
        ("resuming", "resume"), ("skipping", "skip"), ("muting", "mute"), ("unmuting", "unmute"), ("minimizing", "minimize"), ("minimising", "minimise"),
        ("maximizing", "maximize"), ("maximising", "maximise"), ("clicking", "click"), ("pressing", "press"), ("typing", "type"), ("searching", "search"),
        ("setting", "set"), ("increasing", "increase"), ("decreasing", "decrease"), ("lowering", "lower"), ("raising", "raise"), ("locking", "lock"),
    ];
    let shown: Vec<&str> = text.split_whitespace().collect();
    let w: Vec<String> = shown.iter().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).collect();
    let start = w.iter().position(|x| !POLITE.contains(&x.as_str())).unwrap_or(w.len());
    let at = match w[start..].iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["try", "to", ..] | ["how", "about", ..] => start + 2,
        ["try", "and", ..] => start + 2,
        ["try", ..] => start + 1,
        ["mind", ..] if start > 0 => start + 1,
        _ => return text.to_string(),
    };
    let Some(word) = w.get(at) else { return text.to_string() };
    let verb = DOING.iter().find(|(ing, base)| word == ing || word == base).map(|(_, base)| *base);
    // "try again", "try this one": no order in other words
    let Some(verb) = verb.filter(|_| w.len() > at + 1) else { return text.to_string() };
    std::iter::once(verb).chain(shown[at + 1..].iter().copied()).collect::<Vec<_>>().join(" ")
}

/// "Can you place six feet under?": the "play" in front of a title.
fn play_heard(text: &str) -> Option<String> {
    const BEFORE: &[&str] = &["okay", "ok", "now", "and", "then", "so", "please", "just", "yeah", "no", "can", "could", "will", "would", "you", "hey", "mimir"];
    // "place it here", "place an order", "place your bets", "place is taken"
    const PLACED: &[&str] = &[
        "the", "a", "an", "it", "this", "that", "them", "these", "those", "my", "your", "his", "her", "our", "here", "there", "order", "orders", "all", "both", "bet", "bets",
        "one", "in", "on", "at", "of", "to", "for", "is", "was", "looks", "and", "or", "names", "me", "him", "us", "files", "file", "holder",
    ];
    let shown: Vec<&str> = text.split_whitespace().collect();
    let plain: Vec<String> = shown.iter().map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()).collect();
    let at = plain.iter().position(|w| !BEFORE.contains(&w.as_str()))?;
    let next = plain.get(at + 1)?;
    (plain[at] == "place" && !PLACED.contains(&next.as_str()))
        .then(|| shown.iter().enumerate().map(|(i, w)| if i == at { "play" } else { *w }).collect::<Vec<_>>().join(" "))
}

/// "Press the microphone, I can't.": the "icon" at the end of what is to be pressed, as speech-to-text wrote it.
fn icon_heard(text: &str) -> Option<String> {
    const BEFORE: &[&str] = &["okay", "ok", "now", "and", "then", "so", "please", "just", "yeah", "no", "can", "could", "will", "would", "you", "hey", "mimir", "i", "said"];
    const PRESS: &[&str] = &["press", "click", "tap", "hit", "push", "touch"];
    const ICON: &[&[&str]] = &[
        &["i", "cant"], &["i", "can"], &["eye", "cant"], &["eye", "can"], &["eye", "con"], &["i", "con"], &["ican"], &["icant"], &["icahn"], &["ikon"], &["akon"], &["icont"],
    ];
    // what stands before it is a thing already, or the sentence goes on with it
    const NO_THING: &[&str] = &[
        "button", "buttons", "icon", "icons", "link", "tab", "menu", "box", "option", "it", "that", "this", "one", "because", "but", "if", "where", "when",
        "what", "as", "and", "so", "which", "the", "a", "an", "on", "play", "pause", "stop", "enter", "escape", "space", "back", "next",
    ];
    const PLACE: &[&str] = &["in", "at", "on", "near", "of", "by", "from", "beside", "next", "inside", "above", "below", "under"];
    let shown: Vec<&str> = text.split_whitespace().collect();
    let plain: Vec<String> = shown.iter().map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()).collect();
    let verb = plain.iter().position(|w| !BEFORE.contains(&w.as_str()))?;
    if !PRESS.contains(&plain[verb].as_str()) {
        return None;
    }
    let named = |w: &String| !NO_THING.contains(&w.as_str());
    for at in verb + 2..plain.len() {
        let Some(len) = ICON.iter().find(|i| plain[at..].iter().zip(**i).filter(|(a, b)| a == *b).count() == i.len()).map(|i| i.len()) else { continue };
        let goes_on = plain.get(at + len).is_some_and(|w| !PLACE.contains(&w.as_str()));
        if goes_on || !named(&plain[at - 1]) {
            continue;
        }
        let before = shown[..at].join(" ");
        let end: String = shown[at + len - 1].chars().rev().take_while(|c| matches!(c, '.' | '!' | '?' | ',')).collect();
        let rest = shown[at + len..].iter().map(|w| format!(" {}", w)).collect::<String>();
        return Some(format!("{} icon{}{}", before.trim_end_matches([',', '.', ';', '-', ' ']), end, rest));
    }
    None
}

/// Words that start a command, never a misheard "Mimir" ("Minimize, ...", "Music, ...").
const COMMAND_STARTS: &[&str] = &[
    "minimize", "minimise", "maximize", "maximise", "music", "mute", "message", "media", "mode", "more", "make",
    "mail", "maps", "monitor", "movie", "movies", "memory", "mouse", "mic", "microphone", "medium", "maximum",
    "minimum", "mommy", "mummy", "momma",
];

/// After a "Hey Mimir, ..." said in one breath, the wake word's own audio leads the clip, and speech-to-text
/// now and then writes it as other words: "In a minute, select all this text." (21 Dec, which set a
/// one-minute timer), "Aim image, turn off the tube light." (local Whisper, 21 Dec). Only for that case:
/// a first clause of one to three words, set off by punctuation, that sounds like "Mimir": a word such as
/// "minute", "meme" or "mamir", or two m's close together across the words ("aim image").
pub fn strip_heard_wake(text: &str) -> String {
    let t = text.trim_start();
    let Some(end) = t.find([',', '.', '!', '?']) else {
        return text.to_string();
    };
    let clause = plain_words(&t[..end]);
    let words: Vec<&str> = clause.split(' ').filter(|w| !w.is_empty()).collect();
    let rest = t[end..].trim_start_matches([',', '.', '!', '?', ' ']);
    if !(1..=3).contains(&words.len()) || rest.split_whitespace().next().is_none() {
        return text.to_string();
    }
    if words.iter().any(|w| COMMAND_STARTS.contains(w)) {
        return text.to_string();
    }
    if misheard_mimir(&words) {
        rest.to_string()
    } else {
        text.to_string()
    }
}

/// A word such as "minute", "meme" or "mamir", or two m's close together across the words ("aim image").
fn misheard_mimir(words: &[&str]) -> bool {
    let like = |w: &&str| {
        matches!(*w, "minute" | "minutes" | "mimi" | "nimmi" | "amir" | "emir")
            || ((4..=7).contains(&w.len()) && w.starts_with('m') && w.matches('m').count() >= 2)
    };
    let ms: Vec<usize> = words.concat().char_indices().filter(|(_, c)| *c == 'm').map(|(i, _)| i).collect();
    words.iter().any(like) || ms.windows(2).any(|p| p[1] - p[0] <= 3)
}

/// Words a request starts with, so what comes before them in a recording that starts with "Hey Mimir" is the
/// wake word, however it was written down.
const REQUEST_STARTS: &[&str] = &[
    "open", "close", "launch", "start", "stop", "play", "pause", "resume", "skip", "next", "previous", "turn",
    "switch", "search", "scroll", "click", "press", "tap", "type", "write", "copy", "paste", "cut", "delete", "undo",
    "redo", "select", "minimize", "minimise", "maximize", "maximise", "set", "remind", "mute", "unmute", "increase",
    "decrease", "reduce", "raise", "lower", "tell", "show", "hide", "take", "read", "run", "go", "save", "zoom",
    "lock", "call", "send", "put", "make", "find", "check", "point", "highlight", "number", "note", "what", "what's", "who", "who's", "how", "why",
    "when", "where", "where's", "can", "could", "please", "opened", "closed", "played", "turned",
];
const QUESTION_STARTS: &[&str] = &[
    "what", "what's", "who", "who's", "how", "how's", "why", "when", "where", "where's", "which", "is", "are", "am",
    "do", "does", "did", "can", "could", "will", "would", "should", "have", "has", "please",
];
const TIME_WORDS: &[&str] = &[
    "minute", "minutes", "second", "seconds", "hour", "hours", "tomorrow", "tonight", "today", "after", "before",
    "if", "at", "one", "two", "three", "four", "five", "six", "ten", "half",
];

/// Reads like a request: starts like one and does not break off in the middle ("tell me a").
pub fn is_request(text: &str) -> bool {
    let s = text.to_lowercase().replace('\u{2019}', "'");
    let words: Vec<&str> = s.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric())).collect();
    let starts = |w: &&&str| REQUEST_STARTS.contains(*w) || QUESTION_STARTS.contains(*w);
    let breaks_off = ["a", "an", "the", "to", "and", "or", "my", "for", "of", "with"];
    // "Come on, go ahead." is no request
    let enough = if words.first() == Some(&"go") { 3 } else { 2 };
    words.len() >= enough && words.first().filter(starts).is_some() && !breaks_off.contains(&words[words.len() - 1])
}

/// What follows "Hey Mimir" in a recording that starts with it. Speech-to-text does not always write the wake word
/// as such ("In the mail, open YouTube.", "Amen, stop."), so when nothing at the start reads like it, the request
/// starts at the first request word, or after the first short clause. "Opened Downloads" was "open Downloads".
pub fn after_wake(raw: &str) -> String {
    let t = cut_wake(raw);
    for (heard, said) in [("opened ", "open "), ("closed ", "close "), ("played ", "play "), ("turned ", "turn ")] {
        if t.get(..heard.len()).is_some_and(|h| h.eq_ignore_ascii_case(heard)) {
            return format!("{}{}", said, &t[heard.len()..]);
        }
    }
    if plain_words(&t) == "stoke" {
        return "Stop.".to_string();
    }
    // "I'm from YouTube." and "In the mail or from YouTube." were both the user's "Hey Mimir, open YouTube"
    let words: Vec<&str> = t.split_whitespace().collect();
    if let Some(k) = words.iter().position(|w| w.eq_ignore_ascii_case("from")).filter(|k| (1..=4).contains(k)) {
        let app = words[k + 1..].join(" ");
        let app = app.trim_matches(|c: char| !c.is_alphanumeric());
        let asks = is_request(&t) || QUESTION_STARTS.contains(&words[0].to_lowercase().as_str());
        const APPS: &[&str] = &[
            "youtube", "youtube music", "spotify", "brave", "chrome", "whatsapp", "instagram", "file explorer",
            "downloads", "settings", "calculator", "notepad", "claude", "antigravity", "vs code", "telegram", "gmail",
        ];
        if !asks && APPS.contains(&app.to_lowercase().as_str()) {
            return format!("open {}", app);
        }
    }
    t
}

fn cut_wake(raw: &str) -> String {
    let raw = raw.trim();
    let stripped = strip_wake_words(raw);
    if stripped.trim().len() < raw.len() {
        return stripped;
    }
    let numbered = ["ten", "five", "two", "three", "twenty", "thirty", "half"].iter().any(|n| {
        raw.split_whitespace().take(3).any(|w| w.eq_ignore_ascii_case(n) || w.starts_with(|c: char| c.is_ascii_digit()))
    });
    let stripped = strip_heard_wake(raw);
    if stripped.len() < raw.len() && !numbered {
        return stripped;
    }
    // where each word starts, and the word in lower case without punctuation
    let mut words: Vec<(usize, String)> = Vec::new();
    for part in raw.split_whitespace().take(6) {
        let at = part.as_ptr() as usize - raw.as_ptr() as usize;
        let plain = part.to_lowercase().replace('\u{2019}', "'");
        words.push((at, plain.trim_matches(|c: char| !c.is_alphanumeric()).to_string()));
    }
    // "In ten minutes, turn off the light" said with no wake word in front
    let timed = |ws: &[(usize, String)]| {
        ws.iter().any(|(_, w)| TIME_WORDS.contains(&w.as_str()) || w.starts_with(|c: char| c.is_ascii_digit()))
    };
    match words.first() {
        Some((_, w)) if !QUESTION_STARTS.contains(&w.as_str()) && !REQUEST_STARTS.contains(&w.as_str()) => {}
        _ => return raw.to_string(),
    }
    if let Some(k) = (1..words.len().min(5)).find(|&k| REQUEST_STARTS.contains(&words[k].1.as_str())) {
        // one lone word must be set off by a comma: "Amen, stop." but not "And then next.", which was "Hey Mimir"
        let lone = raw[words[k].0..].split_whitespace().count() == 1;
        let set_off = raw[..words[k].0].trim_end().ends_with([',', '.', '!', '?']);
        return if timed(&words[..k]) || (lone && !set_off) { raw.to_string() } else { raw[words[k].0..].to_string() };
    }
    if let Some(end) = raw.find([',', '.', '!', '?']) {
        let clause = raw[..end].split_whitespace().count();
        let rest = raw[end..].trim_start_matches([',', '.', '!', '?', ' ']);
        if (1..=3).contains(&clause) && !rest.is_empty() && !timed(&words[..clause.min(words.len())]) {
            return rest.to_string();
        }
    }
    raw.to_string()
}

/// What a light command sounded like to speech-to-text. The user's "turn on the tube light" on 22 Dec: "Turn on that
/// you're bright.", "And I know I'm not your blank.", "Give me a turn on that you would like.", "I know that you'd
/// like to"; on other days "cube light", "two lights", "Light phone" (lights on). Only for a whole request, and only
/// when nothing else has understood it: of 686 different sentences in the log it takes the light commands and no other.
pub fn heard_light_command(text: &str) -> Option<&'static str> {
    const TUBE: &[&str] = &[
        "you", "your", "you're", "you'd", "tube", "cube", "dupe", "tune", "tuned", "tunes", "june", "team", "two", "new",
        "few", "doom", "dew", "chilled", "shield", "chew", "view", "youth", "use",
    ];
    const LIGHT: &[&str] = &[
        "light", "lights", "like", "liked", "right", "bright", "blight", "blank", "night", "nights", "line", "lined",
        "flight", "life", "knife", "knight", "lightbulb", "lightbulbs", "lighter",
    ];
    // may stand before the switch word
    const LEAD: &[&str] = &[
        "hey", "okay", "ok", "so", "um", "uh", "oh", "please", "let's", "just", "give", "me", "a", "can", "you", "or",
        "and", "an", "in", "i", "i'm", "the", "to", "now", "go", "hit", "fill", "build", "good", "check", "it", "turn",
        "turned", "turns", "torn", "term", "switch", "switched", "touch", "sit", "fit", "which", "on", "off", "of", "for",
        "know", "not", "that",
    ];
    const SWITCH: &[&str] = &["turn", "turned", "turns", "torn", "term", "switch", "switched", "touch", "sit", "fit", "which"];
    let s = text.to_lowercase().replace('\u{2019}', "'");
    let mut words: Vec<&str> = s.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
    if words.len() > 11 {
        return None;
    }
    // "Turn off the tube.", "Turn off the tunnel, maybe.": the tube light without its second word
    const AROUND: &[&str] = &["the", "that", "this", "my", "please", "maybe", "now", "can", "could", "would", "you", "just", "okay", "ok", "hey", "so", "uh", "um"];
    let bare: Vec<&str> = words.iter().copied().filter(|w| !AROUND.contains(w)).collect();
    if let ["turn" | "turned" | "switch" | "switched" | "put", a, b] = bare[..] {
        let is_tube = |w: &str| matches!(w, "tube" | "tubes" | "tunnel" | "tunnels" | "tubing" | "tubular");
        match (a, b) {
            ("on", t) | (t, "on") if is_tube(t) => return Some("turn on the tube light"),
            ("off", t) | (t, "off") if is_tube(t) => return Some("turn off the tube light"),
            _ => {}
        }
    }
    // "lights on" and "lights off" on their own
    if let [first, last] = words[..] {
        if matches!(first, "light" | "lights" | "nights" | "life's") {
            return match last {
                "on" | "own" | "phone" | "sound" | "home" => Some("turn on the lights"),
                "off" | "out" | "of" | "for" | "soft" | "storm" | "stop" | "saw" => Some("turn off the lights"),
                _ => None,
            };
        }
    }
    let mut on = None;
    while let Some(w) = words.last() {
        match *w {
            "on" | "own" => on = Some(true),
            "off" | "of" | "for" | "forward" | "stop" | "storm" => on = Some(false),
            "to" | "too" | "now" | "please" => {}
            _ => break,
        }
        words.pop();
    }
    let light = words.pop().filter(|w| LIGHT.contains(w))?;
    if matches!(words.last(), Some(&"would") | Some(&"will")) && words.len() >= 2 && words[words.len() - 2] == "you" {
        words.pop();
    }
    let tube_word = words.last().copied().filter(|w| TUBE.contains(w));
    let tube = tube_word.is_some();
    if tube {
        words.pop();
    }
    let that = matches!(words.last(), Some(&"that") | Some(&"not") | Some(&"i'm"));
    if matches!(words.last(), Some(&"the") | Some(&"that") | Some(&"a") | Some(&"at") | Some(&"this")) {
        words.pop();
    }
    if words.iter().any(|w| !LEAD.contains(w)) || matches!(words.first(), Some(&"can")) {
        return None;
    }
    let switch = words.iter().any(|w| SWITCH.contains(w));
    if words.iter().any(|w| matches!(*w, "off" | "of" | "for")) {
        on = Some(false);
    } else if on.is_none() && words.iter().any(|w| matches!(*w, "on" | "know" | "not")) {
        on = Some(true);
    }
    let sure = if tube {
        // "I know that you'd like to", but not "I know you're right"
        switch
            || words.contains(&"on")
            || words.contains(&"off")
            || (words[..] == ["of"] && tube_word.is_some_and(|w| !w.starts_with("you")))
            || (that && light != "right" && words.contains(&"know"))
    } else {
        // "which of the light", "switch off the knife", "turn on the line"
        switch && words.iter().any(|w| matches!(*w, "on" | "off" | "of"))
    };
    match (sure, tube, on?) {
        (false, _, _) => None,
        (_, true, true) => Some("turn on the tube light"),
        (_, true, false) => Some("turn off the tube light"),
        (_, false, true) => Some("turn on the lights"),
        (_, false, false) => Some("turn off the lights"),
    }
}

/// The recording starts with the wake word and holds nothing else: "", "Hey babies.", "Himmich.", "In a lens."
/// Only for a recording that is known to start with "Hey Mimir".
pub fn is_only_wake(raw: &str) -> bool {
    let raw = raw.trim();
    let rest = after_wake(raw);
    let clause = plain_words(&rest);
    let words: Vec<&str> = clause.split(' ').filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return true;
    }
    if rest.split_whitespace().count() > 3 {
        return false;
    }
    let read_as_wake = strip_wake_words(raw).trim().len() < raw.len() || strip_heard_wake(raw).len() < raw.len();
    let known = rest.len() < raw.len() && (read_as_wake || words.len() > 1);
    if !known {
        // nothing reads like the wake word: these few words are it, unless they start like a request
        return ![COMMAND_STARTS, REQUEST_STARTS, QUESTION_STARTS].iter().any(|l| l.contains(&words[0]));
    }
    if words.iter().any(|w| COMMAND_STARTS.contains(w) || REQUEST_STARTS.contains(w)) {
        return false;
    }
    let greeting = matches!(words[0], "hey" | "hay" | "hi" | "hello" | "aye" | "ay") && words.len() <= 2;
    greeting || misheard_mimir(&words)
}

/// Song sounds instead of words: "Oh, oh, oh, oh, ...", "La la la.", the same few words over and over.
pub fn is_babble(text: &str) -> bool {
    let s = plain_words(text);
    let words: Vec<&str> = s.split(' ').filter(|w| !w.is_empty()).collect();
    const SOUNDS: &[&str] = &["oh", "ooh", "oooh", "ah", "aah", "uh", "mm", "mmm", "la", "na", "da", "yeah", "hey", "whoa", "woah"];
    let distinct = words.iter().collect::<std::collections::BTreeSet<_>>().len();
    (words.len() >= 3 && words.iter().all(|w| SOUNDS.contains(w))) || (words.len() >= 10 && distinct * 5 <= words.len())
}

/// Lowercase words only: "That's all." -> "that s all".
fn plain_words(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Speech-to-text writes these when it hears only noise, breath or music ("Thank you.", "you", "Bye."),
/// and on their own they ask for nothing. `answering`: Mimir just asked something, so a bare "okay",
/// "yes" or "no" is a real answer and stays.
pub fn is_noise_phrase(text: &str, answering: bool) -> bool {
    let s = plain_words(text);
    const MADE_UP: &[&str] = &[
        "you", "thank you", "thank you so much", "thank you very much", "thanks", "thanks a lot", "thank you all",
        "thank you for watching", "thanks for watching", "thank you for listening", "thanks for listening",
        "bye", "bye bye", "goodbye", "good bye", "bye now", "see you", "see you next time", "hmm", "hm", "mm",
        "mmm", "uh", "um", "huh", "oh", "ah", "so", "the", "i", "a", "and", "pfff", "shh", "please subscribe",
        "subscribe", "music", "upbeat music", "applause", "laughter", "silence",
    ];
    const ANSWERS: &[&str] =
        &["okay", "ok", "okay okay", "yeah", "yes", "no", "yep", "nope", "sure", "alright", "all right", "right"];
    s.is_empty()
        || is_babble(text)
        || MADE_UP.contains(&s.as_str())
        || s.starts_with("subtitles by")
        || s.contains("amara org")
        || (!answering && ANSWERS.contains(&s.as_str()))
}

/// Two words or more said twice in a row, as in a chorus: "So true. So true. You must go."
pub fn says_it_twice(text: &str) -> bool {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    (2..=6).any(|n| (0..(words.len() + 1).saturating_sub(2 * n)).any(|i| words[i..i + n] == words[i + n..i + 2 * n]))
}

/// "No thanks", "that's all", "I'm good": an answer to "Anything else?" that ends the talk.
pub fn is_dismissal(text: &str) -> bool {
    let s = plain_words(text);
    const CLOSE: &[&str] = &[
        "no", "nope", "nah", "no thanks", "no thank you", "no thank you mimir", "no thanks mimir", "nothing",
        "nothing else", "nothing more", "no nothing", "nothing thanks", "that s all", "that s it", "that is all",
        "that will be all", "that ll be all", "no that s all", "no that s it", "i m good", "i m fine", "i am good",
        "i m all good", "all good", "no i m good", "no i m fine", "no that s fine", "not now", "not right now",
        "never mind", "nevermind", "no need", "thank you", "thanks", "thanks mimir", "thank you mimir",
        "thank you so much", "thanks a lot", "cool thanks", "okay thanks", "ok thanks", "okay thank you",
        "ok thank you", "bye", "goodbye", "bye bye", "we re good", "we re done", "i m done", "cancel",
    ];
    CLOSE.contains(&s.as_str())
}

/// "Sure, man. Thanks.", "Okay, thank you so much, bro.": he is thanked, and nothing more is asked of him.
pub fn only_thanks(text: &str) -> bool {
    const SMALL: &[&str] = &[
        "sure", "man", "okay", "ok", "bro", "brother", "yeah", "yes", "yep", "yup", "alright", "all", "right", "cool", "great", "nice", "good", "perfect", "that",
        "s", "is", "was", "fine", "it", "a", "lot", "so", "much", "very", "really", "i", "you", "mimir", "mate", "lad", "buddy", "dude", "no", "nah", "for", "now",
        "bye", "m", "ll", "do", "got", "lovely", "awesome", "aww", "aw", "oh", "well", "then", "too", "the", "and", "again", "everything", "being", "here", "there",
        "listening", "talk", "help", "kind", "of", "sweet", "me", "love",
    ];
    const THANKS: &[&str] = &["thanks", "thank", "appreciate", "appreciated", "cheers", "thankyou"];
    let s = plain_words(text);
    let words: Vec<&str> = s.split(' ').collect();
    words.iter().any(|w| THANKS.contains(w)) && words.iter().all(|w| THANKS.contains(w) || SMALL.contains(w))
}

/// "PressOverlay.rs." -> "Press Overlay.rs.": speech-to-text sometimes joins a command word to the name
/// after it.
pub fn unglue_verbs(text: &str) -> String {
    let t = text.trim_start();
    for verb in ["Press", "Click", "Tap"] {
        if let Some(rest) = t.strip_prefix(verb) {
            let mut chars = rest.chars();
            let first_up = chars.next().is_some_and(|c| c.is_ascii_uppercase());
            if first_up && rest.len() >= 3 && !rest.starts_with("Up") {
                return format!("{} {}", verb, rest);
            }
        }
    }
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_heard_as_a_starter() {
        assert_eq!(mend("starter time of 10 seconds."), "start a timer of 10 seconds.");
        assert_eq!(mend("Okay, starter timer for five minutes"), "Okay, start a timer of five minutes");
        assert_eq!(mend("a starter for ten"), "a starter for ten");
    }

    #[test]
    fn a_play_heard_as_a_place() {
        assert_eq!(mend("Can you place nine lives under?"), "Can you play nine lives under?");
        assert_eq!(mend("Place some music."), "play some music.");
        for t in ["Place it here.", "Place the file here.", "Place an order.", "This place looks nice.", "Place your bets.", "A nice place to eat", "Place."] {
            assert_eq!(mend(t), t);
        }
    }

    #[test]
    fn an_order_in_other_words() {
        for (said, order) in [
            ("Try turning off the light now.", "turn off the light now."),
            ("Can you try to turn off the tube light?", "turn off the tube light?"),
            ("Would you mind closing Spotify?", "close Spotify?"),
            ("Okay, try switching on the fan.", "switch on the fan."),
            ("How about playing some music?", "play some music?"),
        ] {
            assert_eq!(super::plain_order(said), order);
        }
        for s in [
            "Try again.", "Turn off the light.", "I tried turning off the light, but it never did.", "Did you try turning it off?", "Never mind turning it off.",
            "Mind the gap.", "Try this one.", "Try turning.", "How about you?", "I was turning off the light.", "",
        ] {
            assert_eq!(super::plain_order(s), s);
        }
    }

    #[test]
    fn a_chorus_repeats() {
        for t in ["So true. So true. You must go.", "I love you change. You'll define. You'll define."] {
            assert!(says_it_twice(t), "{}", t);
        }
        for t in ["Why do cats sleep so much?", "It was very, very good, bro.", "You are goated, bro.", "Hi", ""] {
            assert!(!says_it_twice(t), "{}", t);
        }
    }

    #[test]
    fn made_up_words_are_dropped_and_real_answers_stay() {
        for t in ["Thank you.", "you", "Bye.", "Thanks for watching!", " Hmm. ", "Subtitles by the Amara.org community"] {
            assert!(is_noise_phrase(t, false), "{}", t);
            assert!(is_noise_phrase(t, true), "{}", t);
        }
        assert!(is_noise_phrase("Okay.", false));
        assert!(!is_noise_phrase("Okay.", true));
        assert!(!is_noise_phrase("Yes.", true));
        assert!(!is_noise_phrase("Thank you, now pause the music.", false));
        assert!(!is_noise_phrase("Scroll down.", false));
        assert!(is_dismissal("No, thank you."));
        assert!(is_dismissal("That's all."));
        assert!(is_dismissal("Nope."));
        assert!(!is_dismissal("Yes, open it."));
        assert!(!is_dismissal("No, open YouTube instead."));
        for t in ["Sure, man. Thanks.", "Okay, thank you so much, bro.", "Thanks for listening.", "Thank you."] {
            assert!(only_thanks(t), "{}", t);
        }
        for t in ["Thanks, now open Brave.", "Sure, man.", "Thank you, pause the music.", "Show them.", ""] {
            assert!(!only_thanks(t), "{}", t);
        }
    }

    /// 23 Dec: "Press the microphone icon" came out as "Press the microphone, I can't."
    #[test]
    fn icon_and_claude_as_they_are_heard() {
        for (heard, meant) in [
            ("Press the microphone, I can't.", "Press the microphone icon."),
            ("Can you click on the settings, I can", "Can you click on the settings icon"),
            ("Press the voice eye con at the bottom.", "Press the voice icon at the bottom."),
            ("The app I am in, Klaud.", "The app I am in, Claude."),
            ("Open klaude's window", "Open Claude's window"),
        ] {
            assert_eq!(mend(heard), meant);
        }
        for t in [
            "Click the button, I can't.",
            "Press play, I can't hear anything.",
            "Click the link I can see",
            "I can't press the microphone.",
            "Why can't I press the microphone? I can",
            "Press it, I can't.",
            "Tell Claudia hi,  please.",
            "",
        ] {
            assert_eq!(mend(t), t);
        }
    }

    #[test]
    fn a_recording_with_only_the_wake_word_in_it() {
        // the last two rows: the user's own "Hey Mimir"s as the speech-to-text on this PC wrote them
        for t in [
            "", "Hey Mimir.", "Hey babies.", "Hey baby", "Himmich.", "MMM.", "In a minute.", "Aim image.", "Hey",
            "Anyway.", "Emmymet?", "Hey, my meal.", "MMS", "him", "Hey, Mimi.", "Amen.", "in image", "Him and me.",
            "in a lens.", "I'm a man.", "And then next.", "Hand me, man.", "Amen, man.", "P minus", "Hey, my man.",
        ] {
            assert!(is_only_wake(t), "{}", t);
            assert!(!crate::desk::is_complete_command(&after_wake(t)), "{} would run something", t);
        }
        for t in [
            "Stop.", "Mute.", "Hey, minimize.", "Minimize this.", "Hey Mimir, pause.", "Play some music.", "Turn it off.",
            "Hey Mimir, good morning.", "Amen, stop.",
        ] {
            assert!(!is_only_wake(t), "{}", t);
        }
    }

    #[test]
    fn the_request_after_a_wake_word_in_one_breath() {
        for (heard, request) in [
            ("Hey Mimir, open Spotify and then open Cloud and then write this prompt.", "open Spotify and then open Cloud and then write this prompt."),
            ("In the mail, open YouTube.", "open YouTube."),
            ("in the mail search for cats", "search for cats"),
            ("Hey, Mamma, resume playing, please.", "resume playing, please."),
            ("Amen, stop.", "stop."),
            ("Opened Downloads.", "open Downloads."),
            ("Nina, close this window.", "close this window."),
            ("I'm from YouTube.", "open YouTube"),
            ("In the mail or from YouTube.", "open YouTube"),
            ("Play it from Spotify.", "Play it from Spotify."),
            ("I am from London.", "I am from London."),
            ("Stoke.", "Stop."),
            ("Amen. Good morning.", "Good morning."),
            ("In ten minutes, turn off the light.", "In ten minutes, turn off the light."),
            ("Can you open YouTube?", "Can you open YouTube?"),
            ("How do I open Excel?", "How do I open Excel?"),
            ("Turn off the tube light.", "Turn off the tube light."),
        ] {
            assert_eq!(after_wake(heard), request, "{}", heard);
        }
    }

    #[test]
    fn light_commands_as_speech_to_text_heard_them() {
        let on = [
            "Turn on that you're bright.", "And I know I'm not your blank.", "Give me a turn on that you would like.",
            "I know that you'd like to", "And on that you'd like.", "turn on that you like.", "or turn on the two lights",
            "turn on the dupe light", "Turn on the team light.", "Turn the doom light on.", "Build on the team flight.",
        ];
        let off = ["Turn off your light.", "Turn off the cube light.", "turn off the new light.", "of the tube line.", "Turn for the tune light."];
        for t in on {
            assert_eq!(heard_light_command(t), Some("turn on the tube light"), "{}", t);
        }
        for t in off {
            assert_eq!(heard_light_command(t), Some("turn off the tube light"), "{}", t);
        }
        for t in ["Light phone.", "Light sound.", "Turn on the line."] {
            assert_eq!(heard_light_command(t), Some("turn on the lights"), "{}", t);
        }
        for t in ["Lights out.", "Which of the light?", "Switch off the knife.", "So, touch off the lights.", "Sit off the lights."] {
            assert_eq!(heard_light_command(t), Some("turn off the lights"), "{}", t);
        }
        for t in [
            "What would you like?", "Do you like it?", "I know you like me.", "I like you.", "You're right.",
            "I know you're right.", "I know that you're right.", "and you're right", "Is the tube light on?", "Good night.",
            "I told you right", "Can you like", "Can you turn", "it's not right", "Which one do you like?", "on my right",
            "turn on the silent fan", "Turn right", "You are goated, bro.", "Why did the lights turn off?",
        ] {
            assert_eq!(heard_light_command(t), None, "{}", t);
        }
    }

    #[test]
    fn requests_that_are_whole() {
        for t in ["turn off the tube light", "What's the time?", "copy this file.", "How are you doing?", "tell me a joke", "turn it on"] {
            assert!(is_request(t), "{}", t);
        }
        for t in ["tell me a", "stop", "in a lens", "baby I love you", "set a timer for", "go ahead."] {
            assert!(!is_request(t), "{}", t);
        }
    }

    #[test]
    fn song_sounds_are_not_words() {
        for t in ["Oh, oh, oh, oh.", "La la la la.", "Yeah, yeah, yeah, oh.", "baby I baby I baby I baby I baby I baby I", "Music"] {
            assert!(is_noise_phrase(t, false), "{}", t);
        }
        for t in ["No, no, no.", "Play music.", "Oh no, not again.", "Yes yes yes yes", "what is love baby don't hurt me"] {
            assert!(!is_noise_phrase(t, true), "{}", t);
        }
    }

    #[test]
    fn glued_command_words_and_the_photo_app_wake_word() {
        assert_eq!(unglue_verbs("PressOverlay.rs."), "Press Overlay.rs.");
        assert_eq!(unglue_verbs("ClickUp tasks"), "ClickUp tasks");
        assert_eq!(unglue_verbs("Pressure is high"), "Pressure is high");
        assert_eq!(strip_wake_words("Immich, Scroll down."), "Scroll down.");
        assert_eq!(strip_wake_words("Himmich, Skuldaun."), "Skuldaun.");
        assert_eq!(strip_wake_words("Hey Mimir, Immich is down?"), "Immich is down?");
    }

    #[test]
    fn misheard_wake_words_are_stripped() {
        let s = |t: &str| strip_wake_words(t);
        assert_eq!(
            s("Hey Mamayr. Hey Mamayr. Who did you call lazy man? And also please open anti-gravity."),
            "Who did you call lazy man? And also please open anti-gravity."
        );
        assert_eq!(
            s("Hey my man, I told you to open anti-revity and resume playing."),
            "I told you to open anti-revity and resume playing."
        );
        assert_eq!(s("Hey Memer open Spotify"), "open Spotify");
        assert_eq!(s("Hey mom open Spotify"), "open Spotify");
        assert_eq!(s("Hey Mimir, hey Mamayr, open Spotify"), "open Spotify");
        assert_eq!(s("Hey Nimir, what time is it?"), "what time is it?");
        assert_eq!(s("Hey Mimesh, now tell me what is the weather today."), "now tell me what is the weather today.");
        assert_eq!(s("Hey, mute my mic"), "mute my mic");
        assert_eq!(s("Hey, Mamayr! Who did you call lazy?"), "Who did you call lazy?");
        assert_eq!(s("Hey. Hey Mamayr. Open Spotify."), "Open Spotify.");
        assert_eq!(s("Hey Mimich. Hey Mimich. What about the door node battery?"), "What about the door node battery?");
        assert_eq!(s("MML? MML? Tell me the home assistant status"), "Tell me the home assistant status");
        assert_eq!(s("Hey, Mimish. Turn off tubelight."), "Turn off tubelight.");
        assert_eq!(s("Hey Mamayr."), "");
        // real words stay
        for keep in [
            "Hey mute my mic",
            "Hey there, how are you?",
            "Hello world",
            "Hey my music is too loud",
            "Mimir's battery?",
            "Hey Siri, what's up",
        ] {
            assert_eq!(s(keep), keep, "{keep}");
        }
    }

    #[test]
    fn misheard_paste_and_the_wake_word_in_one_breath() {
        // as heard on 21 Dec
        assert_eq!(fix_command_verbs("Pist it here."), "paste it here");
        assert_eq!(fix_command_verbs("Pace the file here."), "paste the file here");
        assert_eq!(fix_command_verbs("Pace the five here."), "paste the file here");
        assert_eq!(fix_command_verbs("Okay, pest them here"), "paste them here");
        assert_eq!(fix_command_verbs("Taste it here."), "paste it here");
        assert_eq!(strip_heard_wake("Aim image, turn off the tube light."), "turn off the tube light.");
        assert_eq!(strip_heard_wake("Timer, five minutes."), "Timer, five minutes.");
        // how the local Whisper writes a one-breath wake (21 Dec)
        assert_eq!(strip_wake_words("Hey, Mimir, paste it here."), "paste it here.");
        assert_eq!(fix_command_verbs("Pasta here."), "paste here");
        assert_eq!(fix_command_verbs("Paces here."), "paste here");
        for keep in ["Pace yourself, it's a long day.", "The past two days", "Paste it here.", "past the shop", "Pest control"] {
            assert_eq!(fix_command_verbs(keep), keep, "{keep}");
        }
        assert_eq!(strip_heard_wake("In a minute, select all this text."), "select all this text.");
        assert_eq!(strip_heard_wake("Hey Meme, open Brave."), "open Brave.");
        assert_eq!(strip_heard_wake("Hey mamir. Scroll down."), "Scroll down.");
        for keep in [
            "Minimize, then open Brave.",
            "Medium volume, please.",
            "Timer, five minutes.",
            "Okay, open Brave.",
            "Select all, then copy it.",
            "In a minute.",
            "Open Brave, then pause the music.",
        ] {
            assert_eq!(strip_heard_wake(keep), keep, "{keep}");
        }
    }

    #[test]
    fn misheard_app_names_are_fixed() {
        assert_eq!(fix_misheard_names("open anti revity"), "open antigravity");
        assert_eq!(fix_misheard_names("open antirevity and resume playing"), "open antigravity and resume playing");
        assert_eq!(fix_misheard_names("tell auntie gravity to fix it"), "tell antigravity to fix it");
        assert_eq!(fix_misheard_names("launch antigality"), "launch antigravity");
        assert_eq!(fix_misheard_names("resume playing on spot"), "resume playing on spotify");
        assert_eq!(fix_misheard_names("play believer on spotty"), "play believer on spotify");
        assert_eq!(fix_misheard_names("open spot if i"), "open spotify");
        assert_eq!(fix_misheard_names("tell me door load battery"), "tell me door node battery");
        assert_eq!(fix_misheard_names("turn off low light all day"), "turn off door light all day");
        assert_eq!(fix_misheard_names("turn tubular tops"), "turn tubelight off");
        assert_eq!(fix_misheard_names("open brains and type gaurav"), "open brave and type gaurav");
        assert_eq!(fix_misheard_names("open grave"), "open brave");
        assert_eq!(canonical_app_name("Brains"), Some("brave"));
        for keep in [
            "search for a parking spot",
            "play spotty dog song on youtube",
            "i need an answer on the spot",
            "open the antivirus",
            "what is anti aging cream",
            "use your brain",
            "open my brain training notes",
        ] {
            assert_eq!(fix_misheard_names(keep), keep, "{keep}");
        }
        assert_eq!(canonical_app_name("anti-revity"), Some("antigravity"));
        assert_eq!(canonical_app_name("Spotty"), Some("spotify"));
        assert_eq!(canonical_app_name("antigravity"), None);
        assert_eq!(canonical_app_name("notepad"), None);
    }
}
