//! Everyday requests in other words, English and Hindi: "kill the lights", "it's too loud", "shut down the PC",
//! "गाना बंद करो". Up to 24 Dec all of these went to the chat model, which costs one of its few requests a day, takes a
//! second or two, and now and then said it had done what it had not. A request comes here only when no other rule knew it,
//! and only when every word of it fits: anything more ("kill the lights in the video") is left to the chat model.

use crate::home::Speed;

/// What an everyday request comes down to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Basic {
    /// The same order in words the other rules know.
    Order(String),
    /// "Turn off the light and the fan", "turn everything off": one after the other
    Orders(Vec<String>),
    /// "Toggle the light"
    ToggleLight,
    /// "Fan speed 80", "make the fan slower"
    Fan(Speed),
    /// "It's hot in here", "it's cold in here": shall the fan go on or off?
    TooHot,
    TooCold,
    /// "Restart the PC": only after a yes.
    Power(Power),
    /// "Cancel the shutdown"
    CancelPower,
    /// "Close this window"; `tab`: only "close this", which in a browser is the page
    CloseFront { tab: bool },
    /// "Close all windows": they only go out of the way
    CloseAll,
    Screenshot,
    Bluetooth(bool),
    Wifi(bool),
    /// "Switch to headphones": words in the name of the device
    Sound(&'static str),
    /// "Turn it off" with nothing before it: what is meant?
    SwitchWhat(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    ShutDown,
    Restart,
    Sleep,
    LogOut,
}

impl Power {
    pub fn question(self) -> &'static str {
        match self {
            Power::ShutDown => "Shut the PC down, lad? Anything unsaved is lost.",
            Power::Restart => "Restart the PC, lad? Anything unsaved is lost.",
            Power::Sleep => "Put the PC to sleep, lad?",
            Power::LogOut => "Log you out of Windows, lad? Everything open gets closed.",
        }
    }

    /// "Yes", "yeah, do it", "restart": an "okay" or a "please" is not enough for this.
    pub fn confirmed_by(self, answer: &str) -> bool {
        const YES: &[&str] = &["yes", "yeah", "yep", "yup", "sure", "confirm", "absolutely", "definitely", "हां", "haan"];
        let w = words(answer);
        let said = w.join(" ");
        !crate::desk::says_no(answer)
            && (w.iter().any(|x| YES.contains(&x.as_str())) || ["do it", "go ahead", "go for it"].iter().any(|p| said.contains(p)) || read(answer) == Some(Basic::Power(self)))
    }

    /// The action in pc.rs, and what to say when it is on its way.
    pub fn action(self) -> (&'static str, &'static str) {
        match self {
            Power::ShutDown => ("shutdown", "Shutting down in 30 seconds, lad. Say cancel the shutdown if you change your mind."),
            Power::Restart => ("restart", "Restarting in 30 seconds, lad. Say cancel the shutdown if you change your mind."),
            Power::Sleep => ("sleep_pc", "Right, lad, the PC goes to sleep in a few seconds."),
            Power::LogOut => ("log_out", "Right, lad, logging you out in a few seconds."),
        }
    }
}

/// Lowercase words without apostrophes ("I'm" -> "im"). Hindi words keep their vowel signs, but not the dot below and
/// other small signs that speech-to-text writes now one way, now the other.
pub fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    for c in text.chars().chain([' ']) {
        match c {
            '\'' | '\u{2019}' | '\u{93c}' | '\u{200c}' | '\u{200d}' => {}
            '\u{901}' => word.push('\u{902}'),
            '%' => {
                out.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
                out.push("percent".into());
            }
            '\u{958}'..='\u{95f}' => word.push(without_dot(c)),
            '\u{900}'..='\u{963}' | '\u{966}'..='\u{97f}' => word.push(c),
            c if c.is_alphanumeric() => word.extend(c.to_lowercase()),
            _ => out.extend((!word.is_empty()).then(|| std::mem::take(&mut word))),
        }
    }
    out
}

/// क़ -> क and so on, the letters that carry the dot in them.
fn without_dot(c: char) -> char {
    match c {
        '\u{958}' => 'क',
        '\u{959}' => 'ख',
        '\u{95a}' => 'ग',
        '\u{95b}' => 'ज',
        '\u{95c}' => 'ड',
        '\u{95d}' => 'ढ',
        '\u{95e}' => 'फ',
        _ => 'य',
    }
}

/// Said before a request without changing it.
const BEFORE: &[&str] = &[
    "hey mimir", "hey", "mimir", "please", "can you please", "could you please", "would you please", "can you", "could you", "would you", "will you",
    "you can", "you may", "kindly", "just", "now", "okay", "ok", "alright", "so", "um", "uh", "er", "hmm", "oh", "well", "and", "then", "also", "but", "yeah",
    "yes", "actually", "maybe", "quickly", "quick", "go ahead and", "i want you to", "i need you to", "i would like you to", "id like you to", "i told you to",
    "i asked you to", "i said", "lets", "man", "bro", "brother", "lad", "mate", "dude", "buddy", "my friend", "my man", "yo", "भाई", "अरे", "जरा", "प्लीज", "मिमिर",
    "bhai", "arey", "zara", "yaar",
];

/// Said after it.
const AFTER: &[&str] = &[
    "please", "now", "right now", "for me", "man", "bro", "brother", "lad", "mate", "dude", "buddy", "mimir", "thanks", "thank you", "okay", "ok", "quickly",
    "quick", "real quick", "will you", "would you", "can you", "could you", "then", "already", "my friend", "भाई", "प्लीज", "यार", "ना", "bhai", "yaar", "na",
];

