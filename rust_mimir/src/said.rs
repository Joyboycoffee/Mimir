//! A command with other words around it. Speech-to-text writes the wake word in many ways ("Handyman, switch off the
//! lights."), and the recording goes on while he talks to somebody ("Turn off the light. Oh, the mic is still on.").
//! The commands match a whole request only, so these went to the chat model, which said it was done and did nothing.

/// What the words before or after a command must not be: then it is not one, or not all he wants.
const TAKES_BACK: &[&str] = &["no", "nope", "nah", "dont", "not", "wait", "stop", "cancel", "never", "nevermind", "leave", "forget"];

/// Before a command these make it a story, a question or a wish for later: "why did you turn off the lights",
/// "remind me to turn off the lights", "I'll turn off the lights".
const TELLS: &[&str] = &[
    "not", "dont", "didnt", "doesnt", "wont", "cant", "never", "no", "did", "do", "does", "will", "would", "should", "could", "can", "may",
    "might", "must", "have", "has", "had", "having", "is", "are", "was", "were", "be", "been", "why", "how", "what", "when", "where",
    "which", "who", "if", "whether", "i", "ill", "id", "ive", "im", "we", "well", "he", "she", "hes", "shes", "they", "theyre", "it", "its",
    "someone", "somebody", "nobody", "everyone", "everybody", "to", "let", "remind", "remember", "forgot", "forget", "after", "before",
    "until", "till", "because", "that", "than", "say", "said", "says", "tell", "told", "ask", "asked", "tried", "trying", "about", "in",
    "at", "every", "tomorrow", "tonight", "later", "minute", "minutes", "second", "seconds", "hour", "hours", "timer", "alarm", "reminder",
    "schedule",
];

/// After a command and a comma, a time or a condition belongs to it: "turn off the light, in ten minutes".
const GOES_WITH_IT: &[&str] = &[
    "in", "at", "on", "off", "after", "before", "when", "if", "until", "till", "for", "every", "tomorrow", "tonight", "later", "then", "and",
    "but", "or", "except", "only", "minute", "minutes", "second", "seconds", "hour", "hours", "not", "turn", "switch", "open", "close", "play",
];

/// How a sentence that asks something starts.
const ASKS: &[&str] = &[
    "what", "whats", "why", "how", "hows", "when", "where", "wheres", "which", "who", "whos", "is", "are", "am", "do", "does", "did", "was",
    "were", "can", "could", "will", "would", "should", "have", "has", "tell",
];

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .map(|c| if c.is_alphanumeric() || c == '%' { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn has(list: &[&str], w: &str) -> bool {
    list.contains(&w)
}

/// Where `text` breaks at one of `marks` in front of a space or the end ("2.5" and "youtube.com" stay whole).
fn pieces<'a>(text: &'a str, marks: &[char]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let end = i + c.len_utf8();
        if marks.contains(&c) && it.peek().map_or(true, |(_, n)| n.is_whitespace() || marks.contains(n)) {
            out.push(&text[from..end]);
            from = end;
        }
    }
    out.push(&text[from..]);
    out.into_iter().map(str::trim).filter(|p| p.chars().any(char::is_alphanumeric)).collect()
}

pub fn sentences(text: &str) -> Vec<&str> {
    pieces(text, &['.', '!', '?', ';', '\u{2026}'])
}

/// The parts of one sentence: at its commas, or where there are none, at its "and".
pub fn parts(sentence: &str) -> Vec<&str> {
    let at_commas = pieces(sentence, &[',', ':']);
    if at_commas.len() > 1 {
        return at_commas;
    }
    let low = sentence.to_ascii_lowercase();
    for and in [" and also ", " and then ", " and ", " also ", " but "] {
        if low.contains(and) {
            let mut out = Vec::new();
            let mut from = 0;
            while let Some(i) = low[from..].find(and) {
                out.push(sentence[from..from + i].trim());
                from += i + and.len();
            }
            out.push(sentence[from..].trim());
            out.retain(|p| p.chars().any(char::is_alphanumeric));
            return out;
        }
    }
    at_commas
}

/// A command whose words leave no doubt, also in the middle of other talk: the light, the player with a word for what
/// plays, the volume, an app by its name.
fn sure(cmd: &str) -> bool {
    if crate::home::switches_now(cmd) || crate::pc::parse_volume_command(cmd).is_some() || crate::pc::names_an_app(cmd) {
        return true;
    }
    const PLAYS: &[&str] = &["song", "songs", "track", "tracks", "music", "video", "one", "playback", "spotify", "youtube"];
    crate::media::parse(cmd).is_some() && words(cmd).iter().any(|w| has(PLAYS, w))
}

