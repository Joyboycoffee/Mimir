//! Questions whose answer is at hand on this PC or in the house: the time, the weather, a battery, the door, the server,
//! the electricity bill, what is playing. The chat model got the same numbers and only put them into a sentence, for one of
//! its few requests a day.
//!
//! `ask` knows a question only when every word of it belongs to one topic ("what's the weather in Delhi" names a place, so
//! it is not one), and only when it is a question: "my battery is dead" is something to talk about.

use crate::basics;
use crate::ha::{civil_from_days, format_clock_12h, format_ist_datetime, HaClient};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Now,
    /// Days from today
    Day(i64),
    Tonight,
    Weekend,
    Week,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sky {
    General,
    Temperature,
    Rain,
    Umbrella,
    Jacket,
    Humidity,
    Wind,
    Hot,
    Cold,
    Sunny,
    Snow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Time,
    /// Weekday and date, days from today
    Day(i64),
    Month,
    Year,
    /// Sunrise or sunset, days from today
    Sun { rise: bool, day: i64 },
    Weather(Sky, When),
    PhoneBattery,
    DoorBattery,
    /// "When should I charge it?"
    ChargeDoor,
    /// Open? closed? The state he names, if one.
    Door(Option<bool>),
    WhoAtTheDoor,
    DoorLock,
    DoorSensor,
    House,
    Server,
    ServerHeat,
    ServerLoad,
    ServerUptime,
    Pc,
    Cpu,
    Ram,
    Gpu,
    Disk,
    PcUptime,
    Bill,
    PowerNow,
    Units,
    Internet,
    NetSpeed,
    Wifi,
    Bluetooth,
    Volume,
    Playing,
    /// "Did you turn off the light?" `done`: he asks whether that was done.
    Light { on: Option<bool>, done: bool },
    Fan { on: Option<bool>, done: bool },
    FanSpeed,
}

/// Days since 1970 on the clock here.
pub fn today() -> i64 {
    (now() + 19800).div_euclid(86400)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

/// The hour of the day, and the time as it is said: "3:10 PM".
pub fn clock() -> (u32, String) {
    let secs = (now() + 19800).rem_euclid(86400) as u32;
    (secs / 3600, format_clock_12h(secs / 3600, secs % 3600 / 60))
}

/// Words that say nothing about what is asked.
const SMALL: &[&str] = &[
    "what", "which", "is", "the", "my", "our", "a", "an", "of", "at", "in", "on", "for", "to", "me", "it", "are", "there", "right", "now", "current", "currently",
    "this", "that", "here", "and", "be", "so", "like", "just", "still", "exactly", "actually", "really", "please", "moment", "present", "even", "also",
];

/// Before a question: after these it is one, however it goes on.
const LEAD: &[&str] = &[
    "tell me about", "tell me", "do you know", "let me know", "i want to know", "i wanna know", "i would like to know", "id like to know", "i was wondering", "check if",
    "check whether", "check", "see if", "find out", "give me", "show me", "any idea", "what about", "how about", "i need to know", "may i know", "can i know", "you know",
    "and what about", "like", "again",
];

/// Behind it: "... today? I ask that.", "... can you tell me".
const TAIL: &[&str] = &["can you please tell me", "could you please tell me", "can you tell me", "could you tell me", "please tell me", "i ask that", "i asked", "i am asking", "im asking", "tell me", "do you know", "if you can", "you know", "i want to know", "i wanna know", "again", "actually"];

struct Q {
    w: Vec<String>,
    /// It asks: a question word, a question mark, "tell me ...", or only names ("weather tomorrow")
    asks: bool,
}

impl Q {
    fn has(&self, list: &[&str]) -> bool {
        self.w.iter().any(|x| list.contains(&x.as_str()))
    }

    /// Every word is one of `lists` or says nothing.
    fn only(&self, lists: &[&[&str]]) -> bool {
        self.w.iter().all(|x| SMALL.contains(&x.as_str()) || lists.iter().any(|l| l.contains(&x.as_str())))
    }

    fn is(&self, list: &[&str]) -> bool {
        list.contains(&self.w.join(" ").as_str())
    }

    fn first(&self) -> &str {
        self.w.first().map_or("", String::as_str)
    }

    /// Two words next to each other.
    fn pair(&self, a: &str, b: &str) -> bool {
        self.w.windows(2).any(|p| p[0] == a && p[1] == b)
    }
}

fn question(text: &str) -> Option<Q> {
    let mut w: Vec<String> = Vec::new();
    for x in basics::core(text) {
        match x.as_str() {
            "whats" => w.extend(["what".into(), "is".into()]),
            "hows" => w.extend(["how".into(), "is".into()]),
            "whens" => w.extend(["when".into(), "is".into()]),
            "whos" => w.extend(["who".into(), "is".into()]),
            "todays" => w.push("today".into()),
            "tomorrows" => w.push("tomorrow".into()),
            "tonights" => w.push("tonight".into()),
            "doors" => w.push("door".into()),
            "sensors" => w.push("sensor".into()),
            "nodes" => w.push("node".into()),
            "batterys" => w.push("battery".into()),
            "pcs" => w.push("pc".into()),
            "phones" => w.push("phone".into()),
            "servers" => w.push("server".into()),
            _ => w.push(x),
        }
    }
    let mut led = false;
    loop {
        let before = w.len();
        for l in LEAD {
            let l: Vec<&str> = l.split(' ').collect();
            if w.len() > l.len() && l.iter().zip(&w).all(|(a, b)| a == b) {
                w.drain(..l.len());
                led = true;
            }
        }
        for t in TAIL {
            let t: Vec<&str> = t.split(' ').collect();
            if w.len() > t.len() && t.iter().zip(&w[w.len() - t.len()..]).all(|(a, b)| a == b) {
                w.truncate(w.len() - t.len());
                led = true;
            }
        }
        if w.len() == before {
            break;
        }
    }
    if w.is_empty() || w.len() > 18 {
        return None;
    }
    // "What a day!", "What is a CPU?"
    let start: Vec<&str> = w.iter().take(3).map(String::as_str).collect();
    if let ["what", "a" | "an", ..] | ["what", "is" | "are", "a" | "an"] = start[..] {
        return None;
    }
    const FIRST: &[&str] = &[
        "what", "which", "how", "when", "where", "who", "is", "are", "was", "were", "will", "would", "do", "does", "did", "should", "can", "could", "am", "have", "has",
        "any",
    ];
    const VERB: &[&str] = &[
        "is", "are", "was", "were", "its", "im", "am", "has", "have", "had", "will", "be", "do", "does", "did", "feels", "looks", "seems", "i", "we", "he", "she", "they",
        "you", "got", "not", "needs", "should", "can", "went", "said",
    ];
    let names_only = !w.iter().any(|x| VERB.contains(&x.as_str()));
    let asks = led || text.contains('?') || FIRST.contains(&w[0].as_str()) || names_only;
    Some(Q { w, asks })
}

/// What is asked, and whether the answer is to be in Hindi. `before`: what was said just before ("How much battery is
/// left?" after talk of the door sensor means that one).
pub fn ask(text: &str, before: &str) -> Option<(Ask, bool)> {
    let low = text.to_lowercase();
    let in_hindi = ["in hindi", "into hindi", "hindi mein", "hindi me", "हिंदी में", "हिन्दी में"].iter().find(|p| low.contains(*p));
    let text = match in_hindi {
        Some(p) => low.replace(p, " ").replace(" but ", " "),
        None => text.to_string(),
    };
    if let Some(a) = hindi(&text) {
        return Some((a, true));
    }
    let q = question(&text)?;
    let a = if q.asks { topic(&q, &text, before) } else { None };
    a.map(|a| (a, in_hindi.is_some()))
}

fn topic(q: &Q, text: &str, before: &str) -> Option<Ask> {
    const TIME: &[&str] = &[
        "time", "the time", "current time", "the current time", "exact time", "the exact time", "what time is it", "what is the time", "what is the current time",
        "what is the exact time", "what the time is", "what time it is", "time check", "how late is it", "do you have the time", "what time is it now",
    ];
    if q.is(TIME) {
        return Some(Ask::Time);
    }
    clock_and_calendar(q).or_else(|| devices(q, before)).or_else(|| pc_and_net(q)).or_else(|| weather(q, text))
}

fn clock_and_calendar(q: &Q) -> Option<Ask> {
    const DAYS: &[&str] = &["today", "tomorrow", "yesterday", "tonight"];
    let offset = || match () {
        _ if q.pair("after", "tomorrow") => 2,
        _ if q.has(&["tomorrow"]) => 1,
        _ if q.has(&["yesterday"]) => -1,
        _ => 0,
    };
    let named = q.has(&["date"]) || (q.has(&["day"]) && q.has(&["what", "which"]));
    if q.is(&["what is today", "what is it today", "what day today"]) || (named && q.only(&[DAYS, &["date", "day", "was", "will", "after", "do", "we", "have", "week", "full"]])) {
        return Some(Ask::Day(offset()));
    }
    if q.has(&["month"]) && q.has(&["what", "which"]) && q.only(&[&["month", "we", "today"]]) {
        return Some(Ask::Month);
    }
    if q.has(&["year"]) && q.has(&["what", "which"]) && q.only(&[&["year", "we", "today"]]) {
        return Some(Ask::Year);
    }
    let (rise, set) = (
        q.has(&["sunrise", "rise", "rises", "rising", "dawn"]) || q.has(&["sun"]) && q.has(&["up"]),
        q.has(&["sunset", "set", "sets", "setting", "dusk"]) || q.has(&["sun"]) && q.has(&["down"]),
    );
    if (rise ^ set) && (q.has(&["sun", "sunset", "sunrise"])) {
        const SUN: &[&str] = &[
            "sun", "sunset", "sunrise", "rise", "rises", "rising", "set", "sets", "setting", "when", "time", "does", "do", "did", "will", "go", "goes", "going", "come",
            "comes", "up", "down", "next", "morning", "evening", "gonna", "day", "after", "about", "around",
        ];
        return q.only(&[DAYS, SUN]).then(|| Ask::Sun { rise, day: offset() });
    }
    None
}

const DOOR: &[&str] = &["door", "node", "sensor"];
const CHARGING: &[&str] = &["charge", "charging", "charged", "recharge"];

fn devices(q: &Q, before: &str) -> Option<Ask> {
    let on = match (q.has(&["on"]), q.has(&["off"])) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    };
    let before = before.to_lowercase();
    let door_before = before.contains("door") && (before.contains("batter") || before.contains("charge"));
    // batteries
    const HOW_MUCH: &[&str] = &[
        "how", "much", "many", "battery", "batteries", "percentage", "percent", "level", "status", "left", "remaining", "charge", "charged", "charging", "do", "does", "have",
        "has", "got", "i", "we", "with", "juice", "say", "about", "will", "last", "latest", "newest", "reading", "value",
    ];
    // "door load battery", "battery shutters on my door sensor"
    const MISHEARD: &[&str] = &["load", "note", "notes", "shutters", "shatters", "censor", "senses"];
    // "How much is a battery?" asks for no battery here
    if (q.has(&["battery", "batteries", "juice"]) && !q.pair("a", "battery")) || (q.has(&["percentage"]) && (q.has(DOOR) || q.has(&["phone"]))) {
        // "the battery off the door node", "how much do you say? Do door battery?"
        if q.has(DOOR) && q.only(&[HOW_MUCH, DOOR, MISHEARD, &["off", "you"]]) {
            return Some(Ask::DoorBattery);
        }
        if q.only(&[HOW_MUCH, &["phone", "mobile", "cell"]]) {
            return Some(if door_before && !q.has(&["phone", "mobile", "cell"]) { Ask::DoorBattery } else { Ask::PhoneBattery });
        }
    }
    const TO_CHARGE: &[&str] = &["when", "should", "do", "does", "i", "we", "have", "need", "needs", "must", "must", "it", "again", "time", "will"];
    if q.has(CHARGING) && (q.has(DOOR) || (q.has(&["it"]) && door_before)) && q.only(&[CHARGING, TO_CHARGE, DOOR, &["battery"]]) {
        return Some(Ask::ChargeDoor);
    }
    // the door; "open the door" asks nothing
    if q.has(&["door"]) && !["open", "close", "shut", "lock", "unlock"].contains(&q.first()) {
        const OPEN: &[&str] = &["open", "opened"];
        const SHUT: &[&str] = &["closed", "close", "shut"];
        const LOCK: &[&str] = &["locked", "lock", "unlocked"];
        const ASKED: &[&str] = &["did", "i", "leave", "left", "or", "not", "status", "state", "how", "someone", "anyone", "somebody", "anybody", "properly", "was", "did", "has", "been", "room", "main"];
        if q.has(LOCK) && q.only(&[LOCK, &["door", "did", "i"], ASKED]) {
            return Some(Ask::DoorLock);
        }
        if q.has(&["who"]) && q.only(&[OPEN, SHUT, &["who", "door", "has", "came", "through", "just", "was", "standing", "knocking", "knocked"]]) {
            return Some(Ask::WhoAtTheDoor);
        }
        const WELL: &[&str] = &["how", "status", "state", "doing", "working", "online", "alive", "awake", "asleep", "offline", "ok", "okay", "fine", "reporting", "up"];
        const REPORT: &[&str] = &["when", "did", "does", "will", "was", "last", "next", "report", "reports", "reported", "check", "again"];
        if q.has(&["sensor", "node"]) && (q.only(&[DOOR, MISHEARD, WELL]) || (q.has(&["report", "reports", "reported", "check"]) && q.only(&[DOOR, REPORT]))) {
            return Some(Ask::DoorSensor);
        }
        if (q.has(OPEN) || q.has(SHUT) || q.has(&["status", "state"]) || q.first() == "door") && q.only(&[DOOR, OPEN, SHUT, ASKED]) {
            return Some(Ask::Door(match (q.has(OPEN), q.has(SHUT)) {
                (true, false) => Some(true),
                (false, true) => Some(false),
                _ => None,
            }));
        }
    }
    // the light and the fan
    const STATE: &[&str] = &["off", "or", "did", "you", "i", "turn", "turned", "switch", "switched", "leave", "left", "have", "has", "been", "status", "state", "does", "do", "was", "were", "off"];
    let starts = ["is", "are", "did", "have", "has", "status", "light", "lights", "tube", "tubelight", "fan", "the", "my", "was", "what", "how"].contains(&q.first());
    let done = q.first() == "did" && q.has(&["you"]);
    let says_state = q.has(&["on", "off", "status", "state"]);
    if starts && says_state && !q.has(&["how"]) && q.has(&["light", "lights", "tubelight"]) && q.only(&[STATE, &["light", "lights", "tube", "tubelight", "room"]]) {
        // "what is on the light"
        return (q.first() != "what" || q.has(&["status", "state"])).then_some(Ask::Light { on, done });
    }
    if q.has(&["fan", "fans"]) {
        const FAN: &[&str] = &["fan", "fans", "silent", "room", "ceiling"];
        if q.has(&["speed", "fast", "percent", "percentage"]) && q.only(&[FAN, &["how", "speed", "fast", "running", "spinning", "turning", "going", "percent", "percentage", "level", "set"]]) {
            return Some(Ask::FanSpeed);
        }
        if starts && (says_state || q.has(&["running", "spinning"])) && !q.has(&["how"]) && q.only(&[STATE, FAN, &["running", "spinning"]]) {
            return (q.first() != "what" || q.has(&["status", "state"])).then_some(Ask::Fan { on: on.or(q.has(&["running", "spinning"]).then_some(true)), done });
        }
    }
    None
}