/// The words of a request without the polite ones around it.
pub fn core(text: &str) -> Vec<String> {
    let all = words(text);
    let mut w: &[String] = &all;
    let starts = |w: &[String], p: &str| {
        let n = p.split(' ').count();
        (w.len() > n && p.split(' ').zip(w).all(|(a, b)| a == b)).then_some(n)
    };
    let ends = |w: &[String], p: &str| {
        let n = p.split(' ').count();
        (w.len() > n && p.split(' ').zip(&w[w.len() - n..]).all(|(a, b)| a == b)).then_some(n)
    };
    loop {
        if let Some(n) = BEFORE.iter().filter_map(|p| starts(w, p)).max() {
            w = &w[n..];
        } else if let Some(n) = AFTER.iter().filter_map(|p| ends(w, p)).max() {
            w = &w[..w.len() - n];
        } else {
            return w.to_vec();
        }
    }
}

const LIGHT_ON: &str = "turn on the tube light";
const LIGHT_OFF: &str = "turn off the tube light";

/// Whole requests, without the polite words, and the order each one stands for.
const SAME: &[(&str, &[&str])] = &[
    (
        LIGHT_OFF,
        &[
            "kill the light", "kill the lights", "cut the light", "cut the lights", "kill lights", "lights out", "light out", "turn the light out",
            "turn the lights out", "turn out the light", "turn out the lights", "put out the light", "put out the lights", "put the lights out", "make it dark",
            "make the room dark", "make it dark in here", "make it darker", "close the light", "close the lights", "close the tube light", "off the light",
            "off the lights", "off light", "off lights", "off the tube light", "stop the light", "stop the lights", "shut the light", "shut the lights",
            "shut down the light", "shut down the lights", "no light", "no lights", "no more light", "disable the light",
            "disable the lights", "deactivate the lights", "its too bright", "its too bright in here", "too bright", "too bright in here", "its very bright in here",
            "the light is too bright", "the lights are too bright", "i dont need the light", "i dont need the lights", "i dont need the light anymore",
            "i dont want the light", "all lights off", "every light off",
        ],
    ),
    (
        LIGHT_ON,
        &[
            "on the light", "on the lights", "on light", "on lights", "on the tube light", "open the light", "open the lights", "open the tube light",
            "start the light", "start the lights", "start the tube light", "give me light", "give me some light", "give me a light", "give some light",
            "some light", "i need light", "can i have some light", "i need some light", "i need the light", "i need the lights",
            "i want light", "i want some light", "i want the light", "i want the lights", "let there be light", "make it bright", "make it brighter",
            "make it bright in here", "light it up", "light up the room", "light the room", "light up my room", "brighten the room", "brighten it up",
            "enable the light", "enable the lights", "activate the lights", "its too dark", "its too dark in here", "too dark", "too dark in here",
            "its dark in here", "its very dark in here", "its so dark in here", "the room is too dark", "the room is dark", "its getting dark in here",
            "i cant see anything", "i cannot see anything", "all lights on", "every light on", "hit the lights",
        ],
    ),
    (
        "decrease the volume by 15 percent",
        &[
            "its too loud", "too loud", "thats too loud", "this is too loud", "its very loud", "its so loud", "its loud", "its a bit loud", "its a little loud",
            "its a bit too loud", "its a little too loud", "the music is too loud", "the song is too loud", "the video is too loud", "the sound is too loud",
            "the volume is too loud", "the volume is too high", "the sound is too high", "volume is too high", "my ears hurt", "not so loud", "less loud",
            "make it less loud", "make it quiet", "youre too loud", "you are too loud", "youre loud",
        ],
    ),
    (
        "increase the volume by 15 percent",
        &[
            "its too quiet", "too quiet", "its very quiet", "its so quiet", "its a bit quiet", "its a little quiet", "its too low", "its too soft",
            "the music is too quiet", "the song is too quiet", "the video is too quiet", "the sound is too quiet", "the sound is too low", "the music is too low",
            "the volume is too low", "volume is too low", "the volume is low", "i cant hear it", "i cannot hear it", "i cant hear the music",
            "i cant hear the song", "i cant hear the video", "i cant hear anything", "i cannot hear anything", "i can barely hear it", "i can hardly hear it",
            "i cant hear you", "i cannot hear you", "i can barely hear you", "youre too quiet", "you are too quiet", "make it loud",
        ],
    ),
    (
        "resume the music",
        &[
            "continue", "carry on", "continue it", "continue this", "continue that", "continue the playback", "continue from there", "continue where i left off",
            "presume", "presume playback", "presume the playback", "presume playing", "presume the music", "presume the song", "presume it", "resume where i left off",
            "start the music", "start music", "start the song", "start the playback", "start playing", "start playing music", "some music", "put some music", "put the music on", "put music on", "turn on the music", "turn on some music", "turn the music on", "music on",
            "i want to listen to music", "i want to listen to some music", "i want to listen music", "i wanna listen to music", "i wanna listen to some music",
            "i wanna hear music", "i wanna hear some music", "i want to hear music", "i want to hear some music", "i want to hear a song", "i wanna hear a song",
            "i want music", "i want some music", "i need music", "i need some music", "i feel like music", "i would like to hear some music",
            "i would like some music", "id like some music", "id like to hear some music", "hear some music", "have some music", "listen to music",
            "listen to some music", "give me music", "give me some music", "give me a song", "where is my music", "wheres my music", "where is the music",
            "wheres the music", "its been a sec so where is my music", "bring back the music", "bring the music back", "play something", "play me something",
            "play something nice", "play something good", "play something cool", "play anything", "play whatever", "play me a song", "play a song",
            "play me some music", "play some songs", "play songs", "play a tune", "play my music", "play my songs", "play my song", "play my favourite song",
            "play my favorite song", "play my favourite songs", "play my favorite songs", "play my favourites", "play my favorites", "play my playlist",
        ],
    ),
    (
        "pause the music",
        &[
            "no more music", "enough music", "kill the music", "cut the music", "silence the music", "quiet the music", "shut off the music", "shut the music off",
            "shut the music", "shut down the music", "end the music", "end the song", "hold the music", "freeze the music", "the music can stop", "i dont want music",
            "i dont want music anymore", "close the music", "close the song", "stop everything playing", "stop whatever is playing",
            "stop all music", "pause everything", "stop the audio", "stop the sound", "pause playing",
        ],
    ),
    (
        "show desktop",
        &[
            "show me the desktop", "show me my desktop", "show my desktop", "show the desktop", "go to the desktop", "go to my desktop", "go to desktop",
            "take me to the desktop", "take me to my desktop", "switch to the desktop", "switch to desktop", "open the desktop", "back to the desktop",
            "go back to the desktop", "hide everything", "hide all windows", "hide all the windows", "hide the windows", "clear the screen", "clear my screen",
            "minimize all windows", "minimize all the windows", "minimise all windows", "minimise everything", "minimize everything", "i want to see the desktop",
            "i want to see my desktop", "desktop",
        ],
    ),
    ("how much time is left", &["how long is left", "how long left"]),
];