/// A whole command of two words or more, for where only a name stood in front of it: also "scroll down", "new tab".
fn whole(cmd: &str) -> bool {
    sure(cmd) || (words(cmd).len() >= 2 && (crate::desk::is_complete_command(cmd) || crate::basics::read(cmd).is_some()))
}

/// The words a command starts with. "The lights off" is a command only when nothing stands before it.
const STARTS: &[&str] = &[
    "turn", "switch", "put", "shut", "open", "close", "launch", "play", "pause", "resume", "skip", "stop", "next", "previous", "go",
    "increase", "decrease", "raise", "lower", "reduce", "lock", "please", "quit", "minimize", "minimise", "maximize", "maximise",
];

/// The command in one sentence: all of it, or without a few words that do not belong to it.
fn in_sentence(s: &str) -> Option<String> {
    if sure(s) {
        return Some(s.to_string());
    }
    let parts = pieces(s, &[',', ':']);
    // "Handyman, switch off the lights", "Mama, Mimir, lights off"
    let mut lead = 0;
    while lead + 1 < parts.len().min(4) {
        let w = words(parts[lead]);
        if w.len() > 3 || w.iter().any(|w| has(TELLS, w) || has(TAKES_BACK, w) || has(STARTS, w)) {
            break;
        }
        lead += 1;
        let rest = s[parts[lead].as_ptr() as usize - s.as_ptr() as usize..].trim();
        if whole(rest) {
            return Some(rest.to_string());
        }
    }
    // "Please switch on the light, no nickel"
    if parts.len() >= 2 {
        let after = parts[1..].iter().flat_map(|p| words(p)).collect::<Vec<_>>();
        let belongs = parts[1..].iter().any(|p| takes_back(p)) || after.iter().any(|w| has(GOES_WITH_IT, w) || w.starts_with(|c: char| c.is_ascii_digit()));
        let first = parts[0].trim_end_matches([',', ':']);
        if !belongs && after.len() <= 6 && sure(first) {
            return Some(first.to_string());
        }
    }
    // "Aim away or turn on the lights", "I'm going to go to the next one": the wake word, written as other words
    let at: Vec<usize> = s.split_whitespace().map(|w| w.as_ptr() as usize - s.as_ptr() as usize).collect();
    let heard: Vec<String> = s.split_whitespace().map(|w| words(w).concat()).collect();
    for k in 1..heard.len().min(6) {
        if !has(STARTS, &heard[k]) || s[..at[k]].contains(['.', '?', '!']) {
            continue;
        }
        let going = matches!(heard[..k].iter().map(String::as_str).collect::<Vec<_>>()[..], ["im", "going", "to"] | ["im", "gonna"] | ["gonna"] | ["going", "to"]);
        let she_said = k <= 3 && heard[k - 1] == "said" && heard[k] == "play";
        let noise = k <= 4 && !heard[..k].iter().any(|w| has(TELLS, w) || has(TAKES_BACK, w) || has(STARTS, w) && w != "please");
        let rest = &s[at[k]..];
        if (going || noise) && sure(rest) || she_said && heard.len() <= k + 8 {
            return Some(rest.to_string());
        }
    }
    None
}

/// "No.", "no, wait", "don't", "never mind": not "no nickel".
fn takes_back(s: &str) -> bool {
    let w = words(s);
    match w.first().map(String::as_str) {
        // "Skip this song. Not a good one."
        Some("not") if w.len() > 1 && matches!(w[1].as_str(), "a" | "bad" | "good" | "my" | "so" | "very") => false,
        Some("no") => w.len() == 1 || w[1..].iter().any(|x| has(TAKES_BACK, x) || matches!(x.as_str(), "please" | "it" | "that" | "you" | "i")),
        Some(first) => has(TAKES_BACK, first) || w.iter().any(|x| matches!(x.as_str(), "dont" | "cancel" | "nevermind")),
        None => false,
    }
}

fn is_question(s: &str) -> bool {
    s.trim_end().ends_with('?') || words(s).first().is_some_and(|w| has(ASKS, w))
}

/// A question that wants an answer. Not "how is it going?", and not the two or three words speech-to-text made of the wake
/// word in front of a command ("Kang Karay? Turn on the light.").
fn asks_something(s: &str, before_the_command: bool) -> bool {
    let w = words(s);
    let noise = before_the_command && w.len() <= 3 && !w.iter().any(|w| has(ASKS, w));
    is_question(s) && !noise && !crate::talk::is_greeting(s)
}

/// "How are you? Turn off the light.": what is said back to that, in front of the rest.
pub fn greeted(text: &str) -> Option<&'static str> {
    pieces(text, &['.', '!', '?', ',', ';', '\u{2026}']).iter().find_map(|p| crate::talk::kind(p).and_then(crate::talk::in_passing))
}