fn pc_and_net(q: &Q) -> Option<Ask> {
    const WELL: &[&str] = &[
        "how", "status", "state", "doing", "working", "up", "down", "running", "online", "offline", "alive", "connected", "ok", "okay", "fine", "reachable", "reach", "you", "can",
        "off", "awake", "health", "good", "going", "well", "everything", "with", "about", "do", "does", "we", "have", "i", "am", "not", "or",
    ];
    if (q.pair("home", "assistant") || q.is(&["ha status"])) && q.only(&[WELL, &["home", "assistant", "status"]]) {
        return Some(Ask::House);
    }
    if q.has(&["server"]) {
        const NAMES: &[&str] = &["server", "home", "laptop"];
        if q.has(&["hot", "temperature", "temp", "temperatures", "warm", "heat", "cool", "degrees"]) && q.only(&[NAMES, WELL, &["hot", "temperature", "temp", "temperatures", "warm", "heat", "cool", "degrees", "too", "cpu"]]) {
            return Some(Ask::ServerHeat);
        }
        if q.has(&["cpu", "ram", "memory", "disk", "usage", "load", "processor", "storage", "space", "busy"])
            && q.only(&[NAMES, WELL, &["cpu", "ram", "memory", "disk", "usage", "load", "processor", "storage", "space", "busy", "used", "using", "much", "left", "free", "full"]])
        {
            return Some(Ask::ServerLoad);
        }
        if (q.has(&["uptime"]) || q.has(&["long"]) && q.has(&["how"])) && q.only(&[NAMES, WELL, &["uptime", "long", "been", "has"]]) {
            return Some(Ask::ServerUptime);
        }
        if q.only(&[NAMES, WELL]) && (q.has(WELL) || q.first() == "is") {
            return Some(Ask::Server);
        }
    }
    const PC: &[&str] = &["pc", "computer", "system", "machine"];
    const USE: &[&str] = &["how", "much", "usage", "use", "used", "using", "i", "am", "percent", "percentage", "load", "status", "level", "free", "left", "do", "have", "being", "you", "doing", "high", "about", "does", "take"];
    const HEAT: &[&str] = &["hot", "temperature", "temp", "warm", "heat", "degrees", "cool"];
    if q.has(&["gpu", "graphics"]) && q.only(&[PC, USE, HEAT, &["gpu", "graphics", "card", "power", "watts"]]) {
        return Some(Ask::Gpu);
    }
    if q.has(&["cpu", "processor"]) && !q.has(HEAT) && q.only(&[PC, USE, &["cpu", "processor"]]) {
        return Some(Ask::Cpu);
    }
    if q.has(&["ram", "memory"]) && q.has(USE) && !q.has(&["you"]) && q.only(&[PC, USE, &["ram", "memory", "gigabytes", "gigs"]]) || q.is(&["ram", "ram status"]) {
        return Some(Ask::Ram);
    }
    if q.has(&["disk", "storage", "space", "drive", "ssd"]) && q.has(&["left", "free", "full", "much", "status", "usage", "used"])
        && q.only(&[PC, USE, &["disk", "storage", "space", "drive", "drives", "ssd", "full", "hard", "c", "d", "e", "gigabytes", "remaining"]])
    {
        return Some(Ask::Disk);
    }
    if q.has(PC) {
        if (q.has(&["uptime"]) || q.has(&["long"]) && q.has(&["how"])) && q.only(&[PC, WELL, &["uptime", "long", "been", "has"]]) {
            return Some(Ask::PcUptime);
        }
        if q.has(HEAT) && q.only(&[PC, HEAT, &["how", "too", "running"]]) {
            return Some(Ask::Gpu);
        }
        // "is the pc on" is asked for something else
        if q.has(&["status", "stats", "doing", "health", "how", "fine", "okay", "ok"]) && !q.has(&["you", "i", "we"]) && q.only(&[PC, WELL, &["stats"]]) {
            return Some(Ask::Pc);
        }
    }
    // the bill
    const BILL: &[&str] = &["bill", "electricity", "electric", "power", "monthly", "month", "how", "much", "far", "will", "come", "expected", "estimated", "projected", "high", "about", "rupees"];
    if q.has(&["bill"]) && q.only(&[BILL]) || q.is(&["electricity cost", "how much is electricity"]) {
        return Some(Ask::Bill);
    }
    const UNITS: &[&str] = &["units", "unit", "how", "many", "much", "electricity", "power", "energy", "did", "do", "have", "has", "i", "we", "use", "used", "using", "consumed", "consume", "today", "month", "been", "so", "far"];
    if q.has(&["units"]) && q.has(&["use", "used", "today", "month", "consumed", "electricity", "power"]) && q.only(&[UNITS]) {
        return Some(Ask::Units);
    }
    const POWER: &[&str] = &["power", "electricity", "energy", "watts", "watt", "consumption", "usage", "how", "much", "many", "am", "i", "we", "using", "use", "drawing", "consuming", "house", "home", "room", "being", "used", "draw"];
    if (q.has(&["watts", "consumption"]) || q.has(&["power", "electricity", "energy"]) && q.has(&["using", "usage", "use", "consuming", "drawing", "used"])) && q.only(&[POWER]) {
        return Some(Ask::PowerNow);
    }
    // the internet
    const NET: &[&str] = &["internet", "net", "connection", "network", "ping", "online"];
    if q.has(&["fast", "speed", "ping", "slow"]) && q.has(&["internet", "net", "connection", "network", "ping", "wifi"]) && q.only(&[NET, &["how", "fast", "speed", "good", "slow", "wifi", "much", "upload", "download", "why"]]) && !q.has(&["why"]) {
        return Some(Ask::NetSpeed);
    }
    if (q.has(&["internet"]) || q.is(&["am i online", "are we online", "am i connected", "are we connected"])) && q.only(&[NET, WELL, &["any", "gone", "back", "got"]]) {
        return Some(Ask::Internet);
    }
    const WIFI: &[&str] = &["wifi", "wi", "fi", "network", "connected", "am", "i", "name", "status", "pc", "computer", "off", "working", "how", "strong", "signal", "we", "using"];
    if (q.has(&["wifi"]) || q.pair("wi", "fi")) && q.only(&[WIFI]) && !q.has(&["password"]) {
        return Some(Ask::Wifi);
    }
    const BLUE: &[&str] = &["bluetooth", "off", "status", "connected", "anything", "devices", "device", "pc", "working", "over", "via", "enabled"];
    if q.has(&["bluetooth"]) && q.only(&[BLUE]) && (q.w.len() > 1) {
        return Some(Ask::Bluetooth);
    }
    // sound
    if q.is(&["how loud is it", "how loud is this", "how loud is the music", "how loud is that", "how loud is the pc", "how loud am i listening"])
        || q.has(&["volume"]) && q.only(&[&["volume", "how", "loud", "high", "level", "percent", "percentage", "set", "status", "much", "pc", "low"]])
    {
        return Some(Ask::Volume);
    }
    playing(q)
}