/// The light and the player in Hindi, in Hindi letters or in Latin ones.
fn hindi(w: &[String]) -> Option<&'static str> {
    const LIGHT: &[&str] = &["लाइट", "लाईट", "लाइटें", "लाइट्स", "बत्ती", "बत्तियां", "ट्यूबलाइट", "ट्यूब", "light", "lights", "batti", "tubelight", "tube"];
    const MUSIC: &[&str] = &["गाना", "गाने", "गानें", "म्यूजिक", "म्युजिक", "संगीत", "सॉन्ग", "gaana", "gana", "gaane", "gane", "music", "song"];
    const FAN: &[&str] = &["पंखा", "पंखे", "फैन", "pankha", "pankhe", "fan"];
    const LOUDNESS: &[&str] = &["आवाज", "वॉल्यूम", "वाल्यूम", "awaaz", "awaz", "aawaz", "volume"];
    const ON: &[&str] = &["चालू", "चालु", "जला", "जलाओ", "जलाना", "जलादो", "ऑन", "on", "chalu", "chaalu", "jalao", "jala"];
    const OFF: &[&str] = &["बंद", "बन्द", "बुझा", "बुझाओ", "बुझादो", "ऑफ", "band", "bandh", "bujhao", "bujha", "off"];
    const PLAY: &[&str] = &["चलाओ", "चला", "बजाओ", "बजा", "चलाना", "बजाना", "शुरू", "प्ले", "chalao", "chala", "bajao", "baja", "shuru", "play"];
    const STOP: &[&str] = &["बंद", "बन्द", "रोको", "रोक", "पॉज", "रुको", "band", "bandh", "roko", "rok", "pause", "stop"];
    const NEXT: &[&str] = &["अगला", "अगले", "दूसरा", "बदलो", "बदल", "नेक्स्ट", "agla", "agle", "dusra", "doosra", "badlo", "badal", "next"];
    const BACK: &[&str] = &["पिछला", "पिछले", "pichla", "pichle"];
    const UP: &[&str] = &["बढ़ाओ", "बढाओ", "बढ़ा", "बढा", "तेज", "ज्यादा", "ऊंची", "badhao", "badha", "tez", "tej", "zyada"];
    const DOWN: &[&str] = &["कम", "धीमी", "धीमा", "धीरे", "घटाओ", "घटा", "kam", "dheemi", "dheema", "dhima", "ghatao"];
    // these make it a Hindi sentence, and carry nothing
    const SMALL: &[&str] = &[
        "करो", "कर", "दो", "दे", "दीजिए", "कीजिए", "करना", "करदो", "को", "की", "का", "वाला", "मेरा", "मेरी", "मेरे", "कमरे", "रूम", "ये", "यह", "वो", "अभी", "जाओ", "थोड़ा",
        "थोडा", "थोड़ी", "थोडी", "और", "फिर", "से", "सा", "कोई", "वापस", "लगाओ", "लगा", "karo", "kar", "do", "de", "dijiye", "kijiye", "karna", "kardo", "ko", "ki", "ka", "wala", "mera",
        "meri", "mere", "kamre", "room", "ye", "yeh", "abhi", "thoda", "thodi", "phir", "se", "koi", "lagao", "laga",
    ];
    let has = |list: &[&str]| w.iter().any(|x| list.contains(&x.as_str()));
    let speaks = w.iter().any(|x| x.chars().any(|c| ('\u{900}'..='\u{97f}').contains(&c)))
        || has(&["karo", "kar", "kardo", "do", "dijiye", "kijiye", "jalao", "jala", "bujhao", "chalao", "bajao", "roko", "badhao", "chalu", "chaalu", "agla", "pichla"]);
    if w.len() < 2 || w.len() > 9 || !speaks {
        return None;
    }
    let only = |lists: &[&[&str]]| w.iter().all(|x| SMALL.contains(&x.as_str()) || lists.iter().any(|l| l.contains(&x.as_str())));
    if has(LIGHT) && only(&[LIGHT, ON, OFF]) {
        return match (has(ON), has(OFF)) {
            (true, false) => Some(LIGHT_ON),
            (false, true) => Some(LIGHT_OFF),
            _ => None,
        };
    }
    if has(FAN) && only(&[FAN, ON, OFF, &["चला", "चलाओ", "chala", "chalao"]]) {
        return if has(OFF) { Some("turn off the fan") } else { (w.len() > 1).then_some("turn on the fan") };
    }
    if has(LOUDNESS) && only(&[LOUDNESS, UP, DOWN]) {
        return match (has(UP), has(DOWN)) {
            (true, false) => Some("increase the volume by 15 percent"),
            (false, true) => Some("decrease the volume by 15 percent"),
            _ => None,
        };
    }
    if has(MUSIC) {
        if has(NEXT) && only(&[MUSIC, NEXT, PLAY]) {
            return Some("next song");
        }
        if has(BACK) && only(&[MUSIC, BACK, PLAY]) {
            return Some("previous song");
        }
        if has(STOP) && only(&[MUSIC, STOP]) {
            return Some("pause the music");
        }
        if only(&[MUSIC, PLAY, ON]) && (has(PLAY) || has(ON)) {
            return Some("resume the music");
        }
    }
    None
}