/// "Good morning. Turn on the light and pause the music.": what is said back to the greeting, and the rest, when that is
/// a command.
pub fn greeting_first(text: &str) -> Option<(Option<&'static str>, &str)> {
    let all = pieces(text, &['.', '!', '?', ',', ';', '\u{2026}']);
    let greetings = all.iter().take_while(|p| crate::talk::is_greeting(p)).count();
    let rest = &text[all.get(greetings)?.as_ptr() as usize - text.as_ptr() as usize..];
    let command = words(rest).first().is_some_and(|w| has(STARTS, w)) || crate::multi::starts_as_command(rest) || crate::basics::read(rest).is_some();
    (greetings > 0 && command).then(|| (greeted(&text[..rest.as_ptr() as usize - text.as_ptr() as usize]), rest))
}

/// "Good night. Good night.", "Stop. Stop.": one order, said again, and nothing else.
pub fn one_order_again(text: &str) -> bool {
    let all = pieces(text, &['.', '!', '?', ',', ';', '\u{2026}']);
    let order = |s: &str| whole(s) || crate::media::parse(s).is_some() || crate::brain::detect_goodnight_intent(s);
    said_twice(text).is_some_and(|once| order(&once)) || all.len() > 1 && all.iter().all(|p| words(p) == words(all[0])) && order(all[0])
}

/// "turn off the lights turn off the lights": the half, when both halves are the same.
fn said_twice(text: &str) -> Option<String> {
    let all: Vec<&str> = text.split_whitespace().collect();
    let plain = |w: &[&str]| words(&w.join(" "));
    let half = all.len() / 2;
    (half >= 2 && all.len() % 2 == 0 && plain(&all[..half]) == plain(&all[half..])).then(|| all[..half].join(" "))
}

/// The one command in a request that nothing else understood, or None when there is none, or more is asked than that:
/// a question, a second command, a "no, no".
pub fn command_inside(text: &str) -> Option<String> {
    let t = text.trim();
    if !(2..=60).contains(&t.split_whitespace().count()) {
        return None;
    }
    if let Some(once) = said_twice(t).filter(|o| whole(o)) {
        return Some(once);
    }
    let all = sentences(t);
    // "Why did the lights turn off? Turn it on."
    if let [q, cmd] = all[..] {
        let w = words(cmd);
        // "Why are the lights on? Please make them off."
        let on = match w.iter().map(String::as_str).filter(|w| !matches!(*w, "please" | "now" | "just" | "then" | "so")).collect::<Vec<_>>()[..] {
            ["turn" | "switch" | "make" | "put", "it" | "them", "back", p @ ("on" | "off")] | ["turn" | "switch" | "make" | "put", "it" | "them", p @ ("on" | "off")]
            | ["turn" | "switch", p @ ("on" | "off"), "it" | "them"] => Some(p),
            _ => None,
        };
        if let Some(on) = on.filter(|_| words(q).iter().any(|w| matches!(w.as_str(), "light" | "lights" | "tubelight"))) {
            return Some(format!("turn {} the light", on));
        }
    }
    // "Kang Karay? Turn on the light for ten seconds.": with a time in it only as a sentence of its own
    let order_in = |s: &str| in_sentence(s).or_else(|| (all.len() > 1 && crate::home::is_for_a_device(s)).then(|| s.to_string()));
    let mut found: Option<(usize, String)> = None;
    for (i, s) in all.iter().enumerate() {
        match (order_in(s), &found) {
            (Some(c), None) => found = Some((i, c)),
            // said again: "Mimir, lights off. Lights off."
            (Some(c), Some((_, f))) if words(&c).ends_with(&words(f)) || words(f).ends_with(&words(&c)) => {}
            (Some(_), Some(_)) => return None,
            _ => {}
        }
    }
    let (at, cmd) = found?;
    let more = all.iter().enumerate().any(|(i, s)| {
        let w = words(s);
        let same = order_in(s).is_some();
        let another = !same && w.len() >= 2 && has(STARTS, &w[0]);
        i != at && !same && (asks_something(s, i < at) || another || (i > at && takes_back(s) && (i == at + 1 || w.len() <= 4)))
    });
    // in the middle of a long talk it is likelier about something else
    let at_an_end = at == 0 || at + 1 == all.len() || all.len() <= 3;
    (!more && at_an_end).then_some(cmd)
}

/// "Goodnight. No!", "good night, wait": taken back in the same breath.
pub fn called_off(text: &str) -> bool {
    const BACK: &[&str] = &[
        "no", "nope", "nah", "dont", "not", "wait", "stop", "cancel", "never", "mind", "nevermind", "it", "that", "please", "now", "yet", "mimir",
        "lad", "bro", "i", "said", "meant", "oh", "sorry", "just", "kidding",
    ];
    let all = pieces(text, &['.', '!', '?', ',', ';', '\u{2026}']);
    all.iter().skip(1).any(|p| {
        let w = words(p);
        takes_back(p) && w.iter().all(|w| has(BACK, w))
    })
}

