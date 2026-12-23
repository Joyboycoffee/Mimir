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

fn sentences(text: &str) -> Vec<&str> {
    pieces(text, &['.', '!', '?', ';', '\u{2026}'])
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
    sure(cmd) || (words(cmd).len() >= 2 && crate::desk::is_complete_command(cmd))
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
        Some("no") => w.len() == 1 || w[1..].iter().any(|x| has(TAKES_BACK, x) || matches!(x.as_str(), "please" | "it" | "that" | "you" | "i")),
        Some(first) => has(TAKES_BACK, first) || w.iter().any(|x| matches!(x.as_str(), "dont" | "cancel" | "nevermind")),
        None => false,
    }
}

fn is_question(s: &str) -> bool {
    s.trim_end().ends_with('?') || words(s).first().is_some_and(|w| has(ASKS, w))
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
        let on = match w.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["turn" | "switch", "it" | "them", "back", p @ ("on" | "off")] | ["turn" | "switch", "it" | "them", p @ ("on" | "off")]
            | ["turn" | "switch", p @ ("on" | "off"), "it"] => Some(p),
            _ => None,
        };
        if let Some(on) = on.filter(|_| words(q).iter().any(|w| matches!(w.as_str(), "light" | "lights" | "tubelight"))) {
            return Some(format!("turn {} the light", on));
        }
    }
    let mut found: Option<(usize, String)> = None;
    for (i, s) in all.iter().enumerate() {
        match (in_sentence(s), &found) {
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
        let same = in_sentence(s).is_some();
        let another = !same && w.len() >= 2 && has(STARTS, &w[0]);
        i != at && !same && (is_question(s) || another || (i > at && takes_back(s) && (i == at + 1 || w.len() <= 4)))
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

/// What a request left out, so Mimir asks for it: "Open...", "search for something", "the volume by five percent".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    App,
    Search,
    VolumeBy(i32),
}

impl Left {
    pub fn of(text: &str) -> Option<Left> {
        if crate::pc::opens_what(text) {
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
            Left::App if has(STARTS, &w[0]) => None,
            Left::App => Some(format!("open {}", answer.trim())),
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
    let command = words(rest).first().is_some_and(|w| has(STARTS, w)) || crate::multi::starts_as_command(rest);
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