fn playing(q: &Q) -> Option<Ask> {
    const THING: &[&str] = &["song", "songs", "music", "track", "tune", "video"];
    const PLAY: &[&str] = &["playing", "plays", "called", "name", "title", "singer", "artist", "sings", "singing", "sang", "sung", "by", "who", "listening", "i", "am", "anything", "something", "running", "spotify", "pc"];
    if !q.only(&[THING, PLAY]) {
        return None;
    }
    let thing = q.has(THING);
    let sings = q.has(&["sings", "singing", "sang", "sung", "singer", "artist"]) || (q.has(&["who"]) && q.has(&["by"]));
    let asked = match q.first() {
        "who" => sings || (thing && q.has(&["by"])),
        "what" | "which" => {
            q.has(&["playing", "listening", "called", "running", "name", "title"]) && (thing || q.has(&["playing", "listening"]))
                || q.is(&["what song is this", "which song is this", "what song is that", "what is this song", "what is that song", "what music is this", "what is the song", "what song", "which song", "what track is this", "what is this track", "what is this music"])
                || sings
        }
        "is" | "are" => q.has(&["playing", "running"]) && (thing || q.has(&["anything", "something"])),
        "name" | "title" | "singer" | "artist" => thing || q.has(&["this", "that"]),
        "the" => q.has(&["name", "title", "singer", "artist"]) && thing,
        "song" => q.has(&["name", "title"]),
        "whose" => thing,
        _ => false,
    };
    asked.then_some(Ask::Playing)
}

fn weather(q: &Q, text: &str) -> Option<Ask> {
    const GENERAL: &[&str] = &["weather", "wether", "weathers", "forecast", "climate"];
    // "today's temporary" was the temperature
    const TEMPERATURE: &[&str] = &["temperature", "temperatures", "temp", "temps", "temporary", "degrees", "celsius"];
    const RAIN: &[&str] = &["rain", "raining", "rains", "rainy", "rainfall", "drizzle", "drizzling", "storm", "stormy", "thunderstorm", "pouring", "wet"];
    const UMBRELLA: &[&str] = &["umbrella", "raincoat"];
    const JACKET: &[&str] = &["jacket", "coat", "sweater", "hoodie", "sweatshirt"];
    const HUMIDITY: &[&str] = &["humidity", "humid"];
    const WIND: &[&str] = &["wind", "windy", "winds"];
    const HOT: &[&str] = &["hot", "warm"];
    const COLD: &[&str] = &["cold", "chilly", "freezing", "cool"];
    const SUNNY: &[&str] = &["sunny", "clear", "cloudy"];
    const SNOW: &[&str] = &["snow", "snowing", "snowy", "snowfall"];
    const OTHER: &[&str] = &[
        "how", "will", "would", "going", "gonna", "look", "looks", "looking", "do", "does", "i", "we", "need", "should", "wear", "take", "carry", "bring", "any", "chance",
        "chances", "outside", "out", "today", "tomorrow", "tonight", "week", "weekend", "weekly", "days", "day", "next", "few", "coming", "after", "morning", "evening",
        "night", "afternoon", "later", "about", "report", "update", "status", "doing", "ruling", "other", "feel", "feels", "am", "have", "get", "got", "expected", "or",
        "not", "too", "very", "that", "much", "are", "uh", "um", "with", "daily", "nice", "good", "bad", "wearing", "go", "sunday", "monday", "tuesday", "wednesday",
        "thursday", "friday", "saturday", "sundays", "mondays", "tuesdays", "wednesdays", "thursdays", "fridays", "saturdays", "then", "say", "tell", "know", "expect", "was",
    ];
    let all = [GENERAL, TEMPERATURE, RAIN, UMBRELLA, JACKET, HUMIDITY, WIND, HOT, COLD, SUNNY, SNOW, OTHER];
    // how it is in the room nothing measures
    if !q.only(&all) || q.pair("in", "here") || q.has(&["was"]) {
        return None;
    }
    let sky = if q.has(UMBRELLA) {
        Sky::Umbrella
    } else if q.has(JACKET) {
        Sky::Jacket
    } else if q.has(SNOW) {
        Sky::Snow
    } else if q.has(RAIN) {
        Sky::Rain
    } else if q.has(GENERAL) {
        Sky::General
    } else if q.has(HUMIDITY) {
        Sky::Humidity
    } else if q.has(WIND) {
        Sky::Wind
    } else if q.has(TEMPERATURE) || (q.first() == "how" && q.has(&["hot", "cold", "warm"])) {
        Sky::Temperature
    } else if q.has(HOT) && q.has(&["it", "outside", "today", "tomorrow"]) {
        Sky::Hot
    } else if q.has(COLD) && q.has(&["it", "outside", "today", "tomorrow"]) {
        Sky::Cold
    } else if q.has(SUNNY) && q.has(&["it", "outside", "today", "tomorrow"]) {
        Sky::Sunny
    } else if q.has(&["outside"]) && q.has(&["how", "what"]) || q.has(&["other"]) && q.has(&["today", "tomorrow"]) {
        // "how is it outside", "about today's other" was the weather
        Sky::General
    } else {
        return None;
    };
    // "Is it cold?" with nothing else could be about his tea, but he asks it of the house
    let when = if q.has(&["week", "weekly", "daily"]) || (q.has(&["days"]) && q.has(&["next", "coming", "few"])) {
        When::Week
    } else if q.has(&["weekend"]) {
        When::Weekend
    } else if q.has(&["tonight"]) || (q.has(&["night"]) && !q.has(&["tomorrow"])) {
        When::Tonight
    } else {
        let low = basics::words(text).join(" ");
        crate::calendar::named_day(&low, today()).map_or(When::Now, |(d, _)| When::Day(d))
    };
    // "is it going to rain", "will it rain" ask for the day
    let ahead = q.has(&["will", "going", "gonna", "chance", "chances", "expected"]) || matches!(sky, Sky::Umbrella);
    Some(Ask::Weather(sky, if when == When::Now && ahead { When::Day(0) } else { when }))
}

/// The same questions in Hindi, in Hindi letters or Latin ones.
fn hindi(text: &str) -> Option<Ask> {
    let w = basics::core(text);
    const TIME: &[&str] = &["टाइम", "समय", "वक्त", "बजे", "बजा", "samay", "waqt", "baje", "baja", "time"];
    const WEATHER: &[&str] = &["मौसम", "mausam", "mosam", "वेदर"];
    const RAIN: &[&str] = &["बारिश", "barish", "baarish"];
    const HEAT: &[&str] = &["तापमान", "टेंपरेचर", "टेम्परेचर", "tapman", "temperature", "डिग्री"];
    const DATE: &[&str] = &["तारीख", "डेट", "tarikh", "tareekh"];
    const DAY: &[&str] = &["दिन", "वार", "din"];
    const BATTERY: &[&str] = &["बैटरी", "बैट्री", "battery"];
    const SMALL: &[&str] = &[
        "क्या", "हुआ", "है", "हैं", "हो", "रहा", "रही", "कितने", "कितना", "कितनी", "अभी", "बताओ", "बता", "दो", "मुझे", "का", "की", "के", "कैसा", "कैसी", "आज", "कल", "बाहर", "होगी",
        "होगा", "रहेगा", "कौन", "सा", "सी", "फोन", "मेरे", "मेरी", "में", "जरा", "और", "चार्ज", "बची", "kya", "hua", "hai", "hain", "ho", "raha", "rahi", "kitne", "kitna",
        "kitni", "abhi", "batao", "bata", "do", "mujhe", "ka", "ki", "ke", "kaisa", "kaisi", "aaj", "kal", "bahar", "hogi", "hoga", "rahega", "kaun", "konsa", "kaunsa",
        "sa", "si", "phone", "mere", "meri", "mein", "me", "the", "bachi", "batana",
    ];
    let has = |list: &[&str]| w.iter().any(|x| list.contains(&x.as_str()));
    let speaks = w.iter().any(|x| x.chars().any(|c| ('\u{900}'..='\u{97f}').contains(&c))) || has(&["kya", "hai", "kitne", "kitna", "kitni", "kaisa", "kaisi", "batao", "bata", "hogi", "hoga"]);
    if !speaks || w.len() < 2 || w.len() > 12 {
        return None;
    }
    let only = |l: &[&str]| w.iter().all(|x| SMALL.contains(&x.as_str()) || l.contains(&x.as_str()));
    // tomorrow; for the weather nobody asks how it was yesterday
    let when = if has(&["कल", "kal"]) {
        When::Day(1)
    } else if has(&["आज", "aaj"]) {
        When::Day(0)
    } else {
        When::Now
    };
    if has(WEATHER) && only(WEATHER) {
        return Some(Ask::Weather(Sky::General, when));
    }
    if has(RAIN) && only(RAIN) {
        let ahead = has(&["होगी", "hogi", "कल", "kal", "आज", "aaj"]);
        return Some(Ask::Weather(Sky::Rain, if ahead && when == When::Now { When::Day(0) } else { when }));
    }
    if has(HEAT) && only(HEAT) {
        return Some(Ask::Weather(Sky::Temperature, when));
    }
    if has(DATE) && only(&[DATE, DAY].concat()) || has(DAY) && has(&["कौन", "kaun", "kaunsa", "konsa", "क्या", "kya"]) && has(&["आज", "aaj", "कल", "kal"]) && only(DAY) {
        return Some(Ask::Day(if has(&["कल", "kal"]) { 1 } else { 0 }));
    }
    if has(TIME) && !has(&["कल", "kal", "आज", "aaj"]) && only(TIME) && has(&["क्या", "कितने", "कितना", "बताओ", "बता", "kya", "kitne", "kitna", "batao", "bata"]) {
        return Some(Ask::Time);
    }
    if has(BATTERY) && only(BATTERY) {
        return Some(Ask::PhoneBattery);
    }
    None
}

/// What to say, and the order that a "yes" to it stands for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub say: String,
    pub offer: Option<String>,
}

impl From<String> for Answer {
    fn from(say: String) -> Self {
        Answer { say, offer: None }
    }
}