/// "Turn off the lights. No. No, no, no.": an order, and taken back in the same breath.
pub fn taken_back(text: &str) -> bool {
    let all = pieces(text, &['.', '!', '?', ',', ';', '\u{2026}']);
    // "Uh, turn off the lights. No."
    let all: Vec<&str> = all.into_iter().skip_while(|p| crate::talk::says_nothing(p) || crate::talk::kind(p) == Some(crate::talk::Kind::Okay)).collect();
    all.len() > 1 && whole(all[0]) && called_off(text)
}

/// Something said besides a command: "I love this one." next to "Turn it up.". Not a question, and nothing he wants done
/// or known.
pub fn is_remark(text: &str) -> bool {
    const SAYS: &[&str] = &[
        "i", "im", "ive", "ill", "you", "youre", "he", "hes", "she", "shes", "we", "were", "they", "theyre", "it", "its", "this", "that", "thats", "there",
        "theres", "my", "the", "oh", "wow", "yeah", "yes", "okay", "ok", "so", "and", "well", "no", "a", "an", "your", "his", "her", "our", "these", "those",
        "look", "man", "bro", "damn", "god", "here", "hey", "hmm", "ah", "um", "uh",
    ];
    const WISH: &[&str] = &[
        "want", "wants", "wanna", "need", "needs", "please", "should", "shall", "must", "can", "cant", "could", "would", "will", "told", "tell", "ask", "asked", "remind",
        "remember", "id", "like", "wish", "hope", "wonder", "wondering", "help", "gotta", "have", "dont", "never", "didnt", "doesnt", "isnt", "not", "wrong", "stop",
        "what", "whats", "why", "how", "when", "where", "who", "which", "if", "good", "night", "goodnight",
    ];
    // "I don't like this song. Next one."
    const OF_A_SONG: &[&str] = &[
        "i dont like this song", "i dont like this one", "i dont like it", "i dont like this", "i dont like that song", "i dont like that one", "i really dont like this song",
        "i like this song", "i like this one", "i hate this song", "i hate this one", "not this one", "not this song", "not a good one",
    ];
    let w = words(text);
    if has(OF_A_SONG, w.join(" ").as_str()) {
        return true;
    }
    !is_question(text) && (1..=14).contains(&w.len()) && has(SAYS, &w[0]) && !w.iter().any(|x| has(WISH, x) || has(STARTS, x))
}

/// "Play Tere Liye by Mr. X. I'll be right back.": without the talk behind the song. "Play Blinding Lights. The Weeknd."
/// keeps the artist.
pub fn without_talk_after_a_song(text: &str) -> &str {
    const TALK: &[&str] = &[
        "i", "ill", "im", "ive", "id", "we", "well", "you", "youre", "its", "thats", "okay", "ok", "thanks", "thank", "oh", "he", "hes", "she",
        "shes", "they", "theyre", "yeah", "yes", "hey", "bye", "lets", "theres", "just", "sorry",
    ];
    let plays = |p: &str| {
        let w = words(p);
        let at = w.iter().position(|w| !matches!(w.as_str(), "please" | "can" | "could" | "you" | "hey" | "mimir" | "okay" | "ok" | "now" | "just"));
        at.is_some_and(|i| w[i] == "play" && w.len() > i + 1)
    };
    let all = sentences(text);
    if all.len() < 2 || !plays(all[0]) {
        return text;
    }
    // "Mr. X" and "A.R. Rahman" go on with a name, which is none of these words
    match all[1..].iter().find(|s| words(s).len() >= 2 && has(TALK, &words(s)[0])) {
        Some(s) => text[..s.as_ptr() as usize - text.as_ptr() as usize].trim_end(),
        None => text,
    }
}

/// What a request left out, so Mimir asks for it: "Open...", "search for something", "the volume by five percent",
/// "tube light".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    App,
    Search,
    VolumeBy(i32),
    Light,
    Fan,
    /// "Turn it off", with nothing before it that could be meant
    Switch(bool),
}

impl Left {
    pub fn of(text: &str) -> Option<Left> {
        const LIGHT: &[&str] = &["light", "lights", "tubelight", "tube light", "the light", "the lights", "the tubelight", "the tube light", "my light", "my lights", "room light"];
        const FAN: &[&str] = &["fan", "fans", "the fan", "my fan", "room fan", "ceiling fan", "the silent fan", "my silent fan"];
        let said = words(text).join(" ");
        if LIGHT.contains(&said.as_str()) {
            Some(Left::Light)
        } else if FAN.contains(&said.as_str()) || (said.starts_with("silent fan") && said.split(' ').count() == 2) {
            Some(Left::Fan)
        } else if crate::pc::opens_what(text) {
            Some(Left::App)
        } else if crate::pc::search_for_what(text) {
            Some(Left::Search)
        } else {
            crate::pc::volume_without_direction(text).map(Left::VolumeBy)
        }
    }