/// "Restart the computer", "shut down now", "put the PC to sleep", "log me out". Not "good night", which is a wish of its
/// own, and not the server or another device.
fn power(w: &[&str]) -> Option<Basic> {
    const PC: &[&str] = &["pc", "computer", "system", "desktop", "windows", "machine"];
    let its = |rest: &[&str]| match rest {
        [] => true,
        [p] => PC.contains(p),
        ["the" | "my" | "this" | "our", p] => PC.contains(p),
        ["the" | "my" | "this" | "our", "whole", p] => PC.contains(p),
        _ => false,
    };
    let does = |verb: &[&str]| w.starts_with(verb) && its(&w[verb.len()..]);
    // the PC has to be named where the verb alone may mean something else
    let names = |verb: &[&str]| w.len() > verb.len() && does(verb);
    // "turn the pc off", "shut my computer down", "put the pc to sleep"
    let around = |first: &[&str], last: &[&str]| {
        w.len() > first.len() + last.len() && w.starts_with(first) && w.ends_with(last) && its(&w[first.len()..w.len() - last.len()])
    };
    if w.first().is_some_and(|x| matches!(*x, "cancel" | "abort" | "stop" | "dont" | "undo")) {
        let what = ["shutdown", "restart", "reboot"];
        let named = w[1..].iter().any(|x| what.contains(x)) || w[1..].windows(2).any(|p| p == ["shut", "down"] || p == ["shutting", "down"]);
        let small = ["the", "that", "this", "a", "shut", "down", "shutting", "shutdown", "restart", "restarting", "reboot", "pc", "computer", "my", "it"];
        return (named && w[1..].iter().all(|x| small.contains(x))).then_some(Basic::CancelPower);
    }
    let act = if does(&["shut", "down"]) || does(&["shutdown"]) || does(&["power", "off"]) || names(&["turn", "off"]) || names(&["switch", "off"])
        || names(&["shut", "off"]) || around(&["turn"], &["off"]) || around(&["switch"], &["off"]) || around(&["shut"], &["down"]) || around(&["power"], &["off"])
        || around(&["put"], &["off"])
    {
        Power::ShutDown
    } else if does(&["restart"]) || does(&["reboot"]) || does(&["reset"]) && w.len() > 1 || names(&["re", "start"]) {
        Power::Restart
    } else if names(&["sleep"]) || around(&["put"], &["to", "sleep"]) || around(&["put"], &["in", "sleep", "mode"]) || around(&["put"], &["on", "sleep"])
        || around(&["let"], &["sleep"]) || matches!(w, ["sleep", "mode"] | ["go", "to", "sleep", "mode"] | ["turn", "on", "sleep", "mode"] | ["enter", "sleep", "mode"])
    {
        Power::Sleep
    } else if matches!(w, ["log", "out" | "off"] | ["logout" | "logoff"] | ["sign", "out" | "off"] | ["log", "me", "out" | "off"] | ["sign", "me", "out"])
        || matches!(w, ["log" | "sign", "out", "of", rest @ ..] if its(rest) && !rest.is_empty())
    {
        Power::LogOut
    } else {
        return None;
    };
    Some(Basic::Power(act))
}