/// Looks the answer up.
pub fn answer(ask: Ask, hindi: bool, ha: &mut HaClient) -> Answer {
    let t = now();
    match ask {
        Ask::Time => time(t, hindi).into(),
        Ask::Day(d) => day(t, d, hindi).into(),
        Ask::Month => {
            let (_, m, _) = civil_from_days((t + 19800).div_euclid(86400));
            format!("It's {}, lad.", MONTHS[(m - 1) as usize]).into()
        }
        Ask::Year => format!("It's {}, lad.", civil_from_days((t + 19800).div_euclid(86400)).0).into(),
        Ask::Sun { rise, day } => sun(&ha.get_summary(), t, rise, day).into(),
        Ask::Weather(sky, when) => {
            let s = ha.get_summary();
            if hindi { weather_in_hindi(&s, t, sky, when) } else { weather_says(&s, t, sky, when) }.into()
        }
        Ask::PhoneBattery => phone_battery(live_phone(), hindi).into(),
        Ask::DoorBattery | Ask::ChargeDoor => {
            let charge = ask == Ask::ChargeDoor;
            match ha.get_state(crate::battery::SENSOR).ok().and_then(|s| s.parse::<f64>().ok()) {
                Some(n) => {
                    let last = ha.get_state(DOOR_REPORT).ok().and_then(|s| unix_of(&s));
                    door_battery(n, charge, ha.get_state(DOOR_USB).is_ok_and(|s| s == "on"), last, t)
                }
                None => NO_HOUSE.into(),
            }
            .into()
        }
        Ask::Door(asked) => {
            let state = ha.get_state(DOOR_STATE);
            let last = ha.get_state(DOOR_REPORT).ok().and_then(|s| unix_of(&s));
            door(state.as_deref().ok(), asked, last, t).into()
        }
        Ask::WhoAtTheDoor => {
            let state = ha.get_state(DOOR_STATE);
            let last = ha.get_state(DOOR_REPORT).ok().and_then(|s| unix_of(&s));
            format!("I can't see who, lad, only whether it's open. {}", door(state.as_deref().ok(), None, last, t)).into()
        }
        Ask::DoorLock => "I can't tell, lad. The sensor only knows open and closed, not the lock.".to_string().into(),
        Ask::DoorSensor => {
            let battery = ha.get_state(crate::battery::SENSOR).ok().and_then(|s| s.parse::<f64>().ok());
            let time = |id: &str| ha.get_state(id).ok().and_then(|s| unix_of(&s));
            door_sensor(battery, ha.get_state(DOOR_USB).is_ok_and(|s| s == "on"), time(DOOR_REPORT), time(crate::battery::NEXT_REPORT), t).into()
        }
        Ask::House => match ha.answers() {
            Ok(()) => "Home Assistant's up and answering, lad.".to_string(),
            Err(e) if e.contains("status code 401") => "Home Assistant's up, lad, but it doesn't accept my login any more. I need a new token.".to_string(),
            Err(_) => "Home Assistant isn't answering, lad. The server may be off or still starting.".to_string(),
        }
        .into(),
        Ask::Server | Ask::ServerHeat | Ask::ServerLoad | Ask::ServerUptime => {
            let s = if ha.answers().is_ok() { ha.get_summary() } else { String::new() };
            server(&s, ask).into()
        }
        Ask::Pc => crate::nectar::pc_stats_sentence().into(),
        Ask::Cpu | Ask::Ram | Ask::Gpu | Ask::PcUptime => {
            let look = || crate::pc::get_telemetry_snapshot(true, "", "");
            let mut st = look();
            // the graphics card's first numbers come a moment later
            if ask == Ask::Gpu && st["gpu_temp_c"].as_f64().unwrap_or(0.0) == 0.0 {
                std::thread::sleep(Duration::from_millis(700));
                st = look();
            }
            pc(&st, ask).into()
        }
        Ask::Disk => disks(&look_at_pc("pc_stats")).into(),
        Ask::Bill | Ask::PowerNow | Ask::Units => electricity(&ha.get_summary(), ask).into(),
        Ask::Internet => if online() { "The internet's up, lad." } else { "No, lad, the internet isn't answering." }.to_string().into(),
        Ask::NetSpeed => net_speed(&ha.get_summary()).into(),
        Ask::Wifi => wifi(&look_at_pc("wifi_status")).into(),
        Ask::Bluetooth => bluetooth(&look_at_pc("bluetooth_status")).into(),
        Ask::Volume => match crate::pc::volume_now() {
            Some((_, true)) => "It's muted, lad.".to_string(),
            Some((n, _)) => format!("The volume's at {} percent, lad.", n),
            None => "I can't read the volume right now, lad.".to_string(),
        }
        .into(),
        Ask::Playing => playing_says(crate::media::now_playing()).into(),
        Ask::Light { on, done } => {
            let state = crate::home::state_of(ha, &crate::home::VOICE_DEVICES[0]);
            switched("light", "tube light", state, on, done)
        }
        Ask::Fan { on, done } => switched("fan", "fan", crate::home::state_of(ha, &crate::home::VOICE_DEVICES[1]), on, done),
        Ask::FanSpeed => match crate::home::fan_now(ha) {
            Some((true, n)) if n > 0 => format!("The fan's at {} percent, lad.", n),
            Some((true, _)) => "The fan's on, lad.".to_string(),
            Some((false, _)) => "The fan's off, lad.".to_string(),
            None => "I can't reach the fan right now, lad.".to_string(),
        }
        .into(),
    }
}

const DOOR_STATE: &str = "binary_sensor.door";
const DOOR_REPORT: &str = crate::battery::REPORT;
const DOOR_USB: &str = crate::battery::USB;
const NO_HOUSE: &str = "I can't reach Home Assistant right now, lad.";
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

fn live_phone() -> Option<(i64, String, String)> {
    if cfg!(test) { Some((64, "charging".into(), String::new())) } else { crate::nectar::live_phone_battery() }
}

/// One of pc.rs' status actions; tests read nothing from this PC.
fn look_at_pc(action: &str) -> Value {
    if cfg!(test) {
        return json!({"ok": true, "radio_state": "On", "devices": ["Headphones"], "wifi_state": "connected", "wifi_ssid": "Home", "wifi_signal": "80%",
            "disks": [{"Name": "C", "free_gb": 120.4, "used_gb": 300.0}, {"Name": "D", "free_gb": 900.0, "used_gb": 10.0}]});
    }
    crate::pc::execute_pc_action(action, None, None)
}

fn online() -> bool {
    use std::net::{SocketAddr, TcpStream};
    [([1, 1, 1, 1], 443), ([8, 8, 8, 8], 443)].iter().any(|(ip, port)| TcpStream::connect_timeout(&SocketAddr::from((*ip, *port)), Duration::from_millis(1500)).is_ok())
}

fn time(t: i64, hindi: bool) -> String {
    let secs = (t + 19800).rem_euclid(86400) as u32;
    let (hh, mm) = (secs / 3600, secs % 3600 / 60);
    if !hindi {
        return format!("It's {}, lad.", format_clock_12h(hh, mm));
    }
    let part = match hh {
        4..=11 => "सुबह",
        12..=15 => "दोपहर",
        16..=19 => "शाम",
        _ => "रात",
    };
    let h = if hh % 12 == 0 { 12 } else { hh % 12 };
    match (h, mm) {
        (1, 0) => format!("अभी {} का 1 बजा है।", part),
        (_, 0) => format!("अभी {} के {} बजे हैं।", part, h),
        _ => format!("अभी {} के {} बजकर {} मिनट हुए हैं।", part, h, mm),
    }
}

fn ordinal(n: i64) -> String {
    let end = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{}", n, end)
}

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

fn day(t: i64, offset: i64, hindi: bool) -> String {
    let days = (t + 19800).div_euclid(86400) + offset;
    let (_, m, d) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as usize;
    if hindi {
        const W: [&str; 7] = ["रविवार", "सोमवार", "मंगलवार", "बुधवार", "गुरुवार", "शुक्रवार", "शनिवार"];
        const M: [&str; 12] = ["जनवरी", "फरवरी", "मार्च", "अप्रैल", "मई", "जून", "जुलाई", "अगस्त", "सितंबर", "अक्टूबर", "नवंबर", "दिसंबर"];
        return format!("{} {} है, {} {}।", if offset == 0 { "आज" } else { "कल" }, W[weekday], d, M[(m - 1) as usize]);
    }
    let what = format!("{}, the {} of {}", WEEKDAYS[weekday], ordinal(d), MONTHS[(m - 1) as usize]);
    match offset {
        0 => format!("It's {}, lad.", what),
        1 => format!("Tomorrow's {}, lad.", what),
        -1 => format!("Yesterday was {}, lad.", what),
        _ => format!("That's {}, lad.", what),
    }
}

/// "Next sunset: Friday 25 Dec 2026 at 05:25 PM." -> the day's label and "5:25 PM".
fn sun(summary: &str, t: i64, rise: bool, day: i64) -> String {
    let what = if rise { "sunrise" } else { "sunset" };
    let next = summary.split_once(&format!("Next {}: ", what)).and_then(|(_, r)| r.split(['.', '\n']).next()).and_then(|r| r.split_once(" at "));
    let Some((date, clock)) = next else { return NO_HOUSE.into() };
    let clock = clock.trim().trim_start_matches('0');
    let is_today = date.starts_with(&format_ist_datetime(t, false));
    match (rise, day, is_today) {
        (true, 0, true) => format!("The sun comes up at {}, lad.", clock),
        (false, 0, true) => format!("The sun goes down at {}, lad.", clock),
        (true, 0, false) => format!("It's up already, lad. Tomorrow it rises at {}.", clock),
        (false, 0, false) => format!("It's down already, lad. It set around {}.", clock),
        (true, ..) => format!("Sunrise is around {}, lad.", clock),
        (false, ..) => format!("Sunset is around {}, lad.", clock),
    }
}

struct Outside {
    cond: String,
    temp: Option<f64>,
    humidity: Option<f64>,
    wind: Option<f64>,
}

struct Forecast {
    cond: String,
    high: f64,
    low: f64,
    rain: f64,
}

/// The number behind `name` in "rainy, Temp 17 C, Humidity 49%, Wind 12.2 km/h".
fn number_after(s: &str, name: &str) -> Option<f64> {
    let at = s.find(name)? + name.len();
    let digits: String = s[at..].trim_start().chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-')).collect();
    digits.trim_end_matches('.').parse().ok()
}

fn outside(summary: &str) -> Option<Outside> {
    let line = summary.lines().find_map(|l| l.trim().strip_prefix("Current weather: "))?;
    Some(Outside {
        cond: line.split(',').next().unwrap_or("").trim().to_string(),
        temp: number_after(line, "Temp "),
        humidity: number_after(line, "Humidity "),
        wind: number_after(line, "Wind "),
    })
}

/// The forecast `offset` days from today; its lines start with "* Friday 25 Dec: ".
fn forecast(summary: &str, t: i64, offset: i64) -> Option<Forecast> {
    let label = format_ist_datetime(t + offset * 86400, false);
    let line = summary.lines().find_map(|l| l.trim().strip_prefix("* ")?.strip_prefix(&label)?.strip_prefix(": "))?;
    Some(Forecast {
        cond: line.split(',').next().unwrap_or("").trim().to_string(),
        high: number_after(line, "High ")?,
        low: number_after(line, "Low ")?,
        rain: number_after(line, "Precip ").unwrap_or(0.0),
    })
}

/// "It's ..." and "with ..." for what Home Assistant calls the weather.
fn sky_words(cond: &str) -> &'static str {
    match cond {
        "clear-night" => "clear",
        "sunny" => "sunny",
        "partlycloudy" => "partly cloudy",
        "cloudy" => "cloudy",
        "rainy" => "rainy",
        "pouring" => "pouring with rain",
        "lightning" => "thundery",
        "lightning-rainy" => "stormy, with thunder and rain",
        "fog" => "foggy",
        "hail" => "hailing",
        "snowy" => "snowy",
        "snowy-rainy" => "sleety",
        "windy" => "windy",
        "windy-variant" => "windy and cloudy",
        _ => "hard to say",
    }
}

fn is_wet(cond: &str) -> bool {
    matches!(cond, "rainy" | "pouring" | "lightning-rainy" | "snowy-rainy" | "hail")
}

