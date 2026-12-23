//! Splits one spoken request into the ordered commands it contains, so
//! "open Antigravity and resume playing on Spotify" runs both steps, in the order they were said.
//!
//! The splitter is deliberately conservative: it only cuts where the next part starts with a command
//! verb, never inside free text being typed or sent as a prompt, and never between an app and what
//! should happen inside that same app ("open Spotify and play Starboy" stays one command so the
//! existing compound handlers can do it in one go). Chat said in the same breath as a PC command
//! ("Who did you call lazy? And also open Antigravity") becomes its own step, answered by the LLM.

pub const MAX_COMMANDS: usize = 5;

/// Words a command starts with (after politeness like "can you" is removed).
const COMMAND_VERBS: &[&str] = &[
    "open", "launch", "start", "close", "quit", "exit", "play", "resume", "pause", "stop", "skip", "next",
    "previous", "mute", "unmute", "increase", "decrease", "raise", "lower", "reduce", "turn", "set", "switch",
    "change", "search", "google", "look", "find", "go", "navigate", "show", "minimize", "maximize", "pin",
    "focus", "type", "write", "dictate", "press", "hit", "lock", "take", "make", "create", "add", "remove",
    "delete", "cancel", "remind", "tell", "ask", "send", "put", "enable", "disable", "connect", "disconnect",
    "check", "read", "shut", "restart", "reboot", "volume", "bring", "toggle", "run", "give", "fire", "watch",
    "listen", "scroll", "zoom", "undo", "redo", "copy", "paste", "refresh", "reload", "click", "tap", "hide",
    "point", "highlight", "number", "browse",
];

/// Commands Mimir carries out on the PC itself (apps, media, typing, keys). Only these are split off
/// from chat; "It's hot. Turn on the fan." stays whole for the LLM and its Home Assistant tools.
const LOCAL_VERBS: &[&str] = &[
    "open", "launch", "start", "close", "quit", "exit", "play", "resume", "pause", "skip", "next", "previous",
    "mute", "unmute", "volume", "minimize", "maximize", "focus", "bring", "type", "dictate", "press", "lock",
    "search", "google", "navigate", "scroll", "zoom", "undo", "redo", "copy", "paste", "refresh", "reload",
    "click", "tap",
];

/// One-word commands that are still split off after a plain "and" ("open Spotify and pause" is odd,
/// but "play Hit and Run" must stay a single song request).
const SINGLE_WORD_COMMANDS: &[&str] = &[
    "pause", "mute", "unmute", "resume", "refresh", "reload", "undo", "redo", "paste", "copy", "click",
];

/// Leading words that are not part of the command itself (longer phrases before their prefixes).
const FILLER: &[&str] = &[
    "hey mimir", "mimir", "please", "can you please", "could you please", "would you please", "can you",
    "could you", "would you", "will you", "you can", "i want you to", "i told you to", "i asked you to",
    "i need you to", "i would like you to", "i d like you to", "i said", "go ahead and", "and then", "and also",
    "after that", "afterwards", "and", "then", "also", "now", "okay", "ok", "so", "just", "kindly", "hey", "hi",
    "hello", "yo", "bro", "dude", "man", "mate", "lad", "brother", "buddy", "um", "umm", "uh", "uhh", "uhm", "hmm", "hm", "er", "erm", "ah", "oh", "well",
    "yeah",
];

/// How a right-hand part that is not itself a command can still be asked for:
/// "Who are you, and please open Spotify".
const REQUEST_OPENERS: &[&str] = &[
    "please", "can you", "could you", "would you", "will you", "kindly", "and please", "and can you",
    "and could you",
];