/// "Turn on bluetooth", "wifi off", "switch the audio to my headphones".
fn radio_or_sound(w: &[&str]) -> Option<Basic> {
    const SMALL: &[&str] = &[
        "turn", "switch", "put", "shut", "the", "my", "on", "off", "enable", "disable", "activate", "deactivate", "connect", "start", "stop", "pc", "of", "this",
        "computer", "bluetooth", "blue", "tooth", "wifi", "wi", "fi", "to",
    ];
    let has = |x: &str| w.contains(&x);
    let blue = has("bluetooth") || w.windows(2).any(|p| p == ["blue", "tooth"]);
    let wifi = has("wifi") || w.windows(2).any(|p| p == ["wi", "fi"]);
    if (blue ^ wifi) && w.len() >= 2 && w.iter().all(|x| SMALL.contains(x)) {
        let on = has("on") || has("enable") || has("activate") || has("start");
        let off = has("off") || has("disable") || has("deactivate") || has("stop");
        return (on ^ off).then_some(if blue { Basic::Bluetooth(on) } else { Basic::Wifi(on) });
    }
    const OUT: &[(&str, &[&str])] = &[
        ("headphone", &["headphone", "headphones", "earphone", "earphones", "headset", "earbuds", "earbud", "buds", "airpods"]),
        ("speaker", &["speaker", "speakers"]),
    ];
    const AROUND: &[&str] = &[
        "switch", "change", "move", "put", "use", "play", "send", "set", "route", "turn", "the", "my", "to", "on", "over", "through", "back", "audio", "sound", "output",
        "music", "it", "device", "from", "and",
    ];
    let named: Vec<(&'static str, &[&str])> = OUT.iter().copied().filter(|(_, l)| w.iter().any(|x| l.contains(x))).collect();
    if let [(name, list)] = named[..] {
        let verb = w.first().is_some_and(|x| matches!(*x, "switch" | "change" | "move" | "put" | "use" | "play" | "send" | "set" | "route"));
        // "turn on the speakers" would be about a device with a switch
        if verb && w.len() >= 2 && w.iter().all(|x| list.contains(x) || AROUND.contains(x)) {
            return Some(Basic::Sound(name));
        }
    }
    None
}

/// "Close this", "close the window".
fn close(w: &[&str]) -> Option<Basic> {
    let ["close" | "quit" | "exit" | "shut", rest @ ..] = w else { return None };
    let one = matches!(
        rest,
        ["this" | "that"] | ["this" | "that" | "the" | "current", "window" | "app" | "program" | "application"] | ["window"]
            | ["the", "current" | "front" | "active" | "open", "window" | "app" | "program"] | ["this", "one"] | ["the", "window", "in", "front"]
            | ["what", "is", "open"] | ["the", "app", "in", "front"]
    );
    let all = matches!(
        rest,
        ["everything"] | ["all"] | ["all", "windows" | "apps" | "programs" | "applications"] | ["all", "the" | "my" | "of", "windows" | "apps" | "programs" | "them"]
            | ["the", "windows"] | ["all", "open", "windows" | "apps"] | ["every", "window" | "app"] | ["all", "the", "open", "windows" | "apps"] | ["everything", "open"]
            | ["everything", "on", "the" | "my", "screen"] | ["all", "of", "the", "windows"]
    );
    match (one, all) {
        (true, _) => Some(Basic::CloseFront { tab: matches!(rest, ["this" | "that"] | ["this", "one"]) }),
        (_, true) => Some(Basic::CloseAll),
        _ => None,
    }
}

const SCREENSHOT: &[&str] = &[
    "screenshot", "take a screenshot", "take screenshot", "take a screen shot", "screen shot", "take the screenshot", "make a screenshot", "grab a screenshot",
    "capture the screen", "capture my screen", "capture screen", "screen capture", "take a picture of the screen", "take a picture of my screen",
    "take a photo of the screen", "take a screenshot of the screen", "take a screenshot of my screen", "take a screenshot of this", "screenshot this",
    "save a screenshot", "take a full screenshot", "get a screenshot",
];

/// What the request comes down to, when that is one of these everyday things and nothing more.
pub fn read(text: &str) -> Option<Basic> {
    let w = core(text);
    if w.is_empty() || w.len() > 14 {
        return None;
    }
    let said = w.join(" ");
    if let Some((order, _)) = SAME.iter().find(|(_, list)| list.contains(&said.as_str())) {
        return Some(Basic::Order(order.to_string()));
    }
    if let Some(order) = hindi(&w) {
        return Some(Basic::Order(order.to_string()));
    }
    if SCREENSHOT.contains(&said.as_str()) {
        return Some(Basic::Screenshot);
    }
    let v: Vec<&str> = w.iter().map(String::as_str).collect();
    // "light, please": the bare word is a question back ("on or off?"), with a please it is a wish
    if words(text).iter().any(|x| x == "please") {
        match said.as_str() {
            "light" | "lights" | "the light" | "the lights" | "tube light" | "tubelight" | "the tube light" => return Some(Basic::Order(LIGHT_ON.into())),
            "music" | "the music" => return Some(Basic::Order("resume the music".into())),
            _ => {}
        }
    }
    match v[..] {
        ["toggle" | "flip" | "change", "the" | "my", "light" | "lights" | "tubelight"] | ["toggle", "the", "tube", "light"] | ["toggle", "light" | "lights"] => {
            return Some(Basic::ToggleLight)
        }
        ["turn" | "switch" | "make", "it" | "them" | "that" | "this", p @ ("on" | "off")] | ["turn" | "switch", p @ ("on" | "off"), "it" | "them" | "that" | "this"]
        | ["turn" | "switch", p @ ("on" | "off")] => return Some(Basic::SwitchWhat(p == "on")),
        _ => {}
    }
    if TOO_HOT.contains(&said.as_str()) {
        return Some(Basic::TooHot);
    }
    if TOO_COLD.contains(&said.as_str()) {
        return Some(Basic::TooCold);
    }
    power(&v)
        .or_else(|| radio_or_sound(&v))
        .or_else(|| close(&v))
        .or_else(|| crate::home::fan_speed(&v).map(Basic::Fan))
        .or_else(|| two_devices(&v).map(Basic::Orders))
        .or_else(|| in_known_words(&v).map(Basic::Order))
}

const TOO_HOT: &[&str] = &[
    "its hot in here", "its too hot in here", "its so hot in here", "its very hot in here", "its really hot in here", "its hot here", "its too hot", "its so hot",
    "its really hot", "its getting hot in here", "its getting hot", "the room is hot", "the room is too hot", "its hot in this room", "its hot in the room",
    "im feeling hot", "i feel hot", "its warm in here", "its too warm in here", "its boiling in here", "it is hot in here", "it is too hot in here", "its stuffy in here",
    "i need some air", "i need air", "गर्मी लग रही है", "बहुत गर्मी है", "garmi lag rahi hai", "bahut garmi hai",
];
const TOO_COLD: &[&str] = &[
    "its cold in here", "its too cold in here", "its so cold in here", "its very cold in here", "its really cold in here", "its freezing in here", "its freezing",
    "the room is cold", "the room is too cold", "its chilly in here", "its getting cold in here", "its cold in this room", "it is cold in here", "im freezing",
    "ठंड लग रही है", "बहुत ठंड है", "thand lag rahi hai", "bahut thand hai",
];

/// "Turn off the light and the fan", "turn on the light and off the fan", "everything off".
fn two_devices(w: &[&str]) -> Option<Vec<String>> {
    const ALL: &[&str] = &["everything", "all", "both"];
    let order = |on: bool, what: &str| format!("turn {} the {}", if on { "on" } else { "off" }, what);
    let state = |x: &str| match x {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    };
    let every = match w {
        ["turn" | "switch" | "put" | "shut", p, all] | ["turn" | "switch" | "put" | "shut", all, p] | [all, p] if ALL.contains(all) => state(p),
        ["turn" | "switch" | "put" | "shut", p, "all" | "both", "of", "them"] | ["turn" | "switch" | "put", "them", "all", p] => state(p),
        ["turn" | "switch" | "put" | "shut", p, "everything", "in", "the" | "my" | "this", "room"] | ["turn" | "switch" | "put", "everything", "in", "the" | "my" | "this", "room", p] => state(p),
        _ => None,
    };
    if let Some(on) = every {
        return Some(vec![order(on, "tube light"), order(on, "fan")]);
    }
    const LIGHT: &[&str] = &["light", "lights", "tubelight", "lamp"];
    if !w.iter().any(|x| LIGHT.contains(x)) || !w.iter().any(|x| matches!(*x, "fan" | "fans")) || !w.iter().any(|x| matches!(*x, "and" | "also")) {
        return None;
    }
    // what is said once counts for both: "turn on the light and the fan"
    let (mut on, mut waits, mut out) = (None, Vec::new(), Vec::new());
    for x in w {
        match *x {
            "turn" | "switch" | "put" | "shut" | "and" | "also" | "the" | "my" | "then" | "tube" | "silent" | "room" | "bedroom" | "both" | "ceiling" => {}
            "on" | "off" => {
                on = state(x);
                out.extend(waits.drain(..).map(|d: &str| order(x == &"on", d)));
            }
            "fan" | "fans" => waits.push("fan"),
            l if LIGHT.contains(&l) => waits.push("tube light"),
            _ => return None,
        }
        // "turn on the light": the state stood before the device
        if let (Some(on), true) = (on, w.first().is_some_and(|f| matches!(*f, "turn" | "switch" | "put" | "shut")) && w.get(1).is_some_and(|s| state(s).is_some())) {
            out.extend(waits.drain(..).map(|d: &str| order(on, d)));
        }
    }
    (waits.is_empty() && out.len() == 2 && out[0][out[0].len() - 3..] != out[1][out[1].len() - 3..]).then_some(out)
}

const WEEKDAYS: &[&str] = &["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
const MONTHS: &[&str] = &[
    "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december", "jan", "feb", "mar", "apr", "jun", "jul",
    "aug", "sep", "sept", "oct", "nov", "dec",
];

/// "Tomorrow", "on monday", "on the 15th of december", "this weekend": the words of a day and nothing else.
fn is_a_day(w: &[&str]) -> bool {
    let w = if let ["on" | "for", r @ ..] = w { r } else { w };
    let number = |x: &str| x.trim_end_matches("st").trim_end_matches("nd").trim_end_matches("rd").trim_end_matches("th").parse::<u32>().is_ok_and(|n| (1..=31).contains(&n));
    match w {
        ["today" | "tomorrow" | "tonight"] | ["the", "day", "after", "tomorrow"] | ["day", "after", "tomorrow"] => true,
        [d] | ["this" | "next" | "coming", d] | ["the", "coming" | "next", d] => WEEKDAYS.contains(d),
        ["the", n, "of", m] | ["the", n, m] | [n, "of", m] | [n, m] if number(n) => MONTHS.contains(m),
        [m, n] | [m, "the", n] if number(n) => MONTHS.contains(m),
        _ => false,
    }
}

/// The day after one of the beginnings in `starts`.
fn day_after<'a>(w: &[&'a str], starts: &[&str]) -> Option<String> {
    starts.iter().find_map(|s| {
        let s: Vec<&str> = s.split(' ').collect();
        let rest = w.strip_prefix(&s[..])?;
        is_a_day(rest).then(|| if matches!(rest.first(), Some(&"on" | &"for")) { rest[1..].join(" ") } else { rest.join(" ") })
    })
}