/// "a little rain"; None: it stays dry.
fn rain_words(f: &Forecast) -> Option<&'static str> {
    match f.rain {
        mm if mm >= 15.0 => Some("a lot of rain"),
        mm if mm >= 2.5 => Some("some rain"),
        mm if mm >= 0.5 => Some("a little rain"),
        _ => is_wet(&f.cond).then_some("a few drops of rain"),
    }
}

fn degrees(n: f64) -> String {
    let n = n.round() as i64;
    if n < 0 { format!("minus {}", -n) } else { n.to_string() }
}

/// "today", "tomorrow", "on Sunday"
fn day_name(t: i64, offset: i64) -> String {
    match offset {
        0 => "today".into(),
        1 => "tomorrow".into(),
        d => format!("on {}", WEEKDAYS[((t + 19800).div_euclid(86400) + d + 4).rem_euclid(7) as usize]),
    }
}

fn upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().to_string() + c.as_str()).unwrap_or_default()
}

/// "on Sunday" -> "Sunday", "tomorrow" -> "Tomorrow": the day that looks rainy.
fn as_subject(day: &str) -> String {
    upper(day.strip_prefix("on ").unwrap_or(day))
}

fn weather_says(summary: &str, t: i64, sky: Sky, when: When) -> String {
    let Some(out) = outside(summary) else {
        return "I can't reach Home Assistant right now, lad, so I don't have the weather.".into();
    };
    let old = if summary.starts_with("[Cached") { "Home Assistant isn't answering, lad, so this is the last I heard. " } else { "" };
    format!("{}{}", old, weather_words(summary, &out, t, sky, when))
}

fn weather_words(summary: &str, out: &Outside, t: i64, sky: Sky, when: When) -> String {
    let today = forecast(summary, t, 0);
    let is = sky_words(&out.cond);
    let temp = out.temp.map(degrees);
    if let When::Week | When::Weekend = when {
        let days: Vec<String> = (0..7)
            .filter(|d| when == When::Week || matches!(((t + 19800).div_euclid(86400) + d + 4).rem_euclid(7), 0 | 6))
            .filter_map(|d| {
                let f = forecast(summary, t, d)?;
                let name = day_name(t, d);
                Some(format!("{} {}, {} to {} degrees", name.trim_start_matches("on "), sky_words(&f.cond), degrees(f.low), degrees(f.high)))
            })
            .collect();
        return match (days.is_empty(), when) {
            (true, _) => "I can't see that far ahead, lad.".into(),
            (_, When::Week) => format!("The next days, lad: {}.", days.join("; ")),
            _ => format!("The weekend, lad: {}.", days.join("; ")),
        };
    }
    let (offset, now) = match when {
        When::Day(d) => (d, false),
        When::Tonight => (0, false),
        _ => (0, true),
    };
    let name = if when == When::Tonight { "tonight".to_string() } else { day_name(t, offset) };
    // now: what is measured, with the day behind it
    if now {
        let Some(temp) = temp else { return format!("It's {} outside, lad.", is) };
        let deg = out.temp.unwrap_or(0.0);
        return match sky {
            Sky::General => {
                let day = today.map_or(String::new(), |f| {
                    let rain = rain_words(&f).map_or(", and it stays dry".to_string(), |r| format!(", with {}", r));
                    format!(" The day goes from {} to {}{}.", degrees(f.low), degrees(f.high), rain)
                });
                format!("It's {} and {} degrees outside, lad.{}", is, temp, day)
            }
            Sky::Temperature => format!("It's {} degrees outside, lad.", temp),
            Sky::Rain | Sky::Umbrella => match (is_wet(&out.cond), today.as_ref().and_then(rain_words)) {
                (true, _) => format!("Aye, lad, it's {} out there.", if out.cond == "pouring" { "pouring" } else { "raining" }),
                (_, Some(r)) => format!("Not right now, lad, but there's {} in the forecast for today.", r),
                _ => format!("No, lad, it's dry. {} out there.", upper(is)),
            },
            Sky::Snow => format!("{}, lad. It's {} and {} degrees.", if out.cond.contains("snowy") { "Aye" } else { "No snow" }, is, temp),
            Sky::Jacket => match deg {
                d if d < 18.0 => format!("Aye, lad, it's {} degrees out there.", temp),
                d if d < 22.0 => format!("A light one, lad. It's {} degrees.", temp),
                _ => format!("No need, lad. It's {} degrees.", temp),
            },
            Sky::Humidity => out.humidity.map_or("I don't have the humidity right now, lad.".into(), |h| format!("The humidity's at {} percent, lad.", degrees(h))),
            Sky::Wind => out.wind.map_or("I don't have the wind right now, lad.".into(), |w| format!("The wind's at {} kilometres an hour, lad.", degrees(w))),
            Sky::Hot => match deg {
                d if d >= 28.0 => format!("Aye, lad, {} degrees.", temp),
                d if d >= 22.0 => format!("Warm, lad, {} degrees.", temp),
                _ => format!("No, lad, {} degrees.", temp),
            },
            Sky::Cold => match deg {
                d if d < 15.0 => format!("Aye, lad, {} degrees. Wrap up.", temp),
                d if d < 20.0 => format!("A bit cool, lad, {} degrees.", temp),
                _ => format!("No, lad, {} degrees.", temp),
            },
            Sky::Sunny => format!("It's {} and {} degrees, lad.", is, temp),
        };
    }
    let Some(f) = forecast(summary, t, offset) else {
        return if offset < 0 { "That's behind us, lad. I only have the days ahead.".into() } else { "I can't see that far ahead, lad.".into() };
    };
    let (lo, hi, looks) = (degrees(f.low), degrees(f.high), sky_words(&f.cond));
    let rain = rain_words(&f);
    let mean = (f.low + f.high) / 2.0;
    match sky {
        Sky::General if when == When::Tonight => format!("Down to {} degrees tonight, lad{}.", lo, rain.map_or(String::new(), |r| format!(", with {} in the forecast", r))),
        Sky::General => format!("{} looks {}, lad, {} to {} degrees{}.", as_subject(&name), looks, lo, hi, rain.map_or(", and dry".to_string(), |r| format!(", with {}", r))),
        Sky::Temperature if when == When::Tonight => format!("Down to {} degrees tonight, lad.", lo),
        Sky::Temperature => format!("{} goes from {} to {} degrees, lad.", as_subject(&name), lo, hi),
        Sky::Rain => match rain {
            Some(r) => format!("Aye, lad, {} {}.", r, name),
            None => format!("No rain {}, lad. It looks {}.", name, looks),
        },
        Sky::Umbrella => match rain {
            Some(r) => format!("Aye, take one, lad. There's {} {}.", r, name),
            None => format!("No need, lad. It stays dry {}.", name),
        },
        Sky::Snow => format!("{} {}, lad. It looks {}, {} to {} degrees.", if f.cond.contains("snowy") { "Aye, snow" } else { "No snow" }, name, looks, lo, hi),
        Sky::Jacket => match mean {
            m if m < 18.0 => format!("Aye, lad. {} goes from {} to {} degrees.", as_subject(&name), lo, hi),
            m if m < 23.0 => format!("A light one, lad. {} goes from {} to {} degrees.", as_subject(&name), lo, hi),
            _ => format!("No need, lad. {} goes from {} to {} degrees.", as_subject(&name), lo, hi),
        },
        Sky::Hot | Sky::Cold => {
            let yes = if sky == Sky::Hot { f.high >= 28.0 } else { f.low < 15.0 };
            format!("{}, lad. {} goes from {} to {} degrees.", if yes { "Aye" } else { "Not really" }, as_subject(&name), lo, hi)
        }
        Sky::Sunny => format!("{} looks {}, lad, {} to {} degrees.", as_subject(&name), looks, lo, hi),
        Sky::Humidity | Sky::Wind => format!("{} looks {}, lad, {} to {} degrees. I only have the {} for right now.", as_subject(&name), looks, lo, hi, if sky == Sky::Wind { "wind" } else { "humidity" }),
    }
}

fn weather_in_hindi(summary: &str, t: i64, sky: Sky, when: When) -> String {
    let says = |cond: &str| match cond {
        "clear-night" => "साफ़ आसमान",
        "sunny" => "धूप",
        "partlycloudy" => "थोड़े बादल",
        "cloudy" => "बादल",
        "rainy" => "बारिश",
        "pouring" => "तेज़ बारिश",
        "lightning" | "lightning-rainy" => "गरज के साथ बारिश",
        "fog" => "कोहरा",
        "snowy" | "snowy-rainy" => "बर्फ़बारी",
        "windy" | "windy-variant" => "तेज़ हवा",
        _ => "मिला-जुला मौसम",
    };
    let Some(out) = outside(summary) else { return "अभी घर के सर्वर से मौसम नहीं मिल रहा।".into() };
    let (offset, name) = match when {
        When::Now => (0, "अभी"),
        When::Day(1) => (1, "कल"),
        When::Day(d) if d > 1 => (d, "उस दिन"),
        _ => (0, "आज"),
    };
    let f = forecast(summary, t, offset);
    let deg = |n: f64| n.round() as i64;
    match (when, f) {
        (When::Now, f) => {
            let temp = out.temp.map_or(String::new(), |c| format!(", तापमान {} डिग्री", deg(c)));
            let day = f.map_or(String::new(), |f| format!(" दिन का तापमान {} से {} डिग्री रहेगा।", deg(f.low), deg(f.high)));
            match sky {
                Sky::Rain if !is_wet(&out.cond) => format!("नहीं, अभी बारिश नहीं हो रही। बाहर {}{}।", says(&out.cond), temp),
                Sky::Temperature => format!("अभी बाहर {} डिग्री है।", out.temp.map_or(0, deg)),
                _ => format!("अभी बाहर {}{}।{}", says(&out.cond), temp, day),
            }
        }
        (_, Some(f)) => match sky {
            Sky::Rain | Sky::Umbrella if rain_words(&f).is_none() => format!("{} बारिश नहीं होगी। {} से {} डिग्री।", name, deg(f.low), deg(f.high)),
            Sky::Rain | Sky::Umbrella => format!("हाँ, {} बारिश होगी। {} से {} डिग्री।", name, deg(f.low), deg(f.high)),
            _ => format!("{} का मौसम: {}, {} से {} डिग्री।", name, says(&f.cond), deg(f.low), deg(f.high)),
        },
        (_, None) => "इतने आगे का मौसम मेरे पास नहीं है।".into(),
    }
}

fn phone_battery(b: Option<(i64, String, String)>, hindi: bool) -> String {
    match b {
        Some((n, state, _)) => {
            let charging = state.contains("charging") && !state.contains("not") && !state.contains("dis");
            match (hindi, charging) {
                (true, true) => format!("आपके फ़ोन की बैटरी {} प्रतिशत है, और चार्ज हो रही है।", n),
                (true, false) => format!("आपके फ़ोन की बैटरी {} प्रतिशत है।", n),
                (false, true) => format!("Your phone's at {} percent and charging, lad.", n),
                (false, false) if n <= 15 => format!("Your phone's at {} percent, lad. Plug it in.", n),
                (false, false) => format!("Your phone's at {} percent, lad.", n),
            }
        }
        None if hindi => "अभी फ़ोन से जवाब नहीं मिल रहा।".into(),
        None => "I can't reach your phone right now, lad.".into(),
    }
}

