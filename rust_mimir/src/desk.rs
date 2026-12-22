//! Spoken requests about what is on the desktop, recognised before any model call:
//! - "click Save", "press the Send button", "open the File menu", "go to the Inbox tab" (uia.rs)
//! - "what can I click here?" (uia.rs)
//! - "summarise what I selected", "translate the selected text to Hindi", "explain this" (keys.rs clipboard)
//! - "what's on my screen?", "what does this error say?" (screen.rs + the vision model)

fn words(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' })
        .collect::<String>()
        .replace('\'', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

const LEAD: &[&str] = &[
    "hey mimir ", "mimir ", "can you please ", "could you please ", "please ", "can you ", "could you ",
    "would you ", "will you ", "just ", "now ", "okay ", "ok ", "go ahead and ", "and ", "then ",
];
const TRAIL: &[&str] = &[" please", " for me", " now", " lad", " mate", " bro", " thanks"];

pub(crate) fn core(s: &str) -> String {
    let mut w = words(s);
    loop {
        let before = w.len();
        for l in LEAD {
            if let Some(r) = w.strip_prefix(l) {
                w = r.to_string();
            }
        }
        for t in TRAIL {
            if let Some(r) = w.strip_suffix(t) {
                w = r.to_string();
            }
        }
        if w.len() == before {
            return w;
        }
    }
}

/// The control named in "click Save", "click on the Inbox tab", "press the Send button",
/// "open the File menu", "go to the Settings tab", "select the Images tab", "tap Next".
pub fn parse_click(text: &str) -> Option<String> {
    let c = core(text);
    let target = if let Some(r) = c.strip_prefix("click on ").or_else(|| c.strip_prefix("click ")) {
        r.to_string()
    } else if let Some(r) = c.strip_prefix("tap on ").or_else(|| c.strip_prefix("tap ")) {
        r.to_string()
    } else if let Some(r) = c.strip_prefix("press ").or_else(|| c.strip_prefix("hit ")) {
        // a key is "press ctrl c"; a control is "press the Save button"
        if !r.ends_with(" button") {
            return None;
        }
        r.to_string()
    } else if let Some(r) = c.strip_prefix("open ") {
        // "open the File menu" (an app is "open Spotify")
        if !r.ends_with(" menu") || r.split_whitespace().count() > 5 {
            return None;
        }
        r.to_string()
    } else if let Some(r) = c
        .strip_prefix("go to ")
        .or_else(|| c.strip_prefix("switch to "))
        .or_else(|| c.strip_prefix("select "))
    {
        if !r.ends_with(" tab") || r == "the next tab" || r == "the previous tab" || r == "the last tab" || r == "the first tab" {
            return None;
        }
        r.to_string()
    } else {
        return None;
    };
    let target = target.trim();
    // "click" alone, "click here", "double click" are pointer clicks (keys.rs)
    if target.is_empty()
        || matches!(target, "here" | "it" | "that" | "there" | "this" | "the mouse" | "again")
        || target.split_whitespace().count() > 6
    {
        return None;
    }
    Some(target.to_string())
}

/// Endings of a name that can only be something on a screen.
const ON_A_SCREEN: &[&str] = &[
    "button", "buttons", "menu", "tab", "tabs", "icon", "link", "field", "option", "options", "checkbox", "toggle", "slider",
    "setting", "settings", "toolbar", "sidebar", "taskbar", "search box", "search bar", "address bar", "text box", "dropdown", "panel",
];
/// Ways to say that the screen is meant.
const HERE: &[&str] = &[
    " on the screen", " on my screen", " on this screen", " on screen", " on this page", " on the page", " in this app", " in this window",
    " on this site", " on this website", " here",
];

#[derive(Debug, PartialEq, Eq)]
pub enum PointAsk {
    /// One thing, by its name
    At(String),
    /// "Where do I click to print?", "how do I share this here?": a look at the screen, with the places in order
    Steps,
}

/// "Point at the Save button", "where's the File menu?", "show me where the settings are", "highlight the search
/// box", "how do I print this here?": something to point at on the screen.
pub fn parse_point(text: &str) -> Option<PointAsk> {
    let c = core(text);
    let here = HERE.iter().find(|h| c.ends_with(**h));
    if ["show me how to ", "how do i ", "how can i ", "how to ", "how would i "].iter().any(|h| c.starts_with(h)) {
        return here.is_some().then_some(PointAsk::Steps);
    }
    const CLICK_WHERE: &[&str] = &[
        "where do i click", "where should i click", "where can i click", "where do i press", "where should i press", "what do i click",
        "what should i click", "what do i press to ", "show me where to click", "show me where to press", "show me where to go",
        "show me what to click", "show me what to press", "where do i go to ",
    ];
    if CLICK_WHERE.iter().any(|h| c.starts_with(h)) {
        return Some(PointAsk::Steps);
    }
    let plain = |s: &str| -> String {
        let mut t = here.and_then(|h| s.strip_suffix(*h)).unwrap_or(s).trim();
        for tail in [" is", " are"] {
            t = t.strip_suffix(tail).unwrap_or(t);
        }
        for lead in ["the ", "my ", "a "] {
            t = t.strip_prefix(lead).unwrap_or(t);
        }
        t.trim().to_string()
    };
    let named = |t: &str| {
        let n = t.split_whitespace().count();
        (1..=7).contains(&n)
            && !["it", "that", "this", "them", "there", "here", "me", "everything", "all", "text", "all text", "back", "him", "her", "you"].contains(&t)
    };
    const POINT: &[&str] = &[
        "point at ", "point to ", "point out ", "highlight ", "circle ", "draw a box around ", "put a box around ", "draw a circle around ",
        "draw an arrow to ", "draw an arrow at ", "put an arrow on ",
    ];
    if let Some(r) = POINT.iter().find_map(|p| c.strip_prefix(p)) {
        let t = plain(r.strip_prefix("where ").unwrap_or(r));
        return named(&t).then_some(PointAsk::At(t));
    }
    // "where is my phone?" is not about the screen
    const WHERE: &[&str] = &["show me where ", "tell me where ", "where is ", "wheres ", "where are ", "where can i find ", "where do i find ", "find me "];
    let r = WHERE.iter().find_map(|p| c.strip_prefix(p))?;
    let t = plain(r);
    let on_a_screen = here.is_some() || ON_A_SCREEN.iter().any(|w| t == *w || t.ends_with(&format!(" {}", w)));
    (named(&t) && on_a_screen).then_some(PointAsk::At(t))
}

/// "what can I click here?", "what buttons are there?", "read me the buttons"
pub fn is_list_controls(text: &str) -> bool {
    let c = core(text);
    [
        "what can i click",
        "what can i click here",
        "what can i click on",
        "what can i press",
        "what buttons are there",
        "what buttons are here",
        "what buttons can you see",
        "list the buttons",
        "read me the buttons",
        "read the buttons",
        "what options are there",
        "what are the buttons",
        "what controls are there",
        "show me the buttons",
    ]
    .contains(&c.as_str())
}

#[derive(Debug, PartialEq, Eq)]
pub enum SelectionAsk {
    /// "read what I selected": say it as it is, no model
    Read,
    /// summarise / explain / translate / fix / answer: the model gets the text and the request
    Ask,
}

const SELECTION_WORDS: &[&str] = &["selected", "selection", "highlighted", "i copied", "i ve selected", "ive selected"];
const ASK_WORDS: &[&str] = &[
    "summarize", "summarise", "summary", "explain", "translate", "what", "rewrite", "fix", "simplify", "check",
    "proofread", "mean", "meaning", "define", "answer", "solve", "reply", "respond", "tell me", "shorten",
    "improve", "correct", "grammar", "tldr", "how", "why", "is this", "is it", "read",
];

/// "summarise what I selected", "translate the selected text to Hindi", "read what I highlighted"
pub fn parse_selection(text: &str) -> Option<SelectionAsk> {
    let c = core(text);
    let p = format!(" {} ", c);
    if !SELECTION_WORDS.iter().any(|w| p.contains(&format!(" {} ", w)) || p.contains(&format!(" {}", w))) {
        return None;
    }
    if !ASK_WORDS.iter().any(|w| p.contains(&format!(" {}", w))) {
        return None;
    }
    let reads = ["read what i selected", "read the selected text", "read the selection", "read me what i selected",
        "read what i highlighted", "read out what i selected", "read the highlighted text", "read it out what i selected"];
    if reads.iter().any(|r| c == *r) {
        return Some(SelectionAsk::Read);
    }
    Some(SelectionAsk::Ask)
}

/// "explain this", "summarise this", "translate this": the selection if there is one, else the screen.
pub fn is_this_ask(text: &str) -> bool {
    let c = core(text);
    [
        "explain this", "summarize this", "summarise this", "translate this", "what does this mean",
        "what does this say", "read this", "read this for me", "explain this to me", "what is this",
        "whats this", "check this", "proofread this", "fix this", "translate this to english",
        "translate this to hindi", "what does this error mean", "what does this error say", "read this error",
        "explain this error", "is this correct", "is this right", "solve this", "answer this",
    ]
    .contains(&c.as_str())
}

/// "what's on my screen?", "look at my screen and tell me ...", "read my screen", "what am I looking at?"
pub fn is_screen_ask(text: &str) -> bool {
    let c = core(text);
    let p = format!(" {} ", c);
    if [
        "what am i looking at", "what is this error", "whats this error", "what is this window", "what is this app",
        "what is this page", "whats on this page", "what is on this page", "can you see this", "look at this",
        "describe what you see", "what do you see",
    ]
    .contains(&c.as_str())
    {
        return true;
    }
    let screenish = [" screen ", " my display ", " my monitor "].iter().any(|w| p.contains(w));
    if !screenish {
        return false;
    }
    // "turn off the screen", "take a screenshot", "screen time", "share screen" are other things
    let other = [
        " off ", " on ", " lock ", " bright", " dim ", " screenshot", " mirror", " record", " share", " saver",
        " time ", " sleep", " wake ", " rotate", " resolution", " cast", " tv ", " phone ",
    ];
    if other.iter().any(|w| p.contains(w)) && !p.contains(" on my screen ") && !p.contains(" on the screen ") && !p.contains(" on screen ") {
        return false;
    }
    let asks = [
        " what", " read", " look", " see", " check", " describe", " tell me", " explain", " summar", " help",
        " where", " which", " how", " is there", " find", " who",
    ];
    asks.iter().any(|w| p.contains(w))
}

/// Whether the words are a whole command Mimir runs on its own (instant keys, "click Save", a routine,
/// volume, music), so the recording can end at a short pause instead of waiting 2 s for more. Never a
/// request that sounds unfinished ("scroll down and", "turn it..."), never more than 8 words.
pub fn is_complete_command(text: &str) -> bool {
    let raw = text.trim();
    if raw.is_empty()
        || raw.ends_with("...")
        || raw.ends_with('\u{2026}')
        || raw.ends_with(',')
        || raw.ends_with('-')
    {
        return false;
    }
    let c = core(raw);
    let words: Vec<&str> = c.split_whitespace().collect();
    if words.is_empty() || words.len() > 8 {
        return false;
    }
    let last = *words.last().unwrap();
    if [
        "and", "then", "but", "or", "to", "the", "a", "an", "with", "also", "after", "before", "so", "of", "in",
        "on", "for", "my", "this", "that", "it", "into", "by", "at",
    ]
    .contains(&last)
    {
        return false;
    }
    let p = format!(" {} ", c);
    if [" and ", " then ", " after that ", " also "].iter().any(|j| p.contains(j)) {
        return false;
    }
    if crate::keys::parse(&c).is_some() || parse_click(&c).is_some() || is_list_controls(&c) {
        return true;
    }
    if crate::marks::parse_numbers(&c, crate::marks::numbers_shown()).is_some() || crate::checkup::parse(&c).is_some() {
        return true;
    }
    if matches!(
        crate::routines::parse(&c),
        Some(crate::routines::Cmd::Run(_)) | Some(crate::routines::Cmd::List)
    ) {
        return true;
    }
    if crate::pc::parse_volume_command(&c).is_some() {
        return true;
    }
    MEDIA.contains(&c.as_str())
}

const MEDIA: &[&str] = &[
    "pause", "pause the music", "pause music", "play", "resume", "resume the music", "play music", "unpause",
    "stop the music", "stop music", "next song", "next track", "skip", "skip this song", "skip song",
    "previous song", "previous track", "mute", "unmute",
];

/// "pause", "next song", "mute": what is playing on this PC, and nothing else. "Stop" alone is the music too.
pub fn is_media(text: &str) -> bool {
    let c = core(text);
    MEDIA.contains(&c.as_str()) || c == "stop"
}

/// "yes", "no", "yeah, do it", "cancel": a whole answer to a yes-or-no question.
pub fn is_yes_no(text: &str) -> bool {
    let c = core(text);
    let n = c.split_whitespace().count();
    if n == 0 || n > 5 {
        return false;
    }
    let p = format!(" {} ", c);
    [
        " yes ", " yeah ", " yep ", " yup ", " sure ", " no ", " nope ", " nah ", " cancel ", " stop ", " do it ",
        " go ahead ", " dont ", " okay ", " ok ", " confirm ", " leave it ",
    ]
    .iter()
    .any(|w| p.contains(w))
}

/// A yes to a question Mimir asked ("yes", "okay", "sure, do it"), with no no in it.
pub fn says_yes(text: &str) -> bool {
    let p = format!(" {} ", words(text));
    let yes = [
        " yes ", " yeah ", " yep ", " yup ", " sure ", " ok ", " okay ", " alright ", " do it ", " go ahead ",
        " confirm ", " please ", " go for it ", " absolutely ", " of course ", " press it ", " fine ",
    ]
    .iter()
    .any(|w| p.contains(w));
    yes && !says_no(text)
}

/// A no in the answer: "no", "don't", "cancel", "wait".
pub fn says_no(text: &str) -> bool {
    let p = format!(" {} ", words(text));
    [" no ", " nope ", " nah ", " dont ", " not ", " cancel ", " stop ", " never mind ", " leave it ", " wait "]
        .iter()
        .any(|w| p.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn things_to_point_at() {
        let at = |s: &str| Some(PointAsk::At(s.into()));
        for (t, want) in [
            ("Point at the Save button.", at("save button")),
            ("Hey Mimir, where's the File menu?", at("file menu")),
            ("Show me where the settings are", at("settings")),
            ("Highlight the search box please", at("search box")),
            ("Where is the download link on this page?", at("download link")),
            ("Where's Projects on the screen?", at("projects")),
            ("Circle the red icon", at("red icon")),
            ("How do I print this here?", Some(PointAsk::Steps)),
            ("Where do I click to change my password?", Some(PointAsk::Steps)),
            ("Show me how to add a page number in this app", Some(PointAsk::Steps)),
        ] {
            assert_eq!(parse_point(t), want, "{}", t);
        }
        for t in [
            "Where is my phone?", "Where is London?", "How do I make pasta?", "Highlight everything", "point at it", "where are you",
            "What's the point of this?", "find me a good song", "where is it on the screen", "How do I look?",
        ] {
            assert_eq!(parse_point(t), None, "{}", t);
        }
    }

    #[test]
    fn yes_means_yes() {
        for t in ["Yes.", "Okay.", "Yeah, do it.", "Sure", "OK, go ahead"] {
            assert!(says_yes(t), "{}", t);
        }
        for t in ["No.", "Don't.", "Okay, don't.", "Cancel that.", "Wait.", "What?", "Open YouTube"] {
            assert!(!says_yes(t), "{}", t);
        }
    }

    #[test]
    fn whole_commands_end_early_and_unfinished_ones_wait() {
        for t in ["Scroll down.", "Hey Mimir, new tab", "click Save", "volume up", "Pause the music.", "go back", "Undo."] {
            assert!(is_complete_command(t), "{}", t);
        }
        for t in [
            "scroll down and",
            "Scroll down and then open YouTube",
            "turn on the",
            "open...",
            "what's the weather like today",
            "turn on the tube light",
            "summarise what I selected",
            "",
        ] {
            assert!(!is_complete_command(t), "{}", t);
        }
        assert!(is_yes_no("Yes."));
        assert!(is_yes_no("yeah do it"));
        assert!(is_yes_no("No, leave it"));
        assert!(!is_yes_no("yes and then play some music for me please"));
        assert!(!is_yes_no("scroll down"));
    }

    #[test]
    fn clicks_by_name() {
        assert_eq!(parse_click("Click Save."), Some("save".into()));
        assert_eq!(parse_click("Hey Mimir, click on the Inbox tab please"), Some("the inbox tab".into()));
        assert_eq!(parse_click("press the send button"), Some("the send button".into()));
        assert_eq!(parse_click("open the File menu"), Some("the file menu".into()));
        assert_eq!(parse_click("go to the Images tab"), Some("the images tab".into()));
        assert_eq!(parse_click("click"), None);
        assert_eq!(parse_click("click here"), None);
        assert_eq!(parse_click("press ctrl c"), None);
        assert_eq!(parse_click("open Spotify"), None);
        assert_eq!(parse_click("go to the next tab"), None);
        assert_eq!(parse_click("go to sleep"), None);
    }

    #[test]
    fn selection_and_screen_questions() {
        assert_eq!(parse_selection("Summarize what I selected."), Some(SelectionAsk::Ask));
        assert_eq!(parse_selection("translate the selected text to Hindi"), Some(SelectionAsk::Ask));
        assert_eq!(parse_selection("Read what I selected"), Some(SelectionAsk::Read));
        assert_eq!(parse_selection("I selected a new laptop yesterday"), None);
        assert!(is_this_ask("Explain this."));
        assert!(is_screen_ask("What's on my screen?"));
        assert!(is_screen_ask("look at my screen and tell me what this error is"));
        assert!(is_screen_ask("What am I looking at?"));
        assert!(!is_screen_ask("turn off the screen"));
        assert!(!is_screen_ask("take a screenshot"));
        assert!(!is_screen_ask("open screen mirror on my phone"));
        assert!(is_list_controls("What can I click here?"));
    }
}