/// Requests that only need other words: the day's plan, a search on the web, a program to start.
fn in_known_words(w: &[&str]) -> Option<String> {
    const PLANS: &[&str] = &[
        "what do i have", "what have i got", "do i have anything", "do i have anything planned", "do i have something", "do i have any plans", "do i have plans",
        "have i got anything", "am i free", "am i busy", "whats my plan", "what is my plan", "what are my plans", "whats the plan", "what is the plan", "whats planned",
        "what is planned", "whats on", "what is on", "is there anything", "is anything on", "is there anything planned", "anything", "anything planned", "whats happening",
        "tell me my plan", "tell me my plans", "what am i doing", "what do i have to do", "do i have to do anything", "is there something",
    ];
    if let Some(day) = day_after(w, PLANS) {
        return Some(format!("what is on my schedule {day}"));
    }
    let said = w.join(" ");
    if matches!(
        said.as_str(),
        "when is my next event" | "whats my next event" | "what is my next event" | "when is my next meeting" | "what is my next meeting" | "whats my next meeting"
            | "when is my next appointment" | "whats coming up" | "what is coming up" | "do i have anything coming up" | "anything coming up" | "whats next on my list"
    ) {
        return Some("what are my upcoming events".into());
    }
    // "add a meeting tomorrow at 5 pm"
    const THINGS: &[&str] = &["meeting", "class", "exam", "interview", "party", "test", "call", "lecture", "event", "trip", "lunch", "dinner", "birthday", "deadline", "dentist", "doctor"];
    if let ["add" | "schedule" | "put" | "create" | "note", rest @ ..] = w {
        let dated = (0..rest.len()).any(|i| is_a_day(&rest[i..=i]) || i + 1 < rest.len() && is_a_day(&rest[i..=i + 1])) || rest.iter().any(|x| matches!(*x, "am" | "pm"));
        let where_to = rest.iter().any(|x| matches!(*x, "schedule" | "calendar" | "agenda" | "list" | "note" | "notes" | "playlist"));
        if dated && !where_to && rest.len() <= 14 && rest.iter().any(|x| THINGS.contains(x)) {
            return Some(format!("add {} to my schedule", rest.join(" ")));
        }
    }
    const LOOK_UP: &[&str] = &["look up", "check online for", "search online for", "look online for", "search the web for", "search the internet for", "find online"];
    for lead in LOOK_UP {
        let l: Vec<&str> = lead.split(' ').collect();
        if let Some(what) = w.strip_prefix(&l[..]).filter(|r| !r.is_empty()) {
            return Some(format!("search google for {}", what.join(" ")));
        }
    }
    if let ["check" | "search" | "look", what @ .., "online"] = w {
        let what = if let ["for" | "up", r @ ..] = what { r } else { what };
        if !what.is_empty() {
            return Some(format!("search google for {}", what.join(" ")));
        }
    }
    // "run notepad"
    if let ["run" | "execute" | "fire", rest @ ..] = w {
        let rest = if let ["up", r @ ..] = rest { r } else { rest };
        let rest = if let ["the" | "my", r @ ..] = rest { r } else { rest };
        let name = rest.join(" ");
        if !name.is_empty() && rest.len() <= 4 && crate::pc::knows_app(&name) {
            return Some(format!("open {name}"));
        }
    }
    // "open WhatsApp on her phone": "my phone" as it was heard
    if let ["open" | "launch" | "start", app @ .., "on", "her" | "his" | "the" | "our", "phone"] = w {
        if (1..=3).contains(&app.len()) {
            return Some(format!("open {} on my phone", app.join(" ")));
        }
    }
    None
}