/// The sensor sleeps for hours: `last` is when it was heard, and by now it may hang on the charger.
fn door_battery(n: f64, charge: bool, usb: bool, last: Option<i64>, t: i64) -> String {
    let n = n.round() as i64;
    let old = last.filter(|l| t - l > 900);
    match (charge, n) {
        _ if usb => format!("The door sensor's at {} percent, lad, and on the charger.", n),
        (_, ..=10) => match old {
            Some(l) => format!("The door sensor was at {} percent {}, lad. If it isn't on the charger yet, now's the time.", n, at_time(l, t)),
            None => format!("The door sensor's at {} percent, lad. Charge it now, before it goes dark.", n),
        },
        (_, 11..=20) => format!("The door sensor's at {} percent, lad. Charge it soon.", n),
        (true, _) => format!("Not yet, lad. The door sensor's at {} percent. Around 20 is early enough.", n),
        (false, _) => format!("The door sensor's at {} percent, lad.", n),
    }
}

/// Seconds since 1970 for "2026-12-24T18:29:41+00:00".
pub fn unix_of(iso: &str) -> Option<i64> {
    let n = |a: usize, b: usize| iso.get(a..b)?.parse::<i64>().ok();
    let local = crate::ha::days_from_civil(n(0, 4)?, n(5, 7)?, n(8, 10)?) * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    let zone = iso[19..].find(['+', '-']).map(|i| 19 + i);
    let offset = zone.and_then(|z| Some((n(z + 1, z + 3)? * 3600 + n(z + 4, z + 6)? * 60) * if iso[z..].starts_with('-') { -1 } else { 1 }));
    Some(local - offset.unwrap_or(0))
}

/// "at 11:59 PM", "yesterday at 11:59 PM", "on Monday at 9:10 PM"
pub fn at_time(then: i64, t: i64) -> String {
    let (d, day) = ((t + 19800).div_euclid(86400) - (then + 19800).div_euclid(86400), (then + 19800).div_euclid(86400));
    let secs = (then + 19800).rem_euclid(86400) as u32;
    let clock = format_clock_12h(secs / 3600, secs % 3600 / 60);
    match d {
        0 => format!("at {}", clock),
        1 => format!("yesterday at {}", clock),
        _ => format!("on {} at {}", WEEKDAYS[(day + 4).rem_euclid(7) as usize], clock),
    }
}

/// The sensor sleeps outside its hours: then its last word is told as what it is.
fn door(state: Option<&str>, asked: Option<bool>, last: Option<i64>, t: i64) -> String {
    let open = match state {
        Some("on") => true,
        Some("off") => false,
        Some(_) => return "The door sensor isn't answering, lad, so I can't tell.".into(),
        None => return "I can't reach Home Assistant right now, lad, so I can't tell.".into(),
    };
    let word = if open { "open" } else { "closed" };
    if let Some(then) = last.filter(|l| t - l > 15 * 60) {
        return format!("The door sensor's asleep, lad. It was {} when it last reported, {}.", word, at_time(then, t));
    }
    match asked {
        Some(a) if a == open => format!("Aye, lad, the door's {}.", word),
        Some(_) => format!("No, lad, the door's {}.", word),
        None => format!("The door's {}, lad.", word),
    }
}

fn door_sensor(battery: Option<f64>, usb: bool, last: Option<i64>, next: Option<i64>, t: i64) -> String {
    let Some(b) = battery else { return NO_HOUSE.into() };
    let n = b.round() as i64;
    let next = next.filter(|n| *n > t).map_or(String::new(), |n| format!(", and the next report should come {}", at_time(n, t)));
    let last = last.map_or(String::new(), |l| format!(" It last reported {}{}.", at_time(l, t), next));
    let low = if usb { " It's on the charger." } else if n <= 20 { " It wants charging." } else { "" };
    format!("The door sensor's at {} percent, lad.{}{}", n, last, low)
}

/// A line of the sensors: "- Laptop CPU Temperature: 56.0 °C" -> its value and unit. All of `all` have to be in the name,
/// one of `any` (if there are any), and none of `not`.
fn sensor<'a>(summary: &'a str, all: &[&str], any: &[&str], not: &[&str]) -> Option<(&'a str, String)> {
    let at = summary.find("Sensors:")?;
    summary[at..].lines().skip(1).find_map(|l| {
        let (name, value) = l.trim().strip_prefix("- ")?.split_once(": ")?;
        let name = name.to_lowercase();
        let fits = all.iter().all(|x| name.contains(x)) && (any.is_empty() || any.iter().any(|x| name.contains(x))) && !not.iter().any(|x| name.contains(x));
        (fits && !value.starts_with("unavailable") && !value.starts_with("unknown")).then_some((value.trim(), name))
    })
}

fn value(summary: &str, all: &[&str], any: &[&str], not: &[&str]) -> Option<f64> {
    sensor(summary, all, any, not)?.0.split_whitespace().next()?.replace(',', "").parse().ok()
}

/// "5d 11h 19m" -> "5 days and 11 hours"
fn uptime_words(s: &str) -> String {
    let parts: Vec<String> = s
        .split_whitespace()
        .filter_map(|p| {
            let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
            let n: u64 = digits.parse().ok()?;
            let unit = match &p[digits.len()..] {
                "d" => "day",
                "h" => "hour",
                "m" => "minute",
                _ => return None,
            };
            (n > 0).then(|| format!("{} {}{}", n, unit, if n == 1 { "" } else { "s" }))
        })
        .take(2)
        .collect();
    if parts.is_empty() { s.to_string() } else { parts.join(" and ") }
}

/// `summary` is empty when the server does not answer.
fn server(summary: &str, ask: Ask) -> String {
    const IT: &[&str] = &["laptop", "server"];
    if summary.is_empty() {
        return "The server isn't answering, lad. It may be off or still starting.".into();
    }
    let heat = value(summary, &["temperature"], IT, &["battery"]);
    let cpu = value(summary, &["cpu", "usage"], IT, &[]);
    let disk = value(summary, &["disk"], IT, &[]);
    let ram = sensor(summary, &["ram"], IT, &[]).map(|(v, _)| v.trim_end_matches(" GB").replace(" / ", " of "));
    let up = sensor(summary, &["uptime"], IT, &[]).map(|(v, _)| uptime_words(v));
    let missing = "The server's up, lad, but it doesn't tell me that right now.".to_string();
    match ask {
        Ask::ServerHeat => heat.map_or(missing, |h| format!("The server's at {} degrees, lad{}.", degrees(h), if h >= 80.0 { ". That's hot" } else { "" })),
        Ask::ServerUptime => up.map_or(missing, |u| format!("The server's been up for {}, lad.", u)),
        Ask::ServerLoad => {
            let parts: Vec<String> = [
                cpu.map(|c| format!("processor at {} percent", degrees(c))),
                ram.map(|r| format!("{} gigabytes of memory used", r)),
                disk.map(|d| format!("the disk {} percent full", degrees(d))),
            ]
            .into_iter()
            .flatten()
            .collect();
            if parts.is_empty() { missing } else { format!("On the server, lad: {}.", parts.join(", ")) }
        }
        _ => {
            let mut s = "The server's up, lad".to_string();
            if let (Some(c), Some(h)) = (cpu, heat) {
                s += &format!(": processor at {} percent, {} degrees", degrees(c), degrees(h));
            }
            s + &up.map_or(".".to_string(), |u| format!(", running for {}.", u))
        }
    }
}

fn pc(st: &Value, ask: Ask) -> String {
    let n = |k: &str| st[k].as_f64().unwrap_or(0.0);
    match ask {
        Ask::Cpu => format!("The processor's at {} percent, lad.", n("cpu_usage")),
        Ask::Ram => format!("Memory's at {} percent, lad: {:.1} of {:.0} gigabytes.", n("ram_usage"), n("ram_used_gb"), n("ram_total_gb")),
        Ask::PcUptime => format!("Your PC's been on for {}, lad.", uptime_words(st["uptime"].as_str().unwrap_or("a while"))),
        _ if n("gpu_temp_c") == 0.0 => "I can't read the graphics card right now, lad.".into(),
        _ => format!("The graphics card's at {:.0} degrees, lad, {:.0} percent busy, drawing {:.0} watts.", n("gpu_temp_c"), n("gpu_usage"), n("gpu_power_w")),
    }
}

fn disks(st: &Value) -> String {
    let one = [st["disks"].clone()];
    let all = st["disks"].as_array().map_or(&one[..], |a| a.as_slice());
    let free: Vec<String> = all.iter().filter_map(|d| Some(format!("{} has {:.0} gigabytes free", d["Name"].as_str()?, d["free_gb"].as_f64()?))).collect();
    if free.is_empty() { "I can't read the disks right now, lad.".into() } else { format!("{}, lad.", free.join(", ")) }
}

fn electricity(summary: &str, ask: Ask) -> String {
    if !summary.contains("Sensors:") {
        return NO_HOUSE.into();
    }
    const MONTH: &[&str] = &["monthly", "month"];
    const AHEAD: &[&str] = &["projected", "forecast"];
    const DAY: &[&str] = &["daily", "today"];
    let projected = |what: &str| {
        summary.lines().filter(|l| l.contains(": ")).find_map(|l| {
            let low = l.to_lowercase();
            (low.contains(what) && AHEAD.iter().any(|a| low.contains(a))).then(|| number_after(l, ": "))?
        })
    };
    let missing = "I don't have that number right now, lad.".to_string();
    match ask {
        Ask::Bill => match (value(summary, &["bill"], &[], AHEAD), projected("bill")) {
            (Some(now), Some(end)) => format!("The bill's at {} rupees so far, lad. At this rate the month comes to about {}.", degrees(now), degrees(end)),
            (Some(now), None) => format!("The bill's at {} rupees, lad.", degrees(now)),
            (None, Some(end)) => format!("At this rate the month comes to about {} rupees, lad.", degrees(end)),
            _ => missing,
        },
        Ask::PowerNow => {
            // the whole house, not one device in it ("PC GPU Power")
            const WHOLE: &[&str] = &["home", "house", "total", "whole"];
            let watts = summary[summary.find("Sensors:").unwrap_or(0)..].lines().find_map(|l| {
                let (name, v) = l.split_once(": ")?;
                let name = name.to_lowercase();
                let whole = name.contains("power") && name.split_whitespace().any(|w| WHOLE.contains(&w));
                (whole && v.trim().ends_with(" W")).then(|| v.split_whitespace().next()?.parse::<f64>().ok())?
            });
            watts.map_or(missing, |w| format!("The house is using about {} watts right now, lad.", degrees(w)))
        }
        _ => {
            let day = value(summary, &["units"], DAY, AHEAD);
            let month = value(summary, &["units"], MONTH, AHEAD);
            let units = |n: f64| if n < 10.0 { format!("{:.1}", n) } else { format!("{:.0}", n) };
            match (day, month) {
                (Some(d), Some(m)) => format!("{} units today, lad, and {} this month.", units(d), units(m)),
                (Some(d), None) => format!("{} units today, lad.", units(d)),
                (None, Some(m)) => format!("{} units this month, lad.", units(m)),
                _ => missing,
            }
        }
    }
}