    pub fn question(self) -> String {
        match self {
            Left::App => "Open what, lad?".into(),
            Left::Search => "Search for what, lad?".into(),
            Left::VolumeBy(n) => format!("{} percent up or down, lad?", n),
            Left::Light | Left::Fan => "On or off, lad?".into(),
            Left::Switch(on) => format!("Turn what {}, lad?", if on { "on" } else { "off" }),
        }
    }

    /// The request with the answer in it. None: the answer is about something else.
    pub fn with(self, answer: &str) -> Option<String> {
        let w = words(answer);
        let any = |list: &[&str]| w.iter().any(|w| has(list, w));
        if w.is_empty() || w.len() > 14 || (self != Left::Search && (is_question(answer) || w.len() > 8)) {
            return None;
        }
        match self {
            Left::VolumeBy(n) => match (any(&["up", "increase", "raise", "higher", "louder", "more"]), any(&["down", "decrease", "lower", "reduce", "quieter", "less"])) {
                (true, false) => Some(format!("increase the volume by {} percent", n)),
                (false, true) => Some(format!("decrease the volume by {} percent", n)),
                _ => None,
            },
            Left::Light => match (any(&["on", "chalu", "jalao", "चालू", "जलाओ", "ऑन"]), any(&["off", "band", "bujhao", "बंद", "बुझाओ", "ऑफ"])) {
                (true, false) => Some("turn on the light".into()),
                (false, true) => Some("turn off the light".into()),
                _ => None,
            },
            Left::Fan => match (any(&["on", "chalu", "चालू", "ऑन"]), any(&["off", "band", "बंद", "ऑफ"])) {
                (true, false) => Some("turn on the fan".into()),
                (false, true) => Some("turn off the fan".into()),
                _ => None,
            },
            Left::App | Left::Switch(_) if has(STARTS, &w[0]) => None,
            Left::App => Some(format!("open {}", answer.trim())),
            Left::Switch(on) => (w.len() <= 5 && !any(&["i", "you", "it", "is", "dont", "no", "not"]))
                .then(|| format!("turn {} {}", if on { "on" } else { "off" }, answer.trim().trim_end_matches(['.', '!']))),
            Left::Search => {
                let mut what = answer.trim().trim_end_matches(['.', '?', '!']);
                for lead in ["search for ", "search ", "look up ", "for ", "google "] {
                    if what.get(..lead.len()).is_some_and(|s| s.eq_ignore_ascii_case(lead)) {
                        what = what[lead.len()..].trim();
                    }
                }
                (!what.is_empty() && (!has(STARTS, &words(what).first().cloned().unwrap_or_default()))).then(|| format!("search google for {}", what))
            }
        }
    }
}

/// The request without a greeting to somebody in front of it: "Hey David. Play and pause.", "Hey, baby. Hey, my mood. Play
/// ..." were all "Hey Mimir". Only when a command follows; anything else stays as it is.
pub fn drop_greeting(text: &str) -> &str {
    const HEY: &[&str] = &["hey", "hi", "hello", "hay", "yo", "ey", "aye", "okay", "ok"];
    let parts = pieces(text, &['.', '!', '?', ',', ';']);
    let mut i = 0;
    let mut greeted = false;
    while i + 1 < parts.len() && i < 8 {
        let w = words(parts[i]);
        let hey = has(HEY, &w[0]);
        // "Hey David", "Hey" and then "baby"
        let name = w.len() <= if hey { 3 } else { 2 } && !w[usize::from(hey).min(w.len() - 1)..].iter().any(|w| has(STARTS, w) || has(ASKS, w));
        if !(name && (hey || greeted)) || whole(parts[i]) {
            break;
        }
        greeted |= hey;
        i += 1;
    }
    let rest = parts.get(i).map_or(text, |p| &text[p.as_ptr() as usize - text.as_ptr() as usize..]);
    let command = words(rest).first().is_some_and(|w| has(STARTS, w)) || crate::multi::starts_as_command(rest)
        || crate::basics::read(rest).is_some() || crate::facts::ask(rest, "").is_some();
    if greeted && i > 0 && command { rest } else { text }
}