/// "Play something nice", "play my playlist": his music goes on. Asked before the Spotify search, which looked for a song
/// of that name.
pub fn his_own_music(text: &str) -> bool {
    let said = core(text).join(" ");
    let said = said.strip_suffix(" on spotify").unwrap_or(&said);
    const ALSO: &[&str] = &["play my liked songs", "play my liked playlist", "play liked songs", "play the playlist", "play my spotify playlist", "play from my playlist", "play my list"];
    said.starts_with("play ") && (ALSO.contains(&said) || SAME.iter().any(|(order, list)| *order == "resume the music" && list.contains(&said)))
}

/// "Continue", "go on": also what somebody says who wants to hear more of an answer.
pub fn may_mean_the_talk(text: &str) -> bool {
    matches!(core(text).join(" ").as_str(), "continue" | "carry on" | "go on" | "keep going" | "continue it" | "continue that" | "continue this" | "presume" | "resume")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(s: &str) -> Option<&'static str> {
        match read(s) {
            Some(Basic::Order(o)) => SAME.iter().map(|x| x.0).chain(["turn on the fan", "turn off the fan", "next song", "previous song"]).find(|x| *x == o),
            _ => None,
        }
    }

    fn reworded(s: &str) -> Option<String> {
        match read(s) {
            Some(Basic::Order(o)) => Some(o),
            _ => None,
        }
    }

    #[test]
    fn words_of_both_languages() {
        assert_eq!(words("I'm here, what's 50% of it?"), ["im", "here", "whats", "50", "percent", "of", "it"]);
        assert_eq!(words("शुक्रिया! लाइट बंद करो।"), ["शुक्रिया", "लाइट", "बंद", "करो"]);
        assert_eq!(words("ज़्यादा"), words("ज्यादा"));
        assert_eq!(core("Hey Mimir, can you please kill the lights now, man?"), ["kill", "the", "lights"]);
        assert_eq!(core("please"), ["please"]);
    }

    #[test]
    fn every_order_is_one_the_rules_know() {
        for (order, said) in SAME {
            let known = crate::home::detect_device_plan(order, None).is_some()
                || crate::pc::parse_volume_command(order).is_some()
                || crate::media::parse(order).is_some()
                || crate::timer::parse_timer_intent(order).is_some()
                || *order == "show desktop";
            assert!(known, "{order}");
            for s in *said {
                // written the way `core` leaves them, or they would never match
                assert_eq!(&core(s).join(" "), s);
            }
        }
    }

    #[test]
    fn the_light_and_the_music_in_other_words() {
        for s in ["Kill the lights.", "Make it dark, please.", "It's too bright in here, man.", "Can you close the light?", "Lights out."] {
            assert_eq!(order(s), Some(LIGHT_OFF), "{s}");
        }
        for s in ["Then on the tube light.", "Give me some light.", "It's too dark in here.", "Light, please.", "Can I have some light, please?", "Open the light."] {
            assert_eq!(order(s), Some(LIGHT_ON), "{s}");
        }
        for s in ["Continue.", "Presume playback.", "I wanna hear some music, man.", "Play something nice.", "So, where is my music?"] {
            assert_eq!(order(s), Some("resume the music"), "{s}");
        }
        assert_eq!(order("It's too loud."), Some("decrease the volume by 15 percent"));
        assert_eq!(order("I can't hear it."), Some("increase the volume by 15 percent"));
        assert_eq!(order("Can you show me the desktop?"), Some("show desktop"));
        for s in ["Kill the lights in the video.", "The light at the end of the tunnel.", "I need light bulbs.", "It's too loud outside.", "Make it dark mode.", "Continue with the story."] {
            assert_eq!(read(s), None, "{s}");
        }
    }

    #[test]
    fn hindi_orders() {
        for s in ["लाइट चालू करो", "लाइट जला दो।", "भाई, बत्ती जलाओ", "light chalu karo", "batti jala do", "ट्यूब लाइट चालू कर दो"] {
            assert_eq!(order(s), Some(LIGHT_ON), "{s}");
        }
        for s in ["लाइट बंद करो", "लाइट बंद कर दो।", "light band karo", "बत्ती बुझा दो", "Light band kar do bhai."] {
            assert_eq!(order(s), Some(LIGHT_OFF), "{s}");
        }
        assert_eq!(order("गाना बंद करो"), Some("pause the music"));
        assert_eq!(order("अगला गाना चलाओ"), Some("next song"));
        assert_eq!(order("गाना चलाओ"), Some("resume the music"));
        assert_eq!(order("आवाज़ कम करो"), Some("decrease the volume by 15 percent"));
        assert_eq!(order("पंखा चालू करो"), Some("turn on the fan"));
        assert_eq!(order("पंखा बंद कर दो"), Some("turn off the fan"));
        for s in ["तेरे लिए गाना चलाओ", "play the band", "light", "लाइट कैसी है", "band baja barat", "the band on the run", "do the light"] {
            assert_eq!(order(s), None, "{s}");
        }
    }

    #[test]
    fn power_only_for_this_pc() {
        let p = |s: &str| match read(s) {
            Some(Basic::Power(p)) => Some(p),
            _ => None,
        };
        for s in ["Shut down now.", "shutdown", "Turn off the PC.", "turn my computer off", "Power off.", "Shut down the computer, please.", "Switch the PC off."] {
            assert_eq!(p(s), Some(Power::ShutDown), "{s}");
        }
        for s in ["Um, please restart the computer for me.", "reboot", "Restart.", "restart my pc"] {
            assert_eq!(p(s), Some(Power::Restart), "{s}");
        }
        for s in ["Put the PC to sleep.", "sleep the computer", "sleep mode"] {
            assert_eq!(p(s), Some(Power::Sleep), "{s}");
        }
        assert_eq!(p("Log out."), Some(Power::LogOut));
        assert_eq!(read("Cancel the shutdown."), Some(Basic::CancelPower));
        assert_eq!(read("don't shut down"), Some(Basic::CancelPower));
        for s in [
            "Good night.", "sleep", "Go to sleep.", "I'm going to sleep.", "sleep. Stay.", "Shut down the server.", "Restart the router.", "Restart the song.",
            "Turn off the lights.", "Turn off the TV.", "Turn off.", "Should I restart the PC?", "Shut the door.", "Turn off the monitor.", "Cancel the timer.",
            "I will shut down the PC later.", "Restart Spotify.", "why did the pc restart",
        ] {
            assert_eq!(p(s), None, "{s}");
        }
    }

    #[test]
    fn a_clear_yes_for_the_power() {
        for s in ["Yes.", "Yeah, do it.", "Sure.", "Yes, restart it.", "Restart.", "go ahead", "Yes, please."] {
            assert!(Power::Restart.confirmed_by(s), "{s}");
        }
        for s in ["Okay.", "Please.", "No.", "Yes, no, wait.", "Fine.", "Shut down.", "Don't do it.", "What?", ""] {
            assert!(!Power::Restart.confirmed_by(s), "{s}");
        }
    }

    #[test]
    fn windows_radios_and_sound() {
        assert_eq!(read("Close this window."), Some(Basic::CloseFront { tab: false }));
        assert_eq!(read("close this"), Some(Basic::CloseFront { tab: true }));
        assert_eq!(read("Um, close all the windows."), Some(Basic::CloseAll));
        assert_eq!(read("Close everything."), Some(Basic::CloseAll));
        assert_eq!(read("Take a screenshot."), Some(Basic::Screenshot));
        assert_eq!(read("Turn on Bluetooth."), Some(Basic::Bluetooth(true)));
        assert_eq!(read("wifi off"), Some(Basic::Wifi(false)));
        assert_eq!(read("Switch to headphones."), Some(Basic::Sound("headphone")));
        assert_eq!(read("Switch the audio to my speakers."), Some(Basic::Sound("speaker")));
        assert_eq!(read("Turn it off."), Some(Basic::SwitchWhat(false)));
        for s in [
            "Close the door.", "Close the deal.", "Close Spotify.", "What is Bluetooth?", "Is Bluetooth on?", "Connect my headphones to the phone.",
            "Buy headphones.", "The window is open.", "Turn on the speakers.", "Close your eyes.", "close the tab",
        ] {
            assert_eq!(read(s), None, "{s}");
        }
    }

    #[test]
    fn two_devices_at_once() {
        let on_off = |s: &str| match read(s) {
            Some(Basic::Orders(o)) => o.join(", "),
            other => format!("{other:?}"),
        };
        assert_eq!(on_off("Turn off the light and the fan."), "turn off the tube light, turn off the fan");
        assert_eq!(on_off("Turn on the tube light and the fan."), "turn on the tube light, turn on the fan");
        assert_eq!(on_off("Turn on the tube light and off the fan"), "turn on the tube light, turn off the fan");
        assert_eq!(on_off("turn the fan off and the light on"), "turn off the fan, turn on the tube light");
        assert_eq!(on_off("Turn off everything."), "turn off the tube light, turn off the fan");
        assert_eq!(on_off("Switch everything on, please"), "turn on the tube light, turn on the fan");
        for s in ["The light and the fan.", "Turn off the light and the TV.", "Everything is off.", "turn on the light and the light", "Tell me everything.", "stop everything"] {
            assert!(!matches!(read(s), Some(Basic::Orders(_))), "{s}");
        }
    }

    #[test]
    fn requests_in_words_the_rules_know() {
        for (said, meant) in [
            ("What do I have tomorrow?", "what is on my schedule tomorrow"),
            ("Do I have anything today?", "what is on my schedule today"),
            ("What's my plan for today?", "what is on my schedule today"),
            ("What is on 15th of December?", "what is on my schedule 15th of december"),
            ("Am I free on Monday?", "what is on my schedule monday"),
            ("When is my next event?", "what are my upcoming events"),
            ("Add a meeting tomorrow at 5 pm.", "add a meeting tomorrow at 5 pm to my schedule"),
            ("Look up the price of a graphics card.", "search google for the price of a graphics card"),
            ("Can you check online for a phone case?", "search google for a phone case"),
            ("Open WhatsApp on her phone.", "open whatsapp on my phone"),
        ] {
            assert_eq!(reworded(said).as_deref(), Some(meant), "{said}");
        }
        for s in ["What do I have?", "What's on Netflix?", "Is there anything tomorrow can fix?", "Add a song to my playlist.", "Run away.", "Add milk to the list.", "What's up?", "look up", "am I free to go"] {
            assert_eq!(reworded(s), None, "{s}");
        }
    }

    #[test]
    fn his_own_music_is_no_search() {
        for s in ["Play something nice.", "play my playlist", "Can you play my liked songs on Spotify?", "Play my favourite songs, man."] {
            assert!(his_own_music(s), "{s}");
        }
        for s in ["Play my immortal.", "Play Something by the Beatles.", "Play Tere Liye.", "resume the music", "play my way on spotify"] {
            assert!(!his_own_music(s), "{s}");
        }
    }
}