fn net_speed(summary: &str) -> String {
    let down = value(summary, &["download"], &["speed", "internet"], &[]);
    let up = value(summary, &["upload"], &["speed", "internet"], &[]);
    let ping = value(summary, &["ping"], &[], &[]);
    match (down, up) {
        (Some(d), Some(u)) => {
            let ping = ping.map_or(String::new(), |p| format!(", with a ping of {} milliseconds", degrees(p)));
            format!("The last speed test said {} megabits down and {} up, lad{}.", degrees(d), degrees(u), ping)
        }
        _ => "I don't have a speed test right now, lad.".into(),
    }
}

fn wifi(v: &Value) -> String {
    let s = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
    let (state, name, signal) = (s("wifi_state"), s("wifi_ssid"), s("wifi_signal"));
    if state.eq_ignore_ascii_case("connected") && !name.is_empty() {
        let signal = signal.trim_end_matches('%').parse::<i64>().map_or(String::new(), |n| format!(", signal at {} percent", n));
        format!("The PC's on the Wi-Fi called {}, lad{}.", name, signal)
    } else {
        "The PC isn't on Wi-Fi right now, lad.".into()
    }
}

fn bluetooth(v: &Value) -> String {
    match v["radio_state"].as_str() {
        Some("On") => {
            let devices: Vec<&str> = v["devices"].as_array().map(|a| a.iter().filter_map(Value::as_str).take(4).collect()).unwrap_or_default();
            if devices.is_empty() { "Bluetooth's on, lad.".into() } else { format!("Bluetooth's on, lad. It knows {}.", devices.join(", ")) }
        }
        Some("Off") | Some("Disabled") => "Bluetooth's off, lad.".into(),
        _ => "I can't read Bluetooth right now, lad.".into(),
    }
}

/// `seen`: title, artist, whether it plays.
fn playing_says(seen: Option<(String, String, bool)>) -> String {
    let Some((title, artist, plays)) = seen.filter(|(t, _, _)| !t.trim().is_empty()) else {
        return "Nothing's playing on the PC, lad.".into();
    };
    let letters = |s: &str| s.chars().any(|c| ('\u{900}'..='\u{97f}').contains(&c));
    let by = if artist.trim().is_empty() { String::new() } else { format!(" by {}", artist.trim()) };
    match (letters(&title), plays) {
        (true, _) => format!("ये गाना है {}{}।", title.trim(), if artist.trim().is_empty() { String::new() } else { format!(", {}", artist.trim()) }),
        (false, true) => format!("That's {}{}, lad.", title.trim(), by),
        (false, false) => format!("Nothing right now, lad. The last one was {}{}.", title.trim(), by),
    }
}