/// "I told you three times to stop the music", "how many times do I have to tell you to ..." -> "I told you to ...", which
/// every command knows. "I told you to open Explorer, and you opened Edge": without what came of it. None when there is
/// nothing to shorten.
pub fn told_before(text: &str) -> Option<String> {
    const LEAD: &[&str] = &["i", "ive", "already", "have", "do", "keep", "been", "just", "how", "many", "times", "to", "must", "should", "even", "literally"];
    const TIMES: &[&str] = &[
        "already", "again", "twice", "once", "before", "now", "just", "like", "a", "so", "many", "times", "time", "two", "three", "four", "five", "ten",
        "hundred", "thousand", "2", "3", "4", "5", "10", "100",
    ];
    /// After "and you"
    const DID: &[&str] = &["never", "still", "did", "didnt", "just", "went", "keep", "kept", "havent", "dont", "put", "set", "said", "made"];
    let at = |w: &str| w.as_ptr() as usize - text.as_ptr() as usize;
    let words: Vec<&str> = text.split_whitespace().collect();
    let plain: Vec<String> = words.iter().map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()).collect();
    let told = (1..words.len()).find(|&i| has(&["told", "asked", "telling", "tell"], &plain[i]) && plain.get(i + 1).is_some_and(|w| w == "you"))?;
    let to = told + 2 + plain[told + 2..].iter().take_while(|w| has(TIMES, w)).count();
    if plain.get(to).map(String::as_str) != Some("to") || to + 1 >= words.len() {
        return None;
    }
    // back to where this sentence begins
    let mut from = told;
    while from > 0 && has(LEAD, &plain[from - 1]) && !words[from - 1].ends_with(['.', ',', '!', '?', ';']) {
        from -= 1;
    }
    let mine = plain[from..told].iter().any(|w| w == "i" || w == "ive");
    let came_of_it = (to + 2..words.len()).find(|&i| {
        let next = |n: usize| plain.get(i + n).map_or("", String::as_str);
        match plain[i].as_str() {
            "and" | "but" => next(1) == "you" && (has(DID, next(2)) || next(2).ends_with("ed")),
            "not" => words[i - 1].ends_with(',') && i + 1 < words.len(),
            _ => false,
        }
    });
    let end = came_of_it.map_or(text.len(), |i| at(words[i]));
    let short = to == told + 2 && told == from + 1 && came_of_it.is_none();
    (mine && !short).then(|| {
        let order = text[at(words[to + 1])..end].trim_end_matches(|c: char| c == ',' || c.is_whitespace());
        format!("{}I told you to {}", &text[..at(words[from])], order)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn told_for_the_third_time() {
        for (t, want) in [
            ("I told you three times to stop the music.", "I told you to stop the music."),
            ("You never listen. I've already told you to stop the music!", "You never listen. I told you to stop the music!"),
            ("How many times do I have to tell you to turn off the light?", "I told you to turn off the light?"),
            ("I keep telling you to open Brave.", "I told you to open Brave."),
            ("Bro, I asked you like ten times to close Spotify.", "Bro, I told you to close Spotify."),
            ("I told you to open Explorer, and you opened Edge.", "I told you to open Explorer"),
            ("I asked you to open Brave, not Edge.", "I told you to open Brave"),
            ("I told you to stop the music but you never did it.", "I told you to stop the music"),
        ] {
            assert_eq!(told_before(t).as_deref(), Some(want), "{t}");
        }
        for t in [
            "I told you to stop the music.", "I told you not to stop the music.", "She told you three times to go home.", "I told you.", "Tell me a joke.",
            "I told you twice.", "", "I told you to open Brave and you can close Spotify.", "I told you to play Not Afraid.",
        ] {
            assert_eq!(told_before(t), None, "{t}");
        }
    }

    #[test]
    fn orders_taken_back_and_remarks() {
        for t in ["Turn off the lights. No. No, no, no.", "turn off the lights. No, please, no.", "Kill the lights, no, wait.", "Pause the music. Stop, stop."] {
            assert!(taken_back(t), "{t}");
        }
        for t in ["Turn off the lights.", "No, turn off the lights.", "Turn off the lights. Thanks.", "Is it on? No."] {
            assert!(!taken_back(t), "{t}");
        }
        for t in ["You are dead enough.", "I love this one.", "This song is so nice.", "Oh, the mic is still on."] {
            assert!(is_remark(t), "{t}");
        }
        for t in ["Who sings this?", "I want some tea.", "You should call Sam.", "Remember that I was here.", "I can't see you.", "Is it?", "", "Good night.", "It's not working."] {
            assert!(!is_remark(t), "{t}");
        }
        assert_eq!(parts("is it cold, is it wet"), ["is it cold,", "is it wet"]);
        assert_eq!(parts("is it cold and also is it wet"), ["is it cold", "is it wet"]);
        assert_eq!(parts("one thing"), ["one thing"]);
    }

    #[test]
    fn what_is_left_out_of_a_switch() {
        assert_eq!(Left::of("Tubelight."), Some(Left::Light));
        assert_eq!(Left::of("Lights?"), Some(Left::Light));
        assert_eq!(Left::Light.with("On.").as_deref(), Some("turn on the light"));
        assert_eq!(Left::Light.with("off please").as_deref(), Some("turn off the light"));
        assert_eq!(Left::Light.with("Both."), None);
        assert_eq!(Left::of("Silent fan."), Some(Left::Fan));
        assert_eq!(Left::of("Silent fanform."), Some(Left::Fan));
        assert_eq!(Left::of("Silent fan speed"), None);
        assert_eq!(Left::Fan.with("On, please.").as_deref(), Some("turn on the fan"));
        assert_eq!(Left::Fan.with("Off.").as_deref(), Some("turn off the fan"));
        assert_eq!(Left::Switch(false).with("The fan.").as_deref(), Some("turn off The fan"));
        assert_eq!(Left::Switch(true).with("Play some music."), None);
        assert_eq!(Left::Switch(true).with("I don't know."), None);
        for t in ["Turn on the light.", "Light it up.", "The light is on."] {
            assert_eq!(Left::of(t), None, "{t}");
        }
    }

    #[test]
    fn a_name_in_front_is_the_wake_word() {
        for (t, want) in [
            ("Handyman, switch off the lights.", "switch off the lights."),
            ("Emma, please turn off the light.", "please turn off the light."),
            ("Aim away or turn on the lights.", "turn on the lights."),
            ("Mama, Mimir, lights off. Lights off.", "Mimir, lights off."),
            ("I'm going to go to the next one.", "go to the next one."),
            ("Memory, next song please.", "next song please."),
            ("Hammer, scroll down.", "scroll down."),
            ("She said Play Tere Liye", "Play Tere Liye"),
        ] {
            assert_eq!(command_inside(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn talk_after_a_command_does_not_hide_it() {
        for (t, want) in [
            ("Switch off the lights. Okay, okay, hope you know. And this is my hand.", "Switch off the lights."),
            ("Please switch on the light. Oh wow. It's a nice evening. Sam, you'll like this.", "Please switch on the light."),
            ("Please switch on the light, no nickel.", "Please switch on the light"),
            ("Turn off tube light. Oh, the mic is still on.", "Turn off tube light."),
            ("It means it's time. Turn the light on.", "Turn the light on."),
            ("turn off the lights turn off the lights", "turn off the lights"),
            ("Why did the lights turn off? Turn it on.", "turn on the light"),
            ("Why are the lights on? Please make them off.", "turn off the light"),
        ] {
            assert_eq!(command_inside(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn no_command_is_made_up() {
        for t in [
            "Uh, turn off the lights. No. No, no, no.",
            "turn off the lights. No, please, no, please, no.",
            "Turn off the lights, no wait.",
            "Don't turn off the lights.",
            "Why did you turn off the lights?",
            "I will turn off the lights.",
            "I forgot to turn off the lights",
            "Remind me to turn off the lights",
            "He left the lights on.",
            "I like the lights on.",
            "Turn off the light, in ten minutes",
            "Turn on the light. What is the weather like?",
            "Turn on the light. Turn off the light.",
            "see you on the next.",
            "I'm going to go to the next door.",
            "I'm going to go.",
            "And then next.",
            "How are you?",
            "She said the play was good",
            "Do you want to go back? Yes. Go back.",
            "Goodnight. No!",
        ] {
            assert_eq!(command_inside(t), None, "{t}");
        }
    }

    #[test]
    fn a_greeting_or_a_misheard_name_before_a_command() {
        for (t, cmd) in [
            ("Kang Karay? Turn on the tube light for 10 seconds.", "Turn on the tube light for 10 seconds."),
            ("How is it going? Turn off the tube light.", "Turn off the tube light."),
            ("Are you there? Pause the music.", "Pause the music."),
            ("Hello! How are you? Turn on the light.", "Turn on the light."),
            ("Turn off the light in five minutes. Good boy.", "Turn off the light in five minutes."),
        ] {
            assert_eq!(command_inside(t).as_deref(), Some(cmd), "{t}");
        }
        for t in ["What is that? Turn off the light.", "Who is he? Turn off the light.", "Turn on the light. The fan?", "Did it rain in the night? Turn off the light."] {
            assert_eq!(command_inside(t), None, "{t}");
        }
        assert_eq!(greeted("How is it going? Turn off the tube light."), Some("Never better."));
        assert_eq!(greeted("Good morning, turn on the light."), Some("Morning!"));
        assert_eq!(greeted("Hey. Turn off the tube light."), None);
        assert_eq!(greeting_first("Good morning. Turn on the light and pause the music."), Some((Some("Morning!"), "Turn on the light and pause the music.")));
        assert_eq!(greeting_first("Are you listening? Stop."), Some((None, "Stop.")));
        assert_eq!(greeting_first("Hey, what's up? Next song."), Some((Some("Not much."), "Next song.")));
        for t in ["Good morning.", "How are you? I had a long day.", "What is that? Turn off the light.", "Turn off the light.", "Good night. Turn off the light.", "How are you? How is the weather?"] {
            assert_eq!(greeting_first(t), None, "{t}");
        }
        assert_eq!(command_inside("Skip this song. Not a good one.").as_deref(), Some("Skip this song."));
        assert_eq!(command_inside("Turn off the light. Not the light."), None);
        for t in ["Uh, turn off the lights. No. No, no, no.", "Okay, um, turn off the lights. No, wait."] {
            assert!(taken_back(t), "{t}");
        }
        assert!(!taken_back("Uh, turn off the lights."));
    }

    #[test]
    fn one_order_said_again() {
        for t in ["Good night. Good night.", "Goodnight, goodnight.", "Pause it. Pause it.", "Lights off. Lights off.", "next song next song"] {
            assert!(one_order_again(t), "{t}");
        }
        for t in ["So true. So true. You must go.", "Baby, baby.", "You'll define. You'll define.", "Good night.", "Good night. Good night, my love.", ""] {
            assert!(!one_order_again(t), "{t}");
        }
    }

    #[test]
    fn taken_back_in_the_same_breath() {
        for t in ["Goodnight. No!", "Good night, wait.", "Good night. No, no, not now.", "Good night... never mind."] {
            assert!(called_off(t), "{t}");
        }
        for t in ["Good night.", "Good night, Mimir.", "Okay, good night.", "Good night. Stop the music.", "I said good night."] {
            assert!(!called_off(t), "{t}");
        }
    }

    #[test]
    fn talk_behind_a_song_is_not_its_name() {
        for (t, want) in [
            ("Play Tere Liye by Mr. X. I'll be right back.", "Play Tere Liye by Mr. X."),
            ("Play Jai Ho by A.R. Rahman. Okay, thank you.", "Play Jai Ho by A.R. Rahman."),
            ("Play Blinding Lights. The Weeknd.", "Play Blinding Lights. The Weeknd."),
            ("Play Starboy.", "Play Starboy."),
            ("Open Spotify. I'm tired.", "Open Spotify. I'm tired."),
        ] {
            assert_eq!(without_talk_after_a_song(t), want, "{t}");
        }
    }

    #[test]
    fn what_was_left_out_is_asked_for() {
        assert_eq!(Left::of("Open..."), Some(Left::App));
        assert_eq!(Left::of("Um, search for something on Brave."), Some(Left::Search));
        assert_eq!(Left::of("Um, can you please search for something on Brave?"), Some(Left::Search));
        assert_eq!(Left::of("The volume by five percent."), Some(Left::VolumeBy(5)));
        assert_eq!(Left::of("Oh, it is the volume by twenty percent."), Some(Left::VolumeBy(20)));
        for t in ["Open Brave.", "Search for cat videos.", "Increase the volume by five percent.", "What's the volume?", "Open the door", "Set the volume to 20"] {
            assert_eq!(Left::of(t), None, "{t}");
        }
        assert_eq!(Left::VolumeBy(5).with("Down, please.").as_deref(), Some("decrease the volume by 5 percent"));
        assert_eq!(Left::VolumeBy(5).with("Up.").as_deref(), Some("increase the volume by 5 percent"));
        assert_eq!(Left::VolumeBy(5).with("What's the time?"), None);
        assert_eq!(Left::App.with("Brave.").as_deref(), Some("open Brave."));
        assert_eq!(Left::App.with("Play a song."), None);
        assert_eq!(Left::Search.with("Search for cat videos.").as_deref(), Some("search google for cat videos"));
    }

    #[test]
    fn a_greeting_to_somebody_goes() {
        for (t, want) in [
            ("Hey, David. Play and pass.", "Play and pass."),
            ("Hey, baby. Hey, my mood. Play Baby by someone.", "Play Baby by someone."),
            ("Hey David, open Brave.", "open Brave."),
            ("Hey, how are you?", "Hey, how are you?"),
            ("Hey, open Brave.", "open Brave."),
            ("Hey baby. Press F.", "Press F."),
            ("Hey, lights off. Play music.", "Hey, lights off. Play music."),
            ("Open Brave. Play music.", "Open Brave. Play music."),
            ("Hey David. Nice to meet you.", "Hey David. Nice to meet you."),
        ] {
            assert_eq!(drop_greeting(t), want, "{t}");
        }
    }
}