/// Apps whose follow-up actions ("... and play X", "... and search for Y") happen inside the same app.
const MEDIA_APPS: &[&str] = &[
    "spotify", "youtube", "youtube music", "yt music", "youtube.com", "brave", "browser", "default browser",
    "my browser", "my default browser", "the browser", "chrome", "google",
];
const PLATFORM_WORDS: &[&str] = &["spotify", "youtube", "brave", "chrome", "browser", "google"];
const IN_APP_VERBS: &[&str] = &["play", "resume", "search", "find", "look", "go", "navigate", "open", "put", "pause", "watch", "listen"];
/// Things one opens inside an app rather than as an app of their own ("open my liked songs").
const IN_APP_THINGS: &[&str] = &[
    "playlist", "playlists", "album", "albums", "liked", "library", "queue", "podcast", "podcasts", "artist",
    "tab", "tabs", "website", "site", "page", "link", "video", "videos", "channel", "shorts", "history",
    "downloads", "bookmarks",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sep {
    /// "and then", "then", "after that", sentence ends and semicolons
    Strong,
    /// plain "and", "also", commas
    Weak,
}

/// Separators, longest first at any position (all lowercase; text is matched case-insensitively).
const SEPARATORS: &[(&str, Sep)] = &[
    (", and after that ", Sep::Strong),
    (" and after that ", Sep::Strong),
    (", after that ", Sep::Strong),
    (" after that ", Sep::Strong),
    (", and then ", Sep::Strong),
    (" and then ", Sep::Strong),
    (", then ", Sep::Strong),
    (". then ", Sep::Strong),
    (" then ", Sep::Strong),
    (", and also ", Sep::Weak),
    (" and also ", Sep::Weak),
    (", also ", Sep::Weak),
    (" also ", Sep::Weak),
    (", and ", Sep::Weak),
    (" and ", Sep::Weak),
    ("; ", Sep::Strong),
    (". ", Sep::Strong),
    ("? ", Sep::Strong),
    ("! ", Sep::Strong),
    (", ", Sep::Weak),
];

/// A place the request may be cut.
#[derive(Clone, Copy, Debug)]
struct Cut {
    /// where the separator starts and ends (byte offsets)
    a: usize,
    b: usize,
    kind: Sep,
    /// the separator ends a sentence: ". ", "? ", "! ", "; "
    sentence: bool,
    /// "also" was said: "..., and also open X"
    also: bool,
}

fn norm_words(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '%' { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(|w| w.trim_matches('.').to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Lowercase words of a clause with leading filler removed and misheard app names repaired
/// ("I told you to open anti-revity" -> open antigravity).
fn core_words(s: &str) -> Vec<String> {
    let mut words: Vec<String> = crate::speech::fix_misheard_names(&norm_words(s).join(" "))
        .split_whitespace()
        .map(str::to_string)
        .collect();
    loop {
        let joined = words.join(" ");
        let mut stripped = false;
        for f in FILLER {
            let flen = f.split_whitespace().count();
            if joined == *f || joined.starts_with(&format!("{} ", f)) {
                words.drain(..flen.min(words.len()));
                stripped = true;
                break;
            }
        }
        if !stripped || words.is_empty() {
            return words;
        }
    }
}

fn starts_with_command(words: &[String]) -> bool {
    words.first().is_some_and(|w| COMMAND_VERBS.contains(&w.as_str()))
}

/// `text` starts with a word a command starts with ("Press F.").
pub fn starts_as_command(text: &str) -> bool {
    starts_with_command(&core_words(text))
}

/// Something Mimir does on the PC: "open X", "resume playing", "turn the volume up".
fn is_local_action(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let has = |w: &str| words.iter().any(|x| x == w);
    match first.as_str() {
        "increase" | "decrease" | "raise" | "lower" | "reduce" | "turn" => has("volume") || has("sound") || has("audio"),
        f => LOCAL_VERBS.contains(&f),
    }
}

/// Clauses whose remainder is free text (typed text, prompts for Antigravity): never split inside them.
fn is_payload_clause(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let second = words.get(1).map(String::as_str).unwrap_or("");
    let third = words.get(2).map(String::as_str).unwrap_or("");
    let ag = |w: &str| w == "antigravity" || w == "anti" || w == "antigality";
    match first.as_str() {
        "type" | "write" | "dictate" => true,
        "tell" | "ask" | "prompt" => ag(second),
        "give" | "send" => ag(second) || ag(third) || second == "prompt" || third == "prompt",
        _ => false,
    }
}

/// Target of "open/launch/start X" ("my default browser", "spotify", ...).
fn open_target(words: &[String]) -> Option<String> {
    let first = words.first()?.as_str();
    if !matches!(first, "open" | "launch" | "start") {
        return None;
    }
    let mut rest: &[String] = &words[1..];
    if rest.first().is_some_and(|w| w == "up") {
        rest = &rest[1..];
    }
    let mut t = rest.join(" ");
    for suffix in [" there", " for me", " please", " app", " now"] {
        if let Some(s) = t.strip_suffix(suffix) {
            t = s.to_string();
        }
    }
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

/// Whether a clause opens an app ("open Claude", "launch the file manager"); a "write ..." step after it
/// types into that app.
pub fn opens_app(clause: &str) -> bool {
    open_target(&core_words(clause)).is_some()
}

/// "open Spotify" + "play Starboy" -> keep together (same app); "open Antigravity" + "resume on Spotify" -> split.
fn continues_same_app(left: &[String], right: &[String]) -> bool {
    let Some(target) = open_target(left) else { return false };
    let target = target.strip_prefix("the ").unwrap_or(&target).to_string();
    if !MEDIA_APPS.contains(&target.as_str()) {
        return false;
    }
    if !right.first().is_some_and(|w| IN_APP_VERBS.contains(&w.as_str())) {
        return false;
    }
    let is_browser = matches!(
        target.as_str(),
        "brave" | "browser" | "default browser" | "my browser" | "my default browser" | "the browser" | "chrome"
    );
    // "open Spotify and then open Claude" starts a second app; only "open ... there", a playlist or a site stays inside
    if right.first().is_some_and(|w| w == "open") && !opens_inside_app(&target, is_browser, right) {
        return false;
    }
    right.iter().all(|w| {
        let w = w.trim_end_matches(".com");
        if !PLATFORM_WORDS.contains(&w) {
            return true;
        }
        target.contains(w) || (is_browser && (w == "youtube" || w == "google" || w == "browser"))
    })
}

/// After "open <target>", is "open X" something inside that app ("open youtube.com there",
/// "open my liked songs") rather than a second app ("open Claude")?
fn opens_inside_app(target: &str, is_browser: bool, right: &[String]) -> bool {
    let names_target = |w: &str| w == "it" || target.split_whitespace().any(|t| t == w);
    if right.iter().any(|w| w == "there")
        || right
            .windows(2)
            .any(|p| matches!(p[0].as_str(), "in" | "on" | "inside") && names_target(&p[1]))
    {
        return true;
    }
    let Some(x) = open_target(right) else { return false };
    let x = x.strip_prefix("the ").unwrap_or(&x);
    if x.split_whitespace().any(|w| IN_APP_THINGS.contains(&w)) {
        return true;
    }
    is_browser && (x.contains('.') || matches!(x, "youtube" | "google" | "gmail"))
}

fn trim_clause(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == ',' || c == ';')
}

/// `clause` without the filler in front, case kept: "I told you to open anti-revity" -> "open anti-revity".
fn strip_leading_filler(clause: &str) -> &str {
    let mut cur = clause.trim();
    'again: loop {
        let lower = cur.to_ascii_lowercase();
        for f in FILLER {
            let whole_word = lower.starts_with(f)
                && !lower[f.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '\'');
            if whole_word {
                let rest = cur[f.len()..]
                    .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | ':' | ';' | '-'));
                if rest.is_empty() {
                    return cur;
                }
                cur = rest;
                continue 'again;
            }
        }
        return cur;
    }
}

/// "and", "also", "then" right after a sentence end belong to the separator: "Who are you? And also open X".
/// Returns where the next clause starts and whether "also" was said.
fn swallow_connectors(lower: &str, mut b: usize) -> (usize, bool) {
    let mut also = false;
    loop {
        let rest = &lower[b..];
        let Some(w) = ["after that", "and", "also", "then"]
            .into_iter()
            .find(|w| rest.starts_with(w) && rest[w.len()..].starts_with([' ', ',']))
        else {
            return (b, also);
        };
        also |= w == "also";
        let after = &rest[w.len()..];
        b += w.len() + (after.len() - after.trim_start_matches([' ', ',']).len());
    }
}

fn starts_with_request(raw: &str) -> bool {
    let joined = norm_words(raw).join(" ");
    REQUEST_OPENERS
        .iter()
        .any(|p| joined == *p || joined.starts_with(&format!("{} ", p)))
}

/// The part ending at `end` is a question: "Open Spotify. Who sings Starboy?"
fn is_question(src: &str, end: usize) -> bool {
    src[..end].trim_end().ends_with('?') || src[end..].starts_with('?')
}

fn push_clause(clauses: &mut Vec<String>, raw: &str) {
    let clause = trim_clause(raw);
    let words = core_words(clause);
    if words.is_empty() {
        return;
    }
    // commands lose "I told you to", "and also please", ...; chat goes to the LLM as it was said
    let clause = if starts_with_command(&words) { strip_leading_filler(clause) } else { clause };
    clauses.push(clause.to_string());
}

/// Split `text` into at most [`MAX_COMMANDS`] commands, in spoken order. Anything that does not look
/// like a sequence of commands comes back as a single element (the original text).
pub fn split_commands(text: &str) -> Vec<String> {
    let original = text.trim();
    let unwoken = crate::speech::strip_wake_words(original);
    let src = unwoken.trim();
    let lower = src.to_ascii_lowercase(); // ASCII lowercasing keeps byte offsets aligned with `src`
    if lower.is_empty() {
        return vec![original.to_string()];
    }
    // "I told my mom good night. Open Spotify." must never leave a lone "...good night." behind:
    // good night shuts the PC down
    let padded = format!(" {} ", norm_words(src).join(" "));
    if padded.contains(" good night ") || padded.contains(" goodnight ") {
        return vec![original.to_string()];
    }
    // "turn the tube light on and then turn it off after 5 seconds" is one timed plan for the light, and "play and
    // pause" is one key
    if crate::home::detect_device_plan(src, None).is_some() || crate::media::parse(src).is_some() {
        return vec![original.to_string()];
    }

    let mut cuts: Vec<Cut> = Vec::new();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some((pat, kind)) = SEPARATORS.iter().find(|(pat, _)| lower[i..].starts_with(pat)) {
            let sentence = pat.starts_with(['.', '?', '!', ';']);
            let (b, also_after) = if sentence {
                swallow_connectors(&lower, i + pat.len())
            } else {
                (i + pat.len(), false)
            };
            cuts.push(Cut { a: i, b, kind: *kind, sentence, also: pat.contains("also") || also_after });
            i = b;
        } else {
            i += 1;
            while i < bytes.len() && !lower.is_char_boundary(i) {
                i += 1;
            }
        }
    }
    if cuts.is_empty() {
        return vec![original.to_string()];
    }

    let mut clauses: Vec<String> = Vec::new();
    let mut cur_start = 0usize;
    for (ci, cut) in cuts.iter().enumerate() {
        if cut.a < cur_start {
            continue;
        }
        if clauses.len() + 1 >= MAX_COMMANDS {
            break;
        }
        let left_words = core_words(&src[cur_start..cut.a]);
        if left_words.is_empty() {
            continue; // only filler so far ("Okay,"): it belongs to the next clause
        }
        let next_end = cuts.get(ci + 1).map(|c| c.a).unwrap_or(src.len());
        let right_raw = &src[cut.b..next_end];
        let right_words = core_words(right_raw);
        let split_here = if starts_with_command(&left_words) {
            if is_payload_clause(&left_words) {
                break; // the rest is text to type / a prompt to send
            }
            if starts_with_command(&right_words) {
                let lone_word = cut.kind == Sep::Weak
                    && right_words.len() < 2
                    && !SINGLE_WORD_COMMANDS.contains(&right_words[0].as_str());
                !lone_word && !continues_same_app(&left_words, &right_words)
            } else {
                // "Open Spotify. Who sings Starboy?": a question after a PC action or a light gets its own answer
                let done_here = is_local_action(&left_words) || crate::home::switches_now(&src[cur_start..cut.a]);
                cut.sentence && done_here && right_words.len() >= 3 && is_question(src, next_end)
            }
        } else {
            // "Who did you call lazy? And also open Antigravity": chat first, then a PC action
            is_local_action(&right_words) && (cut.sentence || cut.also || starts_with_request(right_raw))
        };
        if !split_here {
            continue;
        }
        // a question keeps its question mark
        let end = if cut.sentence && src[cut.a..].starts_with(['.', '?', '!']) { cut.a + 1 } else { cut.a };
        push_clause(&mut clauses, &src[cur_start..end]);
        cur_start = cut.b;
    }
    push_clause(&mut clauses, &src[cur_start..]);
    if clauses.len() <= 1 {
        return vec![original.to_string()];
    }

    // "open Spotify and maximize it" -> "maximize Spotify"
    for k in 1..clauses.len() {
        let prev = core_words(&clauses[k - 1]);
        let Some(target) = open_target(&prev) else { continue };
        let cw = core_words(&clauses[k]);
        let refers = cw.len() == 2
            && cw[1] == "it"
            && matches!(cw[0].as_str(), "maximize" | "minimize" | "close" | "pin" | "focus" | "show");
        if refers {
            clauses[k] = format!("{} {}", cw[0], target);
        }
    }
    clauses
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_two_different_apps() {
        assert_eq!(
            split_commands("Can you open anti-gravity and resume playing on Spotify?"),
            vec!["open anti-gravity", "resume playing on Spotify?"]
        );
    }

    #[test]
    fn an_um_is_no_request_of_its_own() {
        for t in ["Um, can you please search for something on Brave?", "Uh, okay, turn off the display.", "Oh. Open Spotify."] {
            assert_eq!(split_commands(t), vec![t]);
        }
        assert_eq!(split_commands("Um, open Spotify and open Brave.").len(), 2);
    }

    #[test]
    fn splits_three_steps_and_keeps_typed_text_whole() {
        assert_eq!(
            split_commands("Open Spotify and then open cloud and then write this prompt, Hello cloud, how are you?"),
            vec!["Open Spotify", "open cloud", "write this prompt, Hello cloud, how are you?"]
        );
        assert_eq!(
            split_commands("open notepad and type hello and goodbye and press enter"),
            vec!["open notepad", "type hello and goodbye and press enter"]
        );
    }

    #[test]
    fn splits_mixed_commands() {
        assert_eq!(
            split_commands("Open file manager, then increase the volume by 10 percent and play Starboy"),
            vec!["Open file manager", "increase the volume by 10 percent", "play Starboy"]
        );
        assert_eq!(
            split_commands("Turn on the fan and turn off the TV."),
            vec!["Turn on the fan", "turn off the TV."]
        );
        assert_eq!(
            split_commands("Turn on the tube light and open Spotify"),
            vec!["Turn on the tube light", "open Spotify"]
        );
    }

    #[test]
    fn keeps_a_timed_light_plan_whole() {
        for s in [
            "turn the tube light on and then after 5 seconds turn it off",
            "Turn on the tube light and then turn it off after 5 seconds.",
            "Turn on the tube light, then turn it off in 10 minutes.",
            // 9 Dec, 8 PM: the words stopped at "after"; Mimir asks how long instead of splitting
            "Turn the tube light off and turn it back on after",
            "um turn off the tube light and turn it on at after 10 minutes",
        ] {
            assert_eq!(split_commands(s), vec![s.to_string()], "{s}");
        }
    }

    #[test]
    fn keeps_same_app_compounds_together() {
        for s in [
            "Can you open Spotify and resume playing?",
            "Open Spotify and play Starboy",
            "open youtube and play lofi beats",
            "You can open my default browser and open youtube.com there.",
            "Hey Mimir, open Brave and search for YouTube.",
            "open youtube and search for rust tutorials",
            "open spotify and open my liked songs",
            "open brave and open youtube",
            "open spotify and resume playing on spot",
        ] {
            assert_eq!(split_commands(s), vec![s.trim().to_string()], "{s}");
        }
        assert_eq!(split_commands("open youtube and open notepad"), vec!["open youtube", "open notepad"]);
        assert_eq!(
            split_commands("open spotify and play believer on youtube"),
            vec!["open spotify", "play believer on youtube"]
        );
        assert_eq!(split_commands("open brave and open spotify"), vec!["open brave", "open spotify"]);
    }

    #[test]
    fn does_not_split_plain_sentences() {
        for s in [
            "Turn on the fan and the TV",
            "Play Tom and Jerry",
            "Play Hit and Run",
            "What's the weather and open Spotify",
            "Search for salt and pepper",
            "tell antigravity to fix the build and then run the tests",
            "tell auntie gravity to fix the build and then run the tests",
            "How do I open a file and close it?",
            "How do I open a file, then close it?",
            "Open Spotify",
            "I had a long day. Tell me a joke.",
            "It's hot in here. Turn on the fan.",
            "Turn on the fan. It's really hot in here.",
            "Search for flights to Goa. I want the cheapest one.",
            "I was telling my mom good night. Open Spotify.",
        ] {
            assert_eq!(split_commands(s), vec![s.to_string()], "{s}");
        }
    }

    #[test]
    fn caps_at_five_commands() {
        let out = split_commands("open calculator then open notepad then open paint then open settings then open spotify then open brave");
        assert_eq!(out.len(), MAX_COMMANDS);
        assert_eq!(out[4], "open spotify then open brave");
    }

    #[test]
    fn leading_wake_words_do_not_block_splitting() {
        assert_eq!(
            split_commands("Hey Mimir, open file manager and then open Spotify"),
            vec!["open file manager", "open Spotify"]
        );
    }

    #[test]
    fn resolves_it_to_the_opened_app() {
        assert_eq!(
            split_commands("open notepad and then maximize it"),
            vec!["open notepad", "maximize notepad"]
        );
    }

    #[test]
    fn splits_chat_from_the_commands_after_it() {
        // both requests from the 6 Dec log, as speech-to-text wrote them
        assert_eq!(
            split_commands(
                "Hey Mamayr. Hey Mamayr. Who did you call lazy man? And also please open anti-gravity and resume playing on spot."
            ),
            vec!["Who did you call lazy man?", "open anti-gravity", "resume playing on spot."]
        );
        assert_eq!(
            split_commands("Hey my man, I told you to open anti-revity and resume playing."),
            vec!["open anti-revity", "resume playing."]
        );
        assert_eq!(
            split_commands("What's the time, and also open Spotify"),
            vec!["What's the time", "open Spotify"]
        );
        assert_eq!(
            split_commands("I'm bored. Can you play some music?"),
            vec!["I'm bored.", "play some music?"]
        );
        assert_eq!(
            split_commands("Open Spotify. Who sings Starboy?"),
            vec!["Open Spotify.", "Who sings Starboy?"]
        );
    }
}