/// `named`: how he says it, `device`: how an order says it. `state` is None when the house does not answer.
fn switched(named: &str, device: &str, state: Option<bool>, asked: Option<bool>, done: bool) -> Answer {
    let word = |on: bool| if on { "on" } else { "off" };
    let Some(on) = state else { return format!("I can't reach the {} right now, lad.", named).into() };
    match asked {
        Some(a) if a == on => format!("Aye, lad, the {}'s {}.", named, word(on)).into(),
        // "Did you turn off the light?" and it is on
        Some(a) if done => Answer {
            say: format!("No, lad, the {}'s still {}. Shall I turn it {}?", named, word(on), word(a)),
            offer: Some(format!("turn {} the {}", word(a), device)),
        },
        Some(_) => format!("No, lad, the {}'s {}.", named, word(on)).into(),
        None => format!("The {}'s {}, lad.", named, word(on)).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(s: &str) -> Option<Ask> {
        ask(s, "").map(|a| a.0)
    }

    #[test]
    fn the_time_and_the_day() {
        for s in ["What time is it?", "What's the time?", "Tell me the time, please.", "time", "Can you tell me what time it is?", "Do you know the time?", "Time, please."] {
            assert_eq!(says(s), Some(Ask::Time), "{s}");
        }
        assert_eq!(says("What day is it today?"), Some(Ask::Day(0)));
        assert_eq!(says("What's today's date?"), Some(Ask::Day(0)));
        assert_eq!(says("What's the date tomorrow?"), Some(Ask::Day(1)));
        assert_eq!(says("What month is it?"), Some(Ask::Month));
        assert_eq!(says("Which year is this?"), Some(Ask::Year));
        assert_eq!(says("When does the sun set?"), Some(Ask::Sun { rise: false, day: 0 }));
        assert_eq!(says("What time is sunrise tomorrow?"), Some(Ask::Sun { rise: true, day: 1 }));
        for s in [
            "What time is it in New York?", "It's time.", "Do you have time?", "Is it time to go?", "What a day!", "How was your day?", "What time does the match start?", "Is today the day?",
            "What's the best day to go?", "What time should I sleep?", "The sun is up.",
        ] {
            assert_eq!(says(s), None, "{s}");
        }
    }

    #[test]
    fn the_weather_in_many_words() {
        use Sky::*;
        for (s, sky, when) in [
            ("What's the weather like?", General, When::Now),
            ("weather", General, When::Now),
            ("How is the weather ruling?", General, When::Now),
            ("Can you tell me about today's other?", General, When::Day(0)),
            ("What's the weather tomorrow?", General, When::Day(1)),
            ("What's the weather going to be like tomorrow, can you please tell me?", General, When::Day(1)),
            ("What's the weather this week?", General, When::Week),
            ("What's the temperature outside?", Temperature, When::Now),
            ("today's temporary", Temperature, When::Day(0)),
            ("How hot is it?", Temperature, When::Now),
            ("Will it rain today?", Rain, When::Day(0)),
            ("Will it rain tomorrow?", Rain, When::Day(1)),
            ("Is it raining?", Rain, When::Now),
            ("Is it going to rain?", Rain, When::Day(0)),
            ("Is it cold outside?", Cold, When::Now),
            ("Do I need an umbrella?", Umbrella, When::Day(0)),
            ("Should I wear a jacket?", Jacket, When::Now),
            ("What's the humidity?", Humidity, When::Now),
            ("What is the weather today? I ask that.", General, When::Day(0)),
        ] {
            assert_eq!(says(s), Some(Ask::Weather(sky, when)), "{s}");
        }
        assert!(matches!(says("weather on sunday"), Some(Ask::Weather(General, When::Day(0..=6)))));
        for s in [
            "What's the weather in Delhi?", "It's raining.", "It's cold outside.", "Why is it raining?", "I love the rain.", "Is it hot in here?", "What's hot on Netflix?",
            "He is cool.", "Is it cool if I leave?", "Buy me an umbrella.", "What was the weather yesterday?", "Are you cold?", "How is it going?", "What is it?", "Is it good?",
        ] {
            assert_eq!(says(s), None, "{s}");
        }
        assert_eq!(ask("What's the weather today in Hindi?", ""), Some((Ask::Weather(General, When::Day(0)), true)));
    }

    #[test]
    fn hindi_questions() {
        for (s, a) in [
            ("टाइम क्या हुआ है?", Ask::Time),
            ("अभी कितने बजे हैं?", Ask::Time),
            ("time kya hua hai", Ask::Time),
            ("आज मौसम कैसा है?", Ask::Weather(Sky::General, When::Day(0))),
            ("kal mausam kaisa rahega", Ask::Weather(Sky::General, When::Day(1))),
            ("क्या बारिश हो रही है?", Ask::Weather(Sky::Rain, When::Now)),
            ("आज तारीख क्या है?", Ask::Day(0)),
            ("मेरे फ़ोन की बैटरी कितनी है?", Ask::PhoneBattery),
        ] {
            assert_eq!(ask(s, ""), Some((a, true)), "{s}");
        }
        for s in ["क्या हुआ है?", "समय बहुत खराब है", "मुझे मौसम पसंद है", "what is time pass"] {
            assert_eq!(ask(s, ""), None, "{s}");
        }
    }

    #[test]
    fn things_in_the_house() {
        for (s, a) in [
            ("What's my battery at?", Ask::PhoneBattery),
            ("battery", Ask::PhoneBattery),
            ("My battery's percentage right now?", Ask::PhoneBattery),
            ("How much battery does the door node have?", Ask::DoorBattery),
            ("What about the door node battery?", Ask::DoorBattery),
            ("door load battery", Ask::DoorBattery),
            ("What is the battery off the door node?", Ask::DoorBattery),
            ("How much do you say? Do door battery?", Ask::DoorBattery),
            ("Do you know the latest percentage of the door node battery?", Ask::DoorBattery),
            ("Is the door open?", Ask::Door(Some(true))),
            ("Is the door closed?", Ask::Door(Some(false))),
            ("door status", Ask::Door(None)),
            ("Did I leave the door open?", Ask::Door(Some(true))),
            ("Who opened the door?", Ask::WhoAtTheDoor),
            ("Is the door locked?", Ask::DoorLock),
            ("How is the door sensor doing?", Ask::DoorSensor),
            ("When did the door sensor last report?", Ask::DoorSensor),
            ("When is the next report of the door sensor?", Ask::DoorSensor),
            ("When will the door node report again?", Ask::DoorSensor),
            ("What is the door sensor's battery at?", Ask::DoorBattery),
            ("Is Home Assistant working?", Ask::House),
            ("Can you even reach Home Assistant right now?", Ask::House),
            ("Tell me the Home Assistant status.", Ask::House),
            ("Is my home server up?", Ask::Server),
            ("server status", Ask::Server),
            ("How hot is the server?", Ask::ServerHeat),
            ("Is the light on?", Ask::Light { on: Some(true), done: false }),
            ("Is the tube light on or off?", Ask::Light { on: None, done: false }),
            ("Are the lights off?", Ask::Light { on: Some(false), done: false }),
            ("Did you turn off the light?", Ask::Light { on: Some(false), done: true }),
            ("Is the fan on?", Ask::Fan { on: Some(true), done: false }),
            ("What is the fan speed?", Ask::FanSpeed),
        ] {
            assert_eq!(says(s), Some(a), "{s}");
        }
        for s in [
            "My battery is dead.", "Turn on the light.", "How do I turn on the light?", "Open the door.", "Close the door.", "The door is open.", "Why are the lights on?",
            "What is on the light?", "What's a server?", "How does a battery work?", "Is the light on in the kitchen?", "How much is a battery?", "The light is on.",
            "How do I open the door?", "Can you open the door?", "Lock the door.", "What does a battery do?", "Check the door sensor code.", "When was the last bug report?",
        ] {
            assert_eq!(says(s), None, "{s}");
        }
        let before = "How is the door sensor doing? The door sensor's battery is at 8 percent.";
        assert_eq!(ask("How much battery is left?", before).map(|a| a.0), Some(Ask::DoorBattery));
        assert_eq!(ask("When should I charge it?", before).map(|a| a.0), Some(Ask::ChargeDoor));
        assert_eq!(says("When should I charge it?"), None);
    }

    #[test]
    fn the_pc_the_net_and_the_bill() {
        for (s, a) in [
            ("How is my PC doing?", Ask::Pc),
            ("pc status", Ask::Pc),
            ("What's my CPU usage?", Ask::Cpu),
            ("How much RAM am I using?", Ask::Ram),
            ("GPU temperature", Ask::Gpu),
            ("How busy is the server?", Ask::ServerLoad),
            ("How hot is my GPU?", Ask::Gpu),
            ("How much space is left on my PC?", Ask::Disk),
            ("How long has my PC been on?", Ask::PcUptime),
            ("What's the electricity bill?", Ask::Bill),
            ("How much power am I using?", Ask::PowerNow),
            ("How many units did I use today?", Ask::Units),
            ("Is the internet working?", Ask::Internet),
            ("How fast is my internet?", Ask::NetSpeed),
            ("Am I connected to wifi?", Ask::Wifi),
            ("Is Bluetooth on?", Ask::Bluetooth),
            ("What's the volume?", Ask::Volume),
            ("What is the volume right now", Ask::Volume),
            ("How loud is it?", Ask::Volume),
            ("What song is this?", Ask::Playing),
            ("What's playing?", Ask::Playing),
            ("Who sings this?", Ask::Playing),
            ("Who is singing this song?", Ask::Playing),
            ("name of this song", Ask::Playing),
            ("Is anything playing?", Ask::Playing),
        ] {
            assert_eq!(says(s), Some(a), "{s}");
        }
        for s in [
            "How do I overclock my GPU?", "What is a CPU?", "Buy more RAM.", "Turn up the volume.", "Volume up.", "What is this?", "Who is this?", "What's the best song?", "Play this song.",
            "Who is the best singer?", "What's the wifi password?", "Turn on Bluetooth.", "Is my PC on?", "How do I pay the bill?", "Who is Bill?", "What song should I play?", "I like this song.",
            "Is she singing?", "How powerful are you?", "What are you doing?", "Memory.", "How is it going?",
        ] {
            assert_eq!(says(s), None, "{s}");
        }
    }

    const HOUSE: &str = "Controllable devices:\n- fan.bedroom (Bedroom Fan): off, pct=50\nSun: currently below_horizon. Next sunrise: Saturday 26 Dec 2026 at 07:17 AM. Next sunset: Friday 25 Dec 2026 at 05:25 PM.\nCurrent weather: rainy, Temp 17 C, Humidity 49%, Wind 12.2 km/h.\nDaily weather forecast:\n  * Thursday 24 Dec: cloudy, High 22 C, Low 12 C, Humidity 48%, Precip 0 mm\n  * Friday 25 Dec: rainy, High 25.7 C, Low 15.1 C, Humidity 48%, Precip 26.4 mm\n  * Saturday 26 Dec: sunny, High 20 C, Low -1.6 C, Humidity 40%, Precip 0 mm\nLive Home/Server/PC/Power Sensors:\n- Laptop CPU Temperature: 56.0 °C\n- Laptop CPU Usage: 8 %\n- Laptop RAM Used / Total: 1.96 / 3.73 GB\n- Laptop Disk Usage: 55 %\n- Laptop Uptime: 5d 11h 19m\n- PC CPU Usage: 30 %\n- PC GPU Power: 18.1 W\n- PC Power: 65.2 W\n- Home Estimated Power energy daily: 0.462 kWh\n- Home Estimated Power power: 94.62 W\n- Home Total Units Daily: 0.913 Units\n- Home Total Units Monthly: 27.65 Units\n- Home Projected Units Monthly: 68.1 Units\n- Board Estimated Monthly Bill: 242.95 ₹\n- Board Projected Monthly Bill: 474 ₹\n- Internet Download Speed: 87.48 Mbit/s\n- Internet Upload Speed: 77.02 Mbit/s\n- Internet Ping: 10.8 ms\n- My Phone Battery level: 20 %";
    /// Friday, 25 December 2026, 2:05 PM
    const T: i64 = 1_798_187_700;

    #[test]
    fn the_clock_in_words() {
        assert_eq!(time(T, false), "It's 2:05 PM, lad.");
        assert_eq!(time(T, true), "अभी दोपहर के 2 बजकर 5 मिनट हुए हैं।");
        assert_eq!(day(T, 0, false), "It's Friday, the 25th of December, lad.");
        assert_eq!(day(T, 1, false), "Tomorrow's Saturday, the 26th of December, lad.");
        assert_eq!(day(T, 0, true), "आज शुक्रवार है, 25 दिसंबर।");
        assert_eq!(sun(HOUSE, T, false, 0), "The sun goes down at 5:25 PM, lad.");
        assert_eq!(sun(HOUSE, T, true, 0), "It's up already, lad. Tomorrow it rises at 7:17 AM.");
        assert_eq!(sun("", T, true, 0), NO_HOUSE);
        assert_eq!([1, 2, 3, 11, 12, 13, 21, 22, 30].map(ordinal).join(" "), "1st 2nd 3rd 11th 12th 13th 21st 22nd 30th");
    }

    #[test]
    fn the_weather_said() {
        let w = |sky, when| weather_says(HOUSE, T, sky, when);
        assert_eq!(w(Sky::General, When::Now), "It's rainy and 17 degrees outside, lad. The day goes from 15 to 26, with a lot of rain.");
        assert_eq!(w(Sky::General, When::Day(1)), "Tomorrow looks sunny, lad, minus 2 to 20 degrees, and dry.");
        assert!(weather_says(HOUSE, T - 86400, Sky::General, When::Day(2)).starts_with("Saturday looks sunny, lad"));
        assert_eq!(w(Sky::Rain, When::Now), "Aye, lad, it's raining out there.");
        assert_eq!(w(Sky::Rain, When::Day(1)), "No rain tomorrow, lad. It looks sunny.");
        assert_eq!(w(Sky::Umbrella, When::Day(0)), "Aye, take one, lad. There's a lot of rain today.");
        assert_eq!(w(Sky::Temperature, When::Now), "It's 17 degrees outside, lad.");
        assert_eq!(w(Sky::Jacket, When::Now), "Aye, lad, it's 17 degrees out there.");
        assert_eq!(w(Sky::Humidity, When::Now), "The humidity's at 49 percent, lad.");
        assert_eq!(w(Sky::General, When::Week), "The next days, lad: today rainy, 15 to 26 degrees; tomorrow sunny, minus 2 to 20 degrees.");
        assert_eq!(w(Sky::General, When::Weekend), "The weekend, lad: tomorrow sunny, minus 2 to 20 degrees.");
        assert_eq!(w(Sky::General, When::Day(4)), "I can't see that far ahead, lad.");
        assert!(weather_says(&format!("[Cached Home Assistant snapshot]\n{HOUSE}"), T, Sky::Rain, When::Now).starts_with("Home Assistant isn't answering"));
        assert!(weather_says("", T, Sky::General, When::Now).contains("can't reach"));
        assert_eq!(weather_in_hindi(HOUSE, T, Sky::General, When::Day(1)), "कल का मौसम: धूप, -2 से 20 डिग्री।");
        assert!(weather_in_hindi(HOUSE, T, Sky::General, When::Now).starts_with("अभी बाहर बारिश, तापमान 17 डिग्री।"));
    }

    #[test]
    fn numbers_of_the_house_said() {
        assert_eq!(server(HOUSE, Ask::Server), "The server's up, lad: processor at 8 percent, 56 degrees, running for 5 days and 11 hours.");
        assert_eq!(server(HOUSE, Ask::ServerHeat), "The server's at 56 degrees, lad.");
        assert_eq!(server(HOUSE, Ask::ServerLoad), "On the server, lad: processor at 8 percent, 1.96 of 3.73 gigabytes of memory used, the disk 55 percent full.");
        assert!(server("", Ask::Server).contains("isn't answering"));
        assert_eq!(electricity(HOUSE, Ask::Bill), "The bill's at 243 rupees so far, lad. At this rate the month comes to about 474.");
        assert_eq!(electricity(HOUSE, Ask::PowerNow), "The house is using about 95 watts right now, lad.");
        assert_eq!(electricity("Sensors:\n- PC GPU Power: 18.1 W", Ask::PowerNow), "I don't have that number right now, lad.");
        assert_eq!(electricity(HOUSE, Ask::Units), "0.9 units today, lad, and 28 this month.");
        assert_eq!(net_speed(HOUSE), "The last speed test said 87 megabits down and 77 up, lad, with a ping of 11 milliseconds.");
        assert_eq!(disks(&look_at_pc("pc_stats")), "C has 120 gigabytes free, D has 900 gigabytes free, lad.");
        assert_eq!(phone_battery(Some((12, "discharging".into(), String::new())), false), "Your phone's at 12 percent, lad. Plug it in.");
        assert_eq!(phone_battery(Some((64, "charging".into(), String::new())), false), "Your phone's at 64 percent and charging, lad.");
        assert_eq!(door_battery(8.0, true, false, Some(T - 60), T), "The door sensor's at 8 percent, lad. Charge it now, before it goes dark.");
        assert_eq!(door_battery(8.0, false, false, Some(T - 5 * 3600), T), "The door sensor was at 8 percent at 9:05 AM, lad. If it isn't on the charger yet, now's the time.");
        assert_eq!(door_battery(12.0, false, true, Some(T - 60), T), "The door sensor's at 12 percent, lad, and on the charger.");
        assert!(door_battery(64.0, true, false, None, T).starts_with("Not yet"));
        assert_eq!(door_sensor(Some(12.0), true, Some(T - 3600), None, T), "The door sensor's at 12 percent, lad. It last reported at 1:05 PM. It's on the charger.");
        assert_eq!(
            door_sensor(Some(64.0), false, Some(T - 3600), Some(T + 7200), T),
            "The door sensor's at 64 percent, lad. It last reported at 1:05 PM, and the next report should come at 4:05 PM."
        );
    }

    #[test]
    fn the_door_when_its_sensor_sleeps() {
        assert_eq!(unix_of("2026-12-25T08:35:00+00:00"), Some(T));
        assert_eq!(unix_of("2026-12-25T14:05:00.123456+05:30"), Some(T));
        assert_eq!(door(Some("off"), Some(true), Some(T - 60), T), "No, lad, the door's closed.");
        assert_eq!(door(Some("on"), Some(true), None, T), "Aye, lad, the door's open.");
        assert_eq!(door(Some("off"), None, Some(T - 14 * 3600 - 6 * 60), T), "The door sensor's asleep, lad. It was closed when it last reported, yesterday at 11:59 PM.");
        assert!(door(None, None, None, T).contains("can't reach"));
        assert!(door(Some("unavailable"), None, None, T).contains("isn't answering"));
    }

    #[test]
    fn what_plays_and_what_is_on() {
        assert_eq!(playing_says(Some(("Starboy".into(), "The Weeknd".into(), true))), "That's Starboy by The Weeknd, lad.");
        assert_eq!(playing_says(Some(("Starboy".into(), "The Weeknd".into(), false))), "Nothing right now, lad. The last one was Starboy by The Weeknd.");
        assert_eq!(playing_says(None), "Nothing's playing on the PC, lad.");
        assert!(playing_says(Some(("तेरे लिए".into(), "Someone".into(), true))).starts_with("ये गाना है"));
        let s = |state, asked, done| switched("light", "tube light", state, asked, done);
        assert_eq!(s(Some(true), Some(true), false).say, "Aye, lad, the light's on.");
        assert_eq!(s(Some(true), None, false).say, "The light's on, lad.");
        let still = s(Some(true), Some(false), true);
        assert_eq!((still.say.as_str(), still.offer.as_deref()), ("No, lad, the light's still on. Shall I turn it off?", Some("turn off the tube light")));
        assert!(s(None, None, false).say.contains("can't reach"));
    }
}
