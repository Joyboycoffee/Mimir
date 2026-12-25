//! The light and the fan by name, straight to Home Assistant: "turn the tube light on",
//! "please turn the tube light switch off", "lights off", and timed ones: "turn the tube light on and
//! then after 5 seconds turn it off", "turn off the light in 10 minutes", "turn it on for 5 seconds".
//! When the time is cut off ("turn the tube light off and turn it back on after"), Mimir does the first
//! part and asks how long.
//!
//! These never go to the chat model, which answers from a snapshot of the house that can be seconds
//! old: on 9 Dec it said "it's on already" right after switching the tube light off, without switching
//! anything. Timed ones never become a timer that rings and asks to be dismissed: the later steps run
//! quietly in the background. Anything that is not plainly such a command goes on to the other rules ("is the light on?"
//! to facts.rs, "kill the lights" to basics.rs), and what none of them knows to the chat model.

use crate::ha::HaClient;
use crate::timer::format_duration_friendly;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A device Mimir switches on and off by name.
#[derive(Debug)]
pub struct VoiceDevice {
    pub entity_id: &'static str,
    /// What Mimir calls it out loud.
    pub name: &'static str,
    /// Its spoken names: lowercase, without "the"/"my", with "tube light" written as one word.
    pub aliases: &'static [&'static str],
}

pub const TUBELIGHT_LOCAL_ENTITY: &str = "switch.my_room_tubelight_local";
pub const TUBELIGHT_CLOUD_ENTITY: &str = "switch.my_room_tubelight_switch_1";
/// The rule for the door in Home Assistant switches the tube light on when the door opens and off soon after it closes,
/// as long as the light is still the door's own. This button makes it the user's: the rule leaves it alone.
pub const KEEP_LIGHT_BUTTON: &str = "input_button.keep_door_light_on";

/// The fan in the room, whatever Home Assistant calls it: the first `fan.` it has.
pub const FAN: &str = "fan.";

/// The light comes first: what only holds for the light looks at the first one.
pub const VOICE_DEVICES: &[VoiceDevice] = &[
    VoiceDevice {
        entity_id: TUBELIGHT_LOCAL_ENTITY,
        name: "tube light",
        aliases: &[
            "tubelight", "tubelight switch", "tubelight switch 1", "tubelight switch one", "light", "lights",
            "light switch", "room light", "room lights", "bedroom light", "bedroom lights", "main light",
            "ceiling light",
        ],
    },
    VoiceDevice {
        entity_id: FAN,
        name: "fan",
        aliases: &[
            "fan", "fans", "silent fan", "silent fans", "room fan", "room fans", "bedroom fan", "ceiling fan", "table fan",
            // the silent fan as speech-to-text heard it
            "silent pants", "silent fanform", "silent fan form", "silent fence", "silent phone fan",
        ],
    },
];

/// What to do with one device: (seconds after the step before, on?) in order. A first step at
/// 0 seconds happens right away.
#[derive(Clone, Debug)]
pub struct DevicePlan {
    pub device: &'static VoiceDevice,
    pub steps: Vec<(u64, bool)>,
    /// The state of one more step whose time was cut off ("... and turn it back on after"). Its
    /// `steps` all happen right away, then Mimir asks how long.
    pub then: Option<bool>,
}

/// Said before a command: "uh, can you please ...", "okay Mimir, ...", "I told you to ...".
const LEADING: &[&str] = &[
    "hey mimir", "mimir", "uh", "uhh", "um", "umm", "hmm", "er", "erm", "ah", "oh", "okay", "ok", "so", "hey",
    "yo", "please", "kindly", "just", "now", "and", "also", "then", "can you please", "could you please",
    "would you please", "will you please", "can you", "could you", "would you", "will you", "you can", "you may",
    "you should", "i want to", "id like to", "go ahead and", "i said", "i told you to", "i asked you to", "i want you to", "i need you to", "i would like you to",
    "id like you to", "come on", "lad", "mate", "bro", "brother", "buddy", "dude", "man", "son", "maybe",
    "quickly", "quick",
];

/// Said after it: "... on, please", "... off for me, lad", "... on again".
const TRAILING: &[&str] = &[
    "please", "for me", "now", "right now", "again", "quickly", "already", "too", "as well", "lad", "mate",
    "bro", "brother", "buddy", "dude", "man", "son", "mimir", "thanks", "thank you", "will you", "would you",
    "could you", "can you", "ok", "okay", "in my room", "in the room", "in here", "or so", "quick", "real quick",
    "really quick", "fast", "real fast", "more", "longer", "for a while", "for a bit", "for now", "for some time", "for a moment",
    "until i say stop", "until i say so", "until i tell you", "until further notice", "till i say stop", "till i say so", "till i tell you",
];

/// Words between the steps of one request: "turn it on and then after 5 seconds turn it off".
const JOINERS: &[&str] = &["and then", "and after that", "after that", "and afterwards", "afterwards", "then", "and"];

const VERBS: &[&str] = &["turn", "switch", "put", "power", "flip", "flick", "shut"];
/// "keep the light on", "leave it on": said while the door's rule is about to switch it off.
const KEEP_VERBS: &[&str] = &["keep", "leave"];
const DETERMINERS: &[&str] = &["the", "my", "that", "this", "our", "all"];
/// "after 5 seconds", "in 10 minutes", "within a minute"
const DELAY_WORDS: &[&str] = &["after", "in", "within"];
/// Sounds that carry nothing, dropped wherever they are: "turn off the uh tube light".
const HESITATIONS: &[&str] = &["uh", "uhh", "uhm", "um", "umm", "er", "erm", "hmm", "ah", "eh"];
/// Said before a time without changing it: "after about 10 minutes", "in like five seconds", "for the next 3 minutes".
const HEDGES: &[&str] = &["about", "around", "roughly", "approximately", "like", "just", "maybe", "exactly", "the next", "next", "lets say", "say"];
/// The wait of a step whose time was cut off: "turn it back on after".
const ASK: u64 = u64::MAX;
/// How a question starts: "is the light on?", "did you turn it off?".
const QUESTION_WORDS: &[&str] = &[
    "is", "are", "was", "were", "did", "does", "do", "has", "have", "what", "whats", "why", "when", "where",
    "which", "who", "how", "hows",
];
/// "Never mind", as the answer to "After how long?".
const DECLINES: &[&str] = &[
    "no", "nah", "nope", "no thanks", "never mind", "nevermind", "cancel", "cancel it", "cancel that",
    "forget it", "forget about it", "leave it", "skip it", "dont",
];

/// A waiting step lives only in memory and is gone if Mimir restarts, so nothing waits longer than this.
const MAX_WAIT_SECS: u64 = 12 * 3600;
const MAX_STEPS: usize = 6;

/// A word, or a spoken duration ("5 seconds", "half an hour") in seconds.
#[derive(Clone, Debug, PartialEq)]
enum Tok {
    W(String),
    Dur(u64),
}

/// Which device a step names: one by name, or "it" (the device named before it).
#[derive(Clone, Copy, Debug)]
enum Target {
    Named(&'static VoiceDevice),
    It,
}

#[derive(Debug)]
enum Part {
    /// "wait 5 seconds"
    Wait(u64),
    /// "after 5 seconds turn it off", "turn it on for 5 seconds"
    Switch { target: Target, on: bool, delay: u64, hold: Option<u64> },
}

/// The plan in `text` when the whole of it is on/off commands for one device in [`VOICE_DEVICES`]
/// (timed or not, plus filler such as "please"), else None. `it` is the device "it" means when the
/// request itself names none: the one switched in the request just before.
pub fn detect_device_plan(text: &str, it: Option<&'static VoiceDevice>) -> Option<DevicePlan> {
    let cleaned = plain_lengths(&crate::speech::fix_misheard_names(text));
    // Commas usually part the steps ("turn it on, wait 5 seconds, then turn it off"), but speech-to-text
    // also puts them round a hesitation ("turn off the, uh, tube light")
    parts_of(&cleaned, true)
        .and_then(|parts| plan_of(parts, it))
        .or_else(|| parts_of(&cleaned, false).and_then(|parts| plan_of(parts, it)))
}

/// The whole of `text` switches one device right away ("turn on the tube light"): no time in it, no second step, and
/// it does not sound cut off ("turn off the light and").
pub fn switches_now(text: &str) -> bool {
    let t = text.trim();
    if sounds_cut_off(t) {
        return false;
    }
    detect_device_plan(t, None)
        .or_else(|| crate::speech::heard_light_command(t).and_then(|meant| detect_device_plan(meant, None)))
        .is_some_and(|p| p.then.is_none() && matches!(p.steps.as_slice(), [(0, _)]))
}

/// The whole of `text` is for one device, now or with a time in it: "turn on the tube light for ten seconds".
pub fn is_for_a_device(text: &str) -> bool {
    !sounds_cut_off(text.trim()) && detect_device_plan(text, None).is_some_and(|p| p.then.is_none())
}

fn sounds_cut_off(t: &str) -> bool {
    const GOES_ON: &[&str] = &["and", "then", "after", "for", "in", "at", "but", "or", "when", "if", "until", "till", "the", "a"];
    let last = t.trim_end_matches(|c: char| !c.is_alphanumeric()).rsplit(' ').next().unwrap_or("").to_lowercase();
    t.ends_with(['\u{2026}', ',', '-']) || t.ends_with("...") || GOES_ON.contains(&last.as_str())
}

fn plan_of(parts: Vec<Part>, it: Option<&'static VoiceDevice>) -> Option<DevicePlan> {
    let mut device: Option<&'static VoiceDevice> = None;
    let mut steps: Vec<(u64, bool)> = Vec::new();
    let mut wait = 0u64;
    for part in parts {
        match part {
            Part::Wait(secs) => wait = wait.saturating_add(secs),
            Part::Switch { target, on, delay, hold } => {
                let dev = match target {
                    Target::Named(d) => d,
                    Target::It => device.or(it)?,
                };
                if device.is_some_and(|d| d.entity_id != dev.entity_id) {
                    return None;
                }
                device = Some(dev);
                push_step(&mut steps, wait.saturating_add(delay), on)?;
                wait = 0;
                if let Some(secs) = hold {
                    push_step(&mut steps, secs, !on)?;
                }
            }
        }
    }
    // A cut-off time can only end the request, after steps that happen right away
    let then = if steps.last().is_some_and(|s| s.0 == ASK) { steps.pop().map(|s| s.1) } else { None };
    if steps.iter().any(|s| s.0 == ASK) || (then.is_some() && steps.iter().any(|s| s.0 > 0)) {
        return None;
    }
    let total: u64 = steps.iter().map(|s| s.0).sum();
    if wait > 0 || (steps.is_empty() && then.is_none()) || steps.len() > MAX_STEPS || total > MAX_WAIT_SECS {
        return None; // "turn it on and wait 5 seconds" says nothing about what comes after the wait
    }
    Some(DevicePlan { device: device?, steps, then })
}

/// The answer to "After how long?" when it is just a time: "10 minutes", "after ten minutes, lad",
/// "in five seconds", "make it about a minute". None for anything else.
pub fn spoken_wait(text: &str) -> Option<u64> {
    let mut found = None;
    for chunk in plain_lengths(text).split(['.', ',', '?', '!', ';', ':']) {
        let toks = with_durations(&chunk_words(chunk));
        let mut t = strip_filler(&toks);
        if let [m, i, rest @ ..] = t {
            if is_word(m, &["make"]) && is_word(i, &["it"]) {
                t = rest;
            }
        }
        if let [w, rest @ ..] = t {
            if is_word(w, &["after", "in", "within", "for", "wait"]) {
                t = rest;
            }
        }
        if let [rest @ .., l] = t {
            if is_word(l, &["later", "from"]) {
                t = rest;
            }
        }
        match t {
            [] => {}
            [Tok::Dur(d)] if found.is_none() && *d > 0 => found = Some(*d),
            _ => return None,
        }
    }
    found.filter(|&d| d <= MAX_WAIT_SECS)
}

/// Whether `text` turns down "After how long?": "never mind", "no", "cancel that, lad".
pub fn declines(text: &str) -> bool {
    let mut said = false;
    for chunk in text.split(['.', ',', '?', '!', ';', ':']) {
        let toks = with_durations(&chunk_words(chunk));
        let t = strip_filler(&toks);
        if t.is_empty() {
            continue;
        }
        let words: Vec<&str> = t
            .iter()
            .filter_map(|x| match x {
                Tok::W(s) => Some(s.as_str()),
                Tok::Dur(_) => None,
            })
            .collect();
        if words.len() != t.len() || !DECLINES.contains(&words.join(" ").as_str()) {
            return false;
        }
        said = true;
    }
    said
}

/// Whether the chat model's `reply` to the command `request` says a light is on or off now ("Done,
/// tube light's back on."). That is only true when Home Assistant took a call: on 9 Dec at 8 PM it said
/// exactly that without calling it. A question ("did you turn it off?") is answered, not claimed.
pub fn claims_a_switch(request: &str, reply: &str) -> bool {
    let asked_toks = with_durations(&chunk_words(request));
    let asked = strip_filler(&asked_toks);
    if asked.first().is_some_and(|t| is_word(t, QUESTION_WORDS)) || !asked.iter().any(|t| is_word(t, VERBS)) {
        return false;
    }
    let said = chunk_words(reply);
    let has = |phrase: &str| {
        let pw: Vec<&str> = phrase.split(' ').collect();
        said.windows(pw.len()).any(|win| win.iter().zip(&pw).all(|(a, b)| a == b))
    };
    let names_a_light = VOICE_DEVICES[0].aliases.iter().any(|a| has(a));
    let negated = ["not", "didnt", "couldnt", "cant", "cannot", "wont", "unable", "failed", "sorry", "dont", "isnt"]
        .iter()
        .any(|w| has(w));
    names_a_light && (has("on") || has("off")) && !negated
}

/// The same right after a light order, for a request without a verb: "Give me another 40 seconds." -> "Tube light's back on,
/// another 40 seconds on the clock." (23 Dec, twice, and it stayed dark).
pub fn says_it_is_switched(request: &str, reply: &str) -> bool {
    const BEFORE: &[&str] = &["back", "now", "its", "it", "is", "are", "light", "lights", "tubelight"];
    const DENIES: &[&str] = &["not", "didnt", "couldnt", "cant", "cannot", "wont", "unable", "failed", "sorry", "dont", "isnt", "never", "if", "when", "still"];
    let asked = chunk_words(request);
    if asked.first().is_some_and(|w| QUESTION_WORDS.contains(&w.as_str())) || !recently_asked() {
        return false;
    }
    reply.split_inclusive(['.', '!', '?', ';']).filter(|s| !s.ends_with('?')).any(|s| {
        let w = chunk_words(s);
        let state = |i: usize| matches!(w[i].as_str(), "on" | "off");
        let ends = |i: usize| w.get(i + 1).map_or(true, |n| matches!(n.as_str(), "now" | "lad" | "again" | "for" | "another" | "and" | "brother" | "mate" | "man"));
        !w.iter().any(|x| DENIES.contains(&x.as_str())) && (1..w.len()).any(|i| state(i) && BEFORE.contains(&w[i - 1].as_str()) && ends(i))
    })
}

/// The last light order, for what is said about it next: "give me another 40 seconds" once it is over, "it never turned on".
struct Last {
    device: &'static VoiceDevice,
    steps: Vec<(u64, bool)>,
    at: Instant,
    /// What its last timed step did, and when
    over: Option<(bool, Instant)>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);
/// "Give me another minute" may come this long after the light went off
const AGAIN_WITHIN: Duration = Duration::from_secs(5 * 60);
/// A complaint is about the light order this long before it
const COMPLAINT_WITHIN: Duration = Duration::from_secs(3 * 60);

fn last() -> std::sync::MutexGuard<'static, Option<Last>> {
    LAST.lock().unwrap_or_else(|e| e.into_inner())
}

fn remember(device: &'static VoiceDevice, steps: &[(u64, bool)]) {
    *last() = Some(Last { device, steps: steps.to_vec(), at: Instant::now(), over: None });
}

fn recently_asked() -> bool {
    last().as_ref().is_some_and(|l| l.at.elapsed() < COMPLAINT_WITHIN || l.over.is_some_and(|(_, at)| at.elapsed() < COMPLAINT_WITHIN))
}

/// When a timed light order ended with the light off, if that was a moment ago.
pub fn went_off() -> Option<Instant> {
    last().as_ref()?.over.filter(|(on, at)| !on && at.elapsed() < AGAIN_WITHIN).map(|(_, at)| at)
}

/// On right away, and off after `secs`: the light he named, else the one that has just gone off.
pub fn on_for(secs: u64, named: bool) -> Option<DevicePlan> {
    let device = if named { &VOICE_DEVICES[0] } else { went_off().and_then(|_| last().as_ref().map(|l| l.device))? };
    Some(DevicePlan { device, steps: vec![(0, true), (secs, false)], then: None })
}

/// "It never turned on", "the lights are still off": the order before, once more.
pub fn not_done(text: &str) -> Option<DevicePlan> {
    let want = should_be(text)?;
    let l = last();
    let l = l.as_ref()?;
    let steps = if l.steps.first() == Some(&(0, want)) && l.at.elapsed() < COMPLAINT_WITHIN {
        l.steps.clone()
    } else if l.over.is_some_and(|(on, at)| on == want && at.elapsed() < COMPLAINT_WITHIN) {
        vec![(0, want)]
    } else {
        return None;
    };
    Some(DevicePlan { device: l.device, steps, then: None })
}

/// What a complaint about the light wants: "still off" and "never turned on" want it on.
fn should_be(text: &str) -> Option<bool> {
    const NO: &[&str] = &["never", "didnt", "hasnt", "wasnt", "isnt", "doesnt", "arent", "havent", "wont", "werent", "nothing", "not"];
    const BETWEEN: &[&str] = &[
        "turn", "turned", "turning", "switch", "switched", "switching", "go", "goes", "went", "gone", "come", "came", "coming", "been", "be", "get", "got", "even",
        "actually", "really", "the", "light", "lights", "tubelight", "it", "yet", "properly", "at", "all",
    ];
    // "The light didn't turn on when I came in" tells of something, "the fan is still on" is about something else
    const ELSE: &[&str] = &[
        "yesterday", "morning", "night", "earlier", "always", "sometimes", "usually", "every", "when", "if", "because", "until", "till", "after", "before", "why",
        "how", "fan", "fans", "ac", "tv", "pc", "computer", "laptop", "music", "song", "spotify", "phone", "server", "speaker", "speakers", "screen", "monitor", "door",
        "video", "game", "wifi", "bluetooth", "charger", "timer", "alarm", "mic", "microphone",
    ];
    let all = chunk_words(&crate::speech::fix_misheard_names(text));
    let has = |list: &[&str]| all.iter().any(|w| list.contains(&w.as_str()));
    if all.len() > 16 || has(ELSE) || !(has(&["light", "lights", "tubelight", "it", "its", "they"]) || all.len() <= 4) {
        return None;
    }
    let corrected = all.windows(2).any(|w| w[0] == "i" && matches!(w[1].as_str(), "mean" | "meant"));
    // the state he names, and whether he says that it is not so
    let mut said: Option<(bool, bool)> = None;
    for clause in text.split(['.', ',', '?', '!', ';']) {
        let w = chunk_words(&crate::speech::fix_misheard_names(clause));
        let Some(at) = w.iter().rposition(|x| x == "on" || x == "off") else { continue };
        let on = w[at] == "on";
        if let Some((state, _)) = &mut said {
            // "It never turned off. Turned on, I mean."
            if corrected {
                *state = on;
            }
            continue;
        }
        if QUESTION_WORDS.contains(&w[0].as_str()) {
            return None;
        }
        let i = w[..at].iter().rposition(|x| !BETWEEN.contains(&x.as_str()))?;
        let not_so = match w[i].as_str() {
            "still" => false,
            // "do not turn on", "please not on"
            "not" if i > 0 && !matches!(w[i - 1].as_str(), "did" | "is" | "are" | "was" | "has" | "its" | "it" | "light" | "lights" | "tubelight" | "still" | "does" | "were") => return None,
            x if NO.contains(&x) => true,
            _ => return None,
        };
        said = Some((on, not_so));
    }
    said.map(|(on, not_so)| on == not_so)
}

/// Add a step. Repeating the state the step before left, with no wait, adds nothing ("on. on.");
/// the opposite with no wait ("on and off") is not a plan.
fn push_step(steps: &mut Vec<(u64, bool)>, delay: u64, on: bool) -> Option<()> {
    if delay == 0 {
        if let Some(&(_, before)) = steps.last() {
            return (before == on).then_some(());
        }
    }
    steps.push((delay, on));
    Some(())
}

/// Carry out `plan` and say what happens: its first step now when it has no wait, the rest quietly
/// in the background, then the question when its last time was cut off. A plan for a device replaces
/// whatever an earlier one still had waiting for it. False with the reply when something could not
/// be done (the reply says what).
pub fn run_device_plan(ha: &HaClient, plan: DevicePlan) -> (String, bool) {
    let dev = plan.device;
    let (id, replaced) = begin_plan(dev.entity_id);
    let mut later: &[(u64, bool)] = &plan.steps;
    let mut now = None;
    if let Some(&(0, on)) = later.first() {
        if let Err(why) = switch_now(ha, dev, on) {
            end_plan(dev.entity_id, id);
            return (why, false);
        }
        now = Some(on);
        later = &later[1..];
    }
    remember(dev, &plan.steps);
    if later.is_empty() {
        end_plan(dev.entity_id, id);
    } else {
        run_later(ha.clone(), dev, id, later.to_vec(), now.is_none());
    }
    let mut reply = match (plan.then, now) {
        (None, _) => describe(dev.name, now, later),
        (Some(_), Some(on)) => format!("{}'s {}.", capitalized(dev.name), on_off(on)),
        (Some(_), None) => String::new(),
    };
    if replaced {
        reply.push_str(" That cancels the timed one from before.");
    }
    // "Turn the tube light off and turn it back on after": the time did not come through
    if let Some(then) = plan.then {
        let what = match now {
            Some(on) if on != then => format!("turn it back {}", on_off(then)),
            Some(_) => format!("turn it {}", on_off(then)),
            None => format!("turn the {} {}", dev.name, on_off(then)),
        };
        reply = format!("{} After how long should I {}, lad?", reply, what).trim_start().to_string();
    }
    (reply, true)
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// Backup entity when the primary local entity is unavailable or not loaded.
pub fn fallback_entity_for(entity_id: &str) -> Option<&'static str> {
    match entity_id {
        TUBELIGHT_LOCAL_ENTITY => Some(TUBELIGHT_CLOUD_ENTITY),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchFailure {
    Offline,
    HaDown,
    Rejected,
}

fn try_single_entity(
    ha: &HaClient,
    domain: &str,
    service: &str,
    entity_id: &str,
    data: Option<&serde_json::Value>,
) -> (Result<serde_json::Value, SwitchFailure>, bool) {
    // Home Assistant skips a switch that is offline without an error: look before saying it switched
    let state = ha.get_state(entity_id);
    if state.as_deref().is_ok_and(|s| matches!(s, "unavailable" | "unknown")) {
        return (Err(SwitchFailure::Offline), false);
    }
    if let Err(ref err) = state {
        // If only this entity is missing (404), allow fallback without marking HA down
        if err.contains("404") {
            return (Err(SwitchFailure::Offline), false);
        }
        return (Err(SwitchFailure::HaDown), true);
    }
    if service == "turn_on" {
        take_from_the_door(ha, entity_id);
    }
    let res = ha.call_service(domain, service, entity_id, data);
    println!("[local-ha] {}.{}({}) -> {}", domain, service, entity_id, res);
    if res["ok"].as_bool() == Some(true) {
        (Ok(res), false)
    } else {
        (Err(SwitchFailure::Rejected), false)
    }
}

fn switch_with_fallback_inner(
    ha: &HaClient,
    domain: &str,
    service: &str,
    entity_id: &str,
    data: Option<&serde_json::Value>,
) -> (Result<(String, serde_json::Value), SwitchFailure>, serde_json::Value) {
    match try_single_entity(ha, domain, service, entity_id, data) {
        (Ok(res), _) => (Ok((entity_id.to_string(), res.clone())), res),
        (Err(first_err), ha_unreachable) => {
            if !ha_unreachable {
                if let Some(fb) = fallback_entity_for(entity_id) {
                    let fb_domain = fb.split('.').next().unwrap_or(domain);
                    match try_single_entity(ha, fb_domain, service, fb, data) {
                        (Ok(fb_res), _) => {
                            println!("[local-ha] fallback {} -> {}", entity_id, fb);
                            return (Ok((fb.to_string(), fb_res.clone())), fb_res);
                        }
                        (Err(fb_err), _) => {
                            return (
                                Err(fb_err),
                                serde_json::json!({"ok": false, "error": format!("primary and fallback failed ({:?})", fb_err)}),
                            );
                        }
                    }
                }
            }
            (
                Err(first_err),
                serde_json::json!({"ok": false, "error": format!("switch failed ({:?})", first_err)}),
            )
        }
    }
}

/// Whoever asks Mimir for the light wants it to stay on: without this, "turn on the light" while the door's light is
/// still on changed nothing, and the door's rule switched it off a few seconds later.
fn take_from_the_door(ha: &HaClient, entity_id: &str) {
    if matches!(entity_id, TUBELIGHT_LOCAL_ENTITY | TUBELIGHT_CLOUD_ENTITY) {
        ha.call_service("input_button", "press", KEEP_LIGHT_BUTTON, None);
    }
}

/// Call a Home Assistant service on `entity_id`, falling back to its backup entity when offline. For the chat model
/// and the Page Down key; like a spoken command, it replaces what an earlier one still had waiting for the device.
pub fn call_service_with_fallback(
    ha: &HaClient,
    domain: &str,
    service: &str,
    entity_id: &str,
    data: Option<&serde_json::Value>,
) -> (String, serde_json::Value) {
    drop_waiting_steps(entity_id);
    match switch_with_fallback_inner(ha, domain, service, entity_id, data) {
        (Ok((used, _)), res) => {
            if let (Some(d), "turn_on" | "turn_off") = (voice_device(entity_id), service) {
                remember(d, &[(0, service == "turn_on")]);
            }
            (used, res)
        }
        (Err(_), res) => (entity_id.to_string(), res),
    }
}

/// Switch `dev` right away. Err is what to tell the user when that did not happen.
fn switch_now(ha: &HaClient, dev: &VoiceDevice, on: bool) -> Result<(), String> {
    let (service, word) = if on { ("turn_on", "on") } else { ("turn_off", "off") };
    let entity = entity_of(ha, dev).ok_or_else(|| NO_FAN.to_string())?;
    let domain = entity.split('.').next().unwrap_or("switch");
    match switch_with_fallback_inner(ha, domain, service, &entity, None).0 {
        Ok(_) => Ok(()),
        Err(SwitchFailure::Offline) => Err(format!(
            "The {}'s switch is offline right now, lad, so I can't turn it {}. It has no power or no Wi-Fi.",
            dev.name, word
        )),
        Err(_) if ha.refuses_token() => Err(format!(
            "I couldn't turn the {} {}, lad. Home Assistant doesn't accept my login any more, so I need a new token.",
            dev.name, word
        )),
        Err(SwitchFailure::HaDown) => {
            // 9 Dec, 7:50 PM: the server was on but Home Assistant only started at 7:55
            Err(format!(
                "I can't reach Home Assistant right now, lad, so I couldn't turn the {} {}. The server may be off or still starting.",
                dev.name, word
            ))
        }
        Err(SwitchFailure::Rejected) => {
            Err(format!("I couldn't turn the {} {}, lad. Home Assistant didn't take the command.", dev.name, word))
        }
    }
}

/// How long after the request Mimir's answer may start, and how long it can hold up the first wait.
const ANSWER_STARTS_WITHIN: Duration = Duration::from_secs(5);
const ANSWER_ENDS_WITHIN: Duration = Duration::from_secs(15);

/// When the first wait of a plan begins: once Mimir has finished saying "... and after 30 seconds it'll be off". It
/// used to begin when the light came on. On 22 Dec it was on for exactly 30 seconds, but Mimir talked for the first 7,
/// so for the user it went off after 23. Without a spoken answer it begins with the request.
fn once_it_is_said(asked: Instant, first_wait: Duration, speaking: impl Fn() -> bool) -> Instant {
    const LOOK: Duration = Duration::from_millis(40);
    while !speaking() {
        if asked.elapsed() + LOOK >= first_wait.min(ANSWER_STARTS_WITHIN) {
            return asked;
        }
        std::thread::sleep(LOOK);
    }
    while speaking() && asked.elapsed() < ANSWER_ENDS_WITHIN {
        std::thread::sleep(LOOK);
    }
    Instant::now()
}

/// The steps after the first, in a background thread: no timer, no alarm, nothing said, only "3 minutes over" in a small
/// pill at the top of the screen and a line in mimir.log. A newer plan for the same device stops whatever is still waiting here. `as_it_is`: nothing is
/// switched right now, the light stays as it is until the first step.
fn run_later(ha: HaClient, dev: &'static VoiceDevice, id: u64, steps: Vec<(u64, bool)>, as_it_is: bool) {
    let asked = Instant::now();
    std::thread::spawn(move || {
        let Some(&(first_wait, first_on)) = steps.first() else { return };
        // "turn it off in 30 seconds": on until then, also when the door switched it on
        if as_it_is && !first_on {
            take_from_the_door(&ha, dev.entity_id);
        }
        let mut from = once_it_is_said(asked, Duration::from_secs(first_wait), crate::audio::is_speaking);
        for (delay, on) in steps {
            let more = wait_for_step(dev.entity_id, id, from + Duration::from_secs(delay), on);
            if !is_current(dev.entity_id, id) {
                return;
            }
            let done = switch_now(&ha, dev, on);
            crate::overlay::time_over(&over_text(delay + more.as_secs(), dev.name, on, done.is_ok()), done.is_ok());
            let msg = match done {
                Ok(()) => {
                    if let Some(l) = last().as_mut().filter(|l| l.device.entity_id == dev.entity_id) {
                        l.over = Some((on, Instant::now()));
                    }
                    let after = asked.elapsed().as_secs_f32();
                    format!("Timed switch: {} {} ({:.1} s after it was asked)", dev.name, on_off(on), after)
                }
                Err(why) => format!("Timed switch failed: {}", why),
            };
            from = Instant::now();
            match ha.base_dir() {
                Some(dir) => crate::log_line(&dir, &msg),
                None => println!("{}", msg),
            }
        }
        end_plan(dev.entity_id, id);
    });
}

/// What the small pill says when a wait is over: "3 minutes over".
fn over_text(secs: u64, name: &str, on: bool, worked: bool) -> String {
    let over = format!("{} over", format_duration_friendly(secs));
    if worked { over } else { format!("{}, but the {} didn't go {}", over, name, on_off(on)) }
}

/// The newest plan of a device.
struct Waiting {
    /// Its number: an older plan stops when this is not its own any more
    id: u64,
    /// It still has steps waiting
    waits: bool,
    asked: Instant,
    /// When its next step comes and what that switches; None while Mimir still answers
    next: Option<(Instant, bool)>,
    /// "30 seconds more" for that step
    more: Duration,
}

fn plans() -> &'static Mutex<HashMap<&'static str, Waiting>> {
    static PLANS: OnceLock<Mutex<HashMap<&'static str, Waiting>>> = OnceLock::new();
    PLANS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A new plan for `entity`: earlier ones stop. Its number, and whether an earlier one had steps waiting.
fn begin_plan(entity: &'static str) -> (u64, bool) {
    let mut all = plans().lock().unwrap();
    let (last, replaced) = all.get(entity).map_or((0, false), |p| (p.id, p.waits));
    all.insert(entity, Waiting { id: last + 1, waits: true, asked: Instant::now(), next: None, more: Duration::ZERO });
    (last + 1, replaced)
}

/// Something newer was asked for the device behind `entity_id`, not as a plan: the steps still waiting are dropped.
pub fn drop_waiting_steps(entity_id: &str) {
    if let Some(d) = voice_device(entity_id) {
        let (id, _) = begin_plan(d.entity_id);
        end_plan(d.entity_id, id);
    }
}

/// The device behind an entity, also when that is its backup.
pub fn voice_device(entity_id: &str) -> Option<&'static VoiceDevice> {
    VOICE_DEVICES.iter().find(|d| {
        d.entity_id == entity_id || fallback_entity_for(d.entity_id) == Some(entity_id) || (d.entity_id == FAN && entity_id.starts_with(FAN))
    })
}

const NO_FAN: &str = "I don't see a fan in Home Assistant, lad.";

/// What a device is called in Home Assistant: the fan is looked up in what is known of the house.
pub fn entity_of(ha: &HaClient, dev: &VoiceDevice) -> Option<String> {
    if dev.entity_id == FAN { first_fan(&ha.known_summary()) } else { Some(dev.entity_id.to_string()) }
}

/// Whether the light or the fan is on right now; None when Home Assistant does not say.
pub fn state_of(ha: &HaClient, dev: &VoiceDevice) -> Option<bool> {
    let entity = entity_of(ha, dev)?;
    let mut state = ha.get_state(&entity);
    let gone = match &state {
        Ok(s) => matches!(s.as_str(), "unavailable" | "unknown"),
        Err(e) => e.contains("404"),
    };
    if let Some(backup) = fallback_entity_for(&entity).filter(|_| gone) {
        state = ha.get_state(backup);
    }
    match state.as_deref() {
        Ok("on") => Some(true),
        Ok("off") => Some(false),
        _ => None,
    }
}

/// Whether the fan is on, and its speed in percent.
pub fn fan_now(ha: &HaClient) -> Option<(bool, i64)> {
    ha.get_percentage(&entity_of(ha, &VOICE_DEVICES[1])?).ok()
}

/// "- fan.bedroom (Bedroom Fan): off, pct=50" -> "fan.bedroom"
fn first_fan(summary: &str) -> Option<String> {
    let id = summary.lines().find_map(|l| l.trim_start().strip_prefix("- ").filter(|l| l.starts_with(FAN)))?;
    id.split([' ', ':']).next().filter(|id| id.len() > FAN.len()).map(str::to_string)
}

/// How fast the fan is to turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    /// Percent
    To(i64),
    By(i64),
}

/// "Set the fan to 50 percent", "fan speed 80", "make the fan slower", "full speed fan". All of the words have to be about
/// that; "fan speed" alone asks for it.
pub fn fan_speed(w: &[&str]) -> Option<Speed> {
    const FILL: &[&str] = &[
        "set", "put", "turn", "make", "run", "keep", "get", "bring", "change", "adjust", "the", "my", "silent", "room", "bedroom", "ceiling", "fan", "fans", "speed",
        "to", "at", "on", "of", "it", "a", "bit", "little", "power", "with", "in", "percent", "level", "go", "spin", "more", "by",
    ];
    const FULL: &[&str] = &["full", "max", "maximum", "highest", "fullest"];
    const FASTER: &[&str] = &["faster", "up", "increase", "raise", "stronger", "quicker", "higher"];
    const SLOWER: &[&str] = &["slower", "down", "decrease", "lower", "reduce", "slow", "weaker", "gentler", "quieter"];
    const NAMED: &[(&str, i64)] = &[("low", 25), ("lowest", 10), ("minimum", 10), ("min", 10), ("half", 50), ("medium", 50), ("mid", 50), ("middle", 50), ("high", 75)];
    if !w.iter().any(|x| matches!(*x, "fan" | "fans")) || w.len() < 2 {
        return None;
    }
    let (mut to, mut full, mut dir) = (None, false, 0i64);
    let mut i = 0;
    while i < w.len() {
        let x = w[i];
        // "speed up" and "slow down" say one thing
        if (x == "speed" && w.get(i + 1) == Some(&"up")) || (x == "slow" && w.get(i + 1) == Some(&"down")) {
            dir += if x == "speed" { 1 } else { -1 };
            i += 2;
            continue;
        }
        let owned: Vec<String> = w[i..].iter().map(|s| s.to_string()).collect();
        if let Some((n, k)) = read_number(&owned).filter(|_| !matches!(x, "a" | "an" | "another")) {
            if to.is_some() {
                return None;
            }
            let percent = w.get(i + k) == Some(&"percent");
            to = Some((n as i64, percent));
            i += k;
            continue;
        }
        if let Some((_, n)) = NAMED.iter().find(|(name, _)| *name == x) {
            to = Some((*n, true));
        } else if FULL.contains(&x) {
            full = true;
        } else if FASTER.contains(&x) {
            dir += 1;
        } else if SLOWER.contains(&x) {
            dir -= 1;
        } else if !FILL.contains(&x) {
            return None;
        }
        i += 1;
    }
    match (to, full, dir) {
        (None, true, _) => Some(Speed::To(100)),
        // "increase the fan by 20 percent", and "turn the fan up to 60"
        (Some((n, true)), false, d) if d != 0 && w.contains(&"by") => Some(Speed::By(n * d.signum())),
        // "set the fan to 3" is a level, and how many there are is not known here
        (Some((n, percent)), false, _) if n <= 100 && (percent || n >= 10) => Some(Speed::To(n)),
        (None, false, d) if d != 0 => Some(Speed::By(20 * d.signum())),
        _ => None,
    }
}

/// Sets the fan's speed: what to say, and whether it only stands still ("faster" with the fan off).
pub fn set_fan_speed(ha: &HaClient, speed: Speed) -> (String, bool) {
    let Some(entity) = entity_of(ha, &VOICE_DEVICES[1]) else { return (NO_FAN.into(), false) };
    let to = match speed {
        Speed::To(n) => n,
        Speed::By(d) => match ha.get_percentage(&entity) {
            Ok((on, now)) if on && now > 0 => (now + d).clamp(10, 100),
            Ok(_) if d > 0 => return ("The fan's off, lad.".into(), true),
            Ok(_) => return ("The fan's off already, lad.".into(), false),
            Err(_) => return ("I can't reach the fan right now, lad.".into(), false),
        },
    };
    match switch_with_fallback_inner(ha, "fan", "set_percentage", &entity, Some(&serde_json::json!({ "percentage": to }))).0 {
        Ok(_) if to == 0 => ("Fan's off, lad.".into(), false),
        Ok(_) if to == 100 => ("Fan's at full speed, lad.".into(), false),
        Ok(_) => (format!("Fan's at {} percent, lad.", to), false),
        Err(SwitchFailure::Offline) => ("The fan is offline right now, lad. It has no power or no Wi-Fi.".into(), false),
        Err(_) if ha.refuses_token() => ("Home Assistant doesn't accept my login any more, lad, so I couldn't set the fan.".into(), false),
        Err(_) => ("I couldn't set the fan, lad. Home Assistant didn't take it.".into(), false),
    }
}

/// "Turn on door light all day": a switch by the name it has in Home Assistant. Its entity, its name, on or off.
pub fn named_switch(w: &[&str], summary: &str) -> Option<(String, String, bool)> {
    let (on, said) = match w {
        ["turn" | "switch" | "put", p @ ("on" | "off"), name @ ..] => (*p == "on", name),
        ["enable" | "activate" | "start", name @ ..] => (true, name),
        ["disable" | "deactivate", name @ ..] => (false, name),
        ["turn" | "switch" | "put", name @ .., p @ ("on" | "off")] => (*p == "on", name),
        [name @ .., p @ ("on" | "off")] => (*p == "on", name),
        _ => return None,
    };
    let said = if let ["the" | "my", r @ ..] = said { r } else { said };
    let bare = if let [r @ .., "mode" | "switch"] = said { r } else { said };
    if bare.len() < 2 || bare.len() > 8 {
        return None;
    }
    let mut found: Vec<(u8, String, String)> = Vec::new();
    for line in summary.lines() {
        let Some((id, rest)) = line.trim_start().strip_prefix("- ").and_then(|l| l.split_once(" (")) else { continue };
        if !["switch.", "input_boolean.", "light."].iter().any(|k| id.starts_with(k)) || voice_device(id).is_some() {
            continue;
        }
        let Some((name, _)) = rest.rsplit_once("): ") else { continue };
        let words: Vec<String> = crate::basics::words(name);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        for s in [said, bare] {
            let same = s.iter().zip(&words).filter(|(a, b)| a == b).count();
            let fit = if s == &words[..] {
                0
            } else if s.len() == words.len() && s.len() >= 4 && same + 1 == s.len() {
                1 // "low light all day" was "door light all day"
            } else if s.len() >= 2 && words.len() > s.len() && words.ends_with(s) {
                2 // "full speed override" of the "Silent Fan Full Speed Override"
            } else {
                continue;
            };
            found.push((fit, id.to_string(), name.to_string()));
        }
    }
    let best = found.iter().map(|f| f.0).min()?;
    found.retain(|f| f.0 == best);
    found.dedup();
    match &found[..] {
        [(_, id, name)] => Some((id.clone(), name.clone(), on)),
        _ => None,
    }
}

/// Switches it: what to say.
pub fn switch_named(ha: &HaClient, entity: &str, name: &str, on: bool) -> String {
    let domain = entity.split('.').next().unwrap_or("switch");
    match switch_with_fallback_inner(ha, domain, if on { "turn_on" } else { "turn_off" }, entity, None).0 {
        Ok(_) => format!("{} is {}, lad.", name, on_off(on)),
        Err(SwitchFailure::Offline) => format!("{} is offline right now, lad, so I can't turn it {}.", name, on_off(on)),
        Err(_) if ha.refuses_token() => "Home Assistant doesn't accept my login any more, lad, so nothing was switched.".into(),
        Err(_) => format!("I couldn't turn {} {}, lad. Home Assistant didn't take it.", name, on_off(on)),
    }
}

/// "Turn on the light at 7 pm", "at 7 turn the light off": the device, on or off, and the time. `now`: seconds of the day.
fn clock_plan(text: &str, now: u32) -> Option<(&'static VoiceDevice, bool, u32, u32, u64)> {
    let low = text.to_lowercase().replace("p.m.", "pm").replace("a.m.", "am").replace("p.m", "pm").replace("a.m", "am");
    let cleaned: String = low.chars().map(|c| if c.is_ascii_alphanumeric() || c == ':' { c } else { ' ' }).collect();
    let w: Vec<&str> = cleaned.split_whitespace().collect();
    let at = w.iter().enumerate().find_map(|(i, x)| (*x == "at").then(|| crate::timer::spoken_clock(&w[i + 1..]).map(|(c, k)| (i, c, k))).flatten())?;
    let (i, clock, k) = at;
    let rest = [&w[..i], &w[i + 1 + k..]].concat().join(" ");
    let plan = detect_device_plan(&rest, None).filter(|p| p.then.is_none())?;
    let [(0, on)] = plan.steps[..] else { return None };
    let (hh, mm, wait) = clock.next_from(now);
    Some((plan.device, on, hh, mm, wait))
}

/// The same, carried out: what to say, and the device.
pub fn at_a_clock_time(ha: &HaClient, text: &str) -> Option<(String, &'static VoiceDevice)> {
    let now = (SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() + 19800) % 86400;
    let (device, on, hh, mm, wait) = clock_plan(text, now as u32)?;
    let clock = crate::ha::format_clock_12h(hh, mm);
    if wait > MAX_WAIT_SECS {
        return Some((format!("{} is more than 12 hours away, lad, and I don't keep a switch in mind for longer than that.", clock), device));
    }
    let (reply, done) = run_device_plan(ha, DevicePlan { device, steps: vec![(wait.max(1), on)], then: None });
    if !done {
        return Some((reply, device));
    }
    Some((format!("Right, lad. At {} the {} goes {}, if the PC is still on by then.", clock, device.name, on_off(on)), device))
}

fn is_current(entity: &str, id: u64) -> bool {
    plans().lock().unwrap().get(entity).is_some_and(|p| p.id == id)
}

/// Sleeps until `at`, and longer when he asks for more time meanwhile: how much more it was.
fn wait_for_step(entity: &str, id: u64, at: Instant, on: bool) -> Duration {
    let set = |f: &dyn Fn(&mut Waiting)| {
        if let Some(p) = plans().lock().unwrap().get_mut(entity).filter(|p| p.id == id) {
            f(p);
        }
    };
    set(&|p| p.next = Some((at, on)));
    let more = loop {
        let more = plans().lock().unwrap().get(entity).filter(|p| p.id == id).map_or(Duration::ZERO, |p| p.more);
        let left = (at + more).saturating_duration_since(Instant::now());
        if left.is_zero() {
            break more;
        }
        std::thread::sleep(left);
    };
    set(&|p| (p.next, p.more) = (None, Duration::ZERO));
    more
}

fn end_plan(entity: &str, id: u64) {
    if let Some(p) = plans().lock().unwrap().get_mut(entity) {
        if p.id == id {
            p.waits = false;
        }
    }
}

/// When the newest switch that still waits was asked for.
pub fn waiting_since() -> Option<Instant> {
    plans().lock().unwrap().values().filter(|p| p.waits).map(|p| p.asked).max()
}

/// Gives the newest switch that waits `secs` more. What to say; None when nothing waits.
pub fn wait_longer(secs: u64) -> Option<String> {
    let mut all = plans().lock().unwrap();
    let (entity, p) = all.iter_mut().filter(|(_, p)| p.waits).max_by_key(|(_, p)| p.asked)?;
    p.more += Duration::from_secs(secs);
    let name = voice_device(entity).map_or("light", |d| d.name);
    let added = format!("{} more, lad", capitalized(&format_duration_friendly(secs)));
    Some(match p.next {
        Some((at, on)) => {
            let left = (at + p.more).saturating_duration_since(Instant::now()).as_secs_f32().round() as u64;
            format!("{}. The {} goes {} in {}.", added, name, on_off(on), format_duration_friendly(left))
        }
        None => format!("{}, for the {}.", added, name),
    })
}

/// "Add 30 seconds more to the light timer", "make it a minute longer", "keep it on for another 30 seconds".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Longer {
    pub secs: u64,
    /// He named the light, or something that is "on"
    pub light: bool,
    /// He named the light itself
    pub named: bool,
    pub timer: bool,
}

pub fn asks_longer(text: &str) -> Option<Longer> {
    let words = chunk_words(&plain_lengths(&crate::speech::fix_misheard_names(text)));
    let all = with_durations(&words);
    let toks = strip_filler(&all);
    let mut lengths = toks.iter().filter_map(|t| if let Tok::Dur(d) = t { Some(*d) } else { None });
    let (secs, None) = (lengths.next()?, lengths.next()) else { return None };
    const MAY_BE_SAID: &[&str] = &[
        "add", "extend", "increase", "lengthen", "prolong", "make", "give", "keep", "leave", "let", "stay", "put", "set", "turn", "wait", "more", "extra",
        "additional", "longer", "it", "that", "this", "the", "my", "a", "to", "by", "for", "of", "on", "timer", "timers", "alarm", "countdown",
        "tubelight", "light", "lights", "we", "i", "you", "just", "running", "current", "now", "time", "me", "please", "and", "last", "than",
        "before", "also", "some", "should", "need", "want", "can", "could", "would", "be", "is", "have",
    ];
    if toks.iter().any(|t| matches!(t, Tok::W(w) if !MAY_BE_SAID.contains(&w.as_str()))) {
        return None;
    }
    let word = |i: usize| if let Some(Tok::W(w)) = toks.get(i) { w.as_str() } else { "" };
    let has = |list: &[&str]| toks.iter().any(|t| is_word(t, list));
    let at = toks.iter().position(|t| matches!(t, Tok::Dur(_)))?;
    // "add a timer for 30 seconds" and "one more timer" ask for a new one
    let new_one = (0..toks.len()).any(|i| matches!(word(i), "a" | "more" | "extra" | "additional") && matches!(word(i + 1), "timer" | "alarm" | "countdown"));
    let said_more = words.iter().any(|w| matches!(w.as_str(), "more" | "extra" | "additional" | "another" | "longer"));
    let adds = (at > 0 && word(at - 1) == "add") || has(&["extend", "increase", "lengthen", "prolong"]);
    let timer = has(&["timer", "timers", "alarm", "countdown"]);
    let named = has(&["tubelight", "light", "lights"]);
    let light = named || (!timer && has(&["on"]) && has(KEEP_VERBS));
    (secs > 0 && secs <= MAX_WAIT_SECS && !new_one && (said_more || adds)).then_some(Longer { secs, light, named, timer })
}

/// "Tube light's on, and after 5 seconds it'll be off, as you asked, lad."
fn describe(name: &str, now: Option<bool>, later: &[(u64, bool)]) -> String {
    let word = |on: bool| if on { "on" } else { "off" };
    let Some((&(first_wait, first_on), rest)) = later.split_first() else {
        return confirmation(name, now.unwrap_or(true));
    };
    let mut s = match now {
        Some(on) => format!(
            "{}'s {}, and after {} it'll be {}",
            capitalized(name),
            word(on),
            format_duration_friendly(first_wait),
            word(first_on)
        ),
        None => format!("Right, lad, in {} the {} goes {}", format_duration_friendly(first_wait), name, word(first_on)),
    };
    for &(wait, on) in rest {
        s.push_str(&format!(", then {} after that it'll be {}", format_duration_friendly(wait), word(on)));
    }
    s.push_str(if now.is_some() { ", as you asked, lad." } else { "." });
    s
}

fn confirmation(name: &str, on: bool) -> String {
    let pick = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0) % 3;
    match (on, pick) {
        (true, 0) => format!("{}'s on, lad.", capitalized(name)),
        (true, 1) => format!("Done, {}'s on.", name),
        (true, _) => format!("There you go, lad, {}'s on.", name),
        (false, 0) => format!("{}'s off, lad.", capitalized(name)),
        (false, 1) => format!("Done, {}'s off.", name),
        (false, _) if name == "fan" => "There you go, lad, fan's off.".into(),
        (false, _) => format!("Lights out, lad. {}'s off.", capitalized(name)),
    }
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
}

/// The steps of `text` in spoken order, or None when any part of it is not a step or filler. With
/// `commas` false a comma is only a pause inside a step.
fn parts_of(text: &str, commas: bool) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    for chunk in text.split(|c: char| matches!(c, '.' | '?' | '!' | ';' | ':') || (commas && c == ',')) {
        let toks = with_durations(&chunk_words(chunk));
        for piece in split_at_joiners(&toks) {
            if let Some(part) = read_part(piece)? {
                parts.push(part);
            }
        }
    }
    Some(parts)
}

/// Lowercase words. "tube light", "tube lights" and "tubelights" become "tubelight"; apostrophes go
/// ("don't" -> "dont") so that a "don't" is never mistaken for filler.
fn chunk_words(s: &str) -> Vec<String> {
    let cleaned: String = s
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { ' ' })
        .collect();
    let mut out: Vec<String> = Vec::new();
    for w in cleaned.split_whitespace() {
        if HESITATIONS.contains(&w) {
            continue; // "turn off the uh tube light"
        }
        if matches!(w, "light" | "lights") && out.last().is_some_and(|p| p == "tube") {
            out.pop();
            out.push("tubelight".into());
        } else if w == "tubelights" {
            out.push("tubelight".into());
        } else {
            out.push(w.to_string());
        }
    }
    // "turn it on at after 10 minutes" (9 Dec, 7:59 PM): an "at" before "after" or "in" says nothing
    let mut i = 0;
    while i + 1 < out.len() {
        if out[i] == "at" && DELAY_WORDS.contains(&out[i + 1].as_str()) {
            out.remove(i);
        } else {
            i += 1;
        }
    }
    out
}

fn with_durations(words: &[String]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        // "about 10 minutes", "like five seconds"
        let hedge = HEDGES
            .iter()
            .map(|h| h.split(' '))
            .filter(|h| h.clone().zip(&words[i..]).filter(|(a, b)| a == b).count() == h.clone().count())
            .map(Iterator::count)
            .find(|n| read_duration(&words[i + n..]).is_some())
            .unwrap_or(0);
        if let Some((secs, used)) = read_duration(&words[i + hedge..]) {
            out.push(Tok::Dur(secs));
            i += hedge + used;
        } else {
            out.push(Tok::W(words[i].clone()));
            i += 1;
        }
    }
    out
}

/// "1.5 minutes" -> "90 seconds" and "2\u{bd} hours" -> "2 and a half hours": all that follows takes the dot for the end of
/// a sentence.
pub fn plain_lengths(text: &str) -> String {
    if !text.contains(['.', '/', '\u{bd}']) {
        return text.to_string();
    }
    let spaced = text.replace('\u{bd}', " 1/2 ");
    let words: Vec<&str> = spaced.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if w == "1/2" {
            let after_a_number = out.last().is_some_and(|p| read_number(&[p.to_lowercase()]).is_some());
            out.push(if after_a_number { "and a half" } else { "half a" }.into());
            i += 1;
            continue;
        }
        let next = words.get(i + 1).copied().unwrap_or("");
        let unit = next.trim_end_matches(|c: char| !c.is_alphanumeric());
        match (w.contains('.').then(|| w.parse::<f64>().ok()).flatten(), unit_secs(&unit.to_lowercase())) {
            (Some(n), Some(secs)) if n > 0.0 => {
                out.push(format!("{} seconds{}", (n * secs as f64).round() as u64, &next[unit.len()..]));
                i += 2;
            }
            _ => {
                out.push(w.to_string());
                i += 1;
            }
        }
    }
    out.join(" ")
}

/// The first length of time in `text`, in seconds: "set a timer for one and a half minutes".
pub fn first_length(text: &str) -> Option<u64> {
    let words = chunk_words(&plain_lengths(text));
    (0..words.len()).find_map(|i| read_duration(&words[i..])).map(|(secs, _)| secs)
}

/// A spoken duration at the start of `w`, in seconds, and how many words it took: "5 seconds",
/// "an hour", "half an hour", "1 hour 30 minutes", "2 minutes and 30 seconds", "twenty five seconds".
pub(crate) fn read_duration(w: &[String]) -> Option<(u64, usize)> {
    let mut total: u64 = 0;
    let mut used = 0;
    while let Some((secs, k)) = read_length(&w[used..]) {
        total = total.saturating_add(secs);
        used += k;
        // "2 minutes and 30 seconds"
        if w.get(used).is_some_and(|x| x == "and") && read_length(&w[used + 1..]).is_some() {
            used += 1;
        }
    }
    (used > 0).then_some((total, used))
}

/// One number and its unit: "5 seconds", "30 more seconds", "half a minute", "quarter of an hour", "one and a half
/// minute", "an hour and a half" (23 Dec: the halves were not understood).
fn read_length(w: &[String]) -> Option<(u64, usize)> {
    let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
    let skip = |i: usize, list: &[&str]| i + usize::from(list.contains(&at(i)));
    let i = skip(0, &["a"]);
    let part = match (at(i), at(i + 1)) {
        ("half", _) => Some((1, 2, i + 1)),
        ("quarter", _) => Some((1, 4, i + 1)),
        ("three", "quarters") => Some((3, 4, i + 2)),
        _ => None,
    };
    if let Some((up, down, i)) = part {
        let i = skip(skip(i, &["of"]), &["a", "an"]);
        return unit_secs(at(i)).map(|u| (u * up / down, i + 1));
    }
    let (n, i) = read_number(w)?;
    let i = skip(i, &["more", "extra", "additional"]);
    let and_a_half = |i: usize| {
        let half = skip(i + 1, &["a"]);
        (at(i) == "and" && at(half) == "half").then_some(half + 1)
    };
    // "two and a half minutes"
    if let Some(j) = and_a_half(i) {
        return unit_secs(at(j)).map(|u| (n.saturating_mul(u) + u / 2, j + 1));
    }
    let unit = unit_secs(at(i))?;
    // "an hour and a half", not "an hour and half a minute"
    match and_a_half(i + 1).filter(|j| unit_secs(at(skip(*j, &["a", "an"]))).is_none()) {
        Some(j) => Some((n.saturating_mul(unit) + unit / 2, j)),
        None => Some((n.saturating_mul(unit), i + 1)),
    }
}

fn unit_secs(u: &str) -> Option<u64> {
    match u {
        "second" | "seconds" | "sec" | "secs" => Some(1),
        "minute" | "minutes" | "min" | "mins" => Some(60),
        "hour" | "hours" | "hr" | "hrs" => Some(3600),
        _ => None,
    }
}

/// A count at the start of `w`, and how many words it took: "5", "five", "twenty five", "an".
fn read_number(w: &[String]) -> Option<(u64, usize)> {
    let first = w.first()?.as_str();
    if let Ok(n) = first.parse::<u64>() {
        return Some((n, 1));
    }
    // "for another 30 seconds", "another minute"
    if first == "another" {
        return Some(read_number(&w[1..]).map_or((1, 1), |(n, k)| (n, k + 1)));
    }
    // "a couple of minutes", "couple seconds"
    let lead = usize::from(first == "a" && w.get(1).is_some_and(|s| s == "couple"));
    if w.get(lead).is_some_and(|s| s == "couple") {
        let of = usize::from(w.get(lead + 1).is_some_and(|s| s == "of"));
        return Some((2, lead + 1 + of));
    }
    let ones = |s: &str| -> Option<u64> {
        Some(match s {
            "one" | "a" | "an" => 1,
            "two" => 2,
            "three" => 3,
            "four" => 4,
            "five" => 5,
            "six" => 6,
            "seven" => 7,
            "eight" => 8,
            "nine" => 9,
            "ten" => 10,
            "eleven" => 11,
            "twelve" => 12,
            "thirteen" => 13,
            "fourteen" => 14,
            "fifteen" => 15,
            "sixteen" => 16,
            "seventeen" => 17,
            "eighteen" => 18,
            "nineteen" => 19,
            _ => return None,
        })
    };
    let tens = match first {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return ones(first).map(|n| (n, 1)),
    };
    // "twenty five"
    match w.get(1).map(String::as_str) {
        Some(s) if !matches!(s, "a" | "an") && ones(s).is_some_and(|n| n < 10) => Some((tens + ones(s)?, 2)),
        _ => Some((tens, 1)),
    }
}

/// `toks` cut where a joiner ("and then", "then", "and", ...) stands.
fn split_at_joiners(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut pieces = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < toks.len() {
        let n = phrase_at(&toks[i..], JOINERS, false);
        if n > 0 {
            pieces.push(&toks[start..i]);
            i += n;
            start = i;
        } else {
            i += 1;
        }
    }
    pieces.push(&toks[start..]);
    pieces
}

/// How many tokens at the front (or the end) of `toks` the longest phrase in `list` covers.
fn phrase_at(toks: &[Tok], list: &[&str], from_end: bool) -> usize {
    list.iter()
        .filter_map(|p| {
            let pw: Vec<&str> = p.split(' ').collect();
            if pw.len() > toks.len() {
                return None;
            }
            let part = if from_end { &toks[toks.len() - pw.len()..] } else { &toks[..pw.len()] };
            part.iter().zip(&pw).all(|(t, w)| matches!(t, Tok::W(s) if s == w)).then_some(pw.len())
        })
        .max()
        .unwrap_or(0)
}

fn strip_filler(mut toks: &[Tok]) -> &[Tok] {
    loop {
        let front = phrase_at(toks, LEADING, false);
        if front > 0 {
            toks = &toks[front..];
            continue;
        }
        let back = phrase_at(toks, TRAILING, true);
        if back > 0 {
            toks = &toks[..toks.len() - back];
            continue;
        }
        return toks;
    }
}

fn is_word(t: &Tok, list: &[&str]) -> bool {
    matches!(t, Tok::W(s) if list.contains(&s.as_str()))
}

/// One piece between joiners: Some(None) for filler only ("please", "come on, son"), None when it is
/// neither filler nor a step.
fn read_part(toks: &[Tok]) -> Option<Option<Part>> {
    let mut t = strip_filler(toks);
    if t.is_empty() {
        return Some(None);
    }
    // "wait 5 seconds", "wait for a minute", "after 5 seconds", "5 seconds later"
    match t {
        [w, Tok::Dur(d)] if is_word(w, &["wait", "after", "in"]) => return Some(Some(Part::Wait(*d))),
        [w, f, Tok::Dur(d)] if is_word(w, &["wait"]) && is_word(f, &["for"]) => return Some(Some(Part::Wait(*d))),
        [Tok::Dur(d), l] if is_word(l, &["later"]) => return Some(Some(Part::Wait(*d))),
        _ => {}
    }
    let mut delay = 0;
    let mut hold = None;
    // "after 5 seconds turn it off", "5 seconds later turn it off"
    match t {
        [w, Tok::Dur(d), rest @ ..] if is_word(w, DELAY_WORDS) => {
            delay = *d;
            t = strip_filler(rest);
        }
        [Tok::Dur(d), l, rest @ ..] if is_word(l, &["later"]) => {
            delay = *d;
            t = strip_filler(rest);
        }
        _ => {}
    }
    // "... after 5 seconds", "... 5 seconds later", "... after 5 seconds from now", "... for 5 seconds",
    // and a time that was cut off: "... turn it back on after"
    for _ in 0..2 {
        match t {
            [rest @ .., w, Tok::Dur(d)] if delay == 0 && is_word(w, DELAY_WORDS) => {
                delay = *d;
                t = strip_filler(rest);
            }
            [rest @ .., Tok::Dur(d), l] if delay == 0 && is_word(l, &["later", "from"]) => {
                delay = *d;
                t = strip_filler(rest);
                if let [before @ .., w] = t {
                    if is_word(w, DELAY_WORDS) {
                        t = strip_filler(before);
                    }
                }
            }
            [rest @ .., w, Tok::Dur(d)] if hold.is_none() && is_word(w, &["for"]) => {
                hold = Some(*d);
                t = strip_filler(rest);
            }
            [rest @ .., w] if delay == 0 && hold.is_none() && is_word(w, DELAY_WORDS) => {
                delay = ASK;
                t = strip_filler(rest);
            }
            [rest @ .., w] if delay == 0 && hold.is_none() && is_word(w, &["for"]) => {
                hold = Some(ASK);
                t = strip_filler(rest);
            }
            _ => break,
        }
    }
    let words: Vec<&str> = t
        .iter()
        .map(|x| match x {
            Tok::W(s) => Some(s.as_str()),
            Tok::Dur(_) => None,
        })
        .collect::<Option<_>>()?;
    let (target, on) = parse_command(&words)?;
    Some(Some(Part::Switch { target, on, delay, hold }))
}

/// One command without its filler and timing: "turn on the tubelight", "switch the light back off",
/// "tubelight switch on", "the lights off", "turn it off", or a lone "off" after another step.
fn parse_command(w: &[&str]) -> Option<(Target, bool)> {
    if let [p] | ["back", p] = w {
        return particle(p).map(|on| (Target::It, on));
    }
    let (first, rest) = w.split_first()?;
    // "make the light on"
    if KEEP_VERBS.contains(first) || *first == "make" {
        let (p, obj) = rest.split_last()?;
        return Some((target(obj)?, particle(p)?));
    }
    if VERBS.contains(first) {
        let allowed = |on: bool| !(*first == "shut" && on); // "shut off", never "shut on"
        // "turn on the X"
        if let Some((p, obj)) = rest.split_first() {
            if let (Some(on), Some(target)) = (particle(p), target(obj)) {
                return allowed(on).then_some((target, on));
            }
        }
        // "turn the X on", "turn it back on"
        let (p, obj) = rest.split_last()?;
        let obj = match obj {
            [before @ .., "back"] => before,
            _ => obj,
        };
        let (on, target) = (particle(p)?, target(obj)?);
        return allowed(on).then_some((target, on));
    }
    // "tubelight on", "the lights off" (but not a bare "it off")
    let (p, obj) = w.split_last()?;
    let on = particle(p)?;
    match target(obj)? {
        Target::It => None,
        named => Some((named, on)),
    }
}

fn particle(w: &str) -> Option<bool> {
    match w {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// The device named by `words` ("the tubelight switch", "my room light"), or "it".
fn target(words: &[&str]) -> Option<Target> {
    if words == ["it"] || words == ["them"] {
        return Some(Target::It);
    }
    let start = words.iter().take_while(|w| DETERMINERS.contains(w)).count();
    let name = words[start..].join(" ");
    VOICE_DEVICES.iter().find(|d| d.aliases.contains(&name.as_str())).map(Target::Named)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    const TUBE: &str = TUBELIGHT_LOCAL_ENTITY;
    /// The door's rule told to leave the light alone.
    const LET_GO: &str = "press input_button.keep_door_light_on";
    /// Held by each test that runs a plan for the tube light itself (a plan replaces the plans for its device) or
    /// that has a step waiting (it waits while another test pretends to speak).
    pub static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn plan(s: &str) -> Option<Vec<(u64, bool)>> {
        detect_device_plan(s, None).map(|p| {
            assert_eq!(p.device.entity_id, TUBE);
            assert_eq!(p.then, None, "{s}");
            p.steps
        })
    }

    /// A plan whose last time was cut off: the steps for right now, and the state to ask about.
    fn unfinished(s: &str, it: Option<&'static VoiceDevice>) -> Option<(Vec<(u64, bool)>, bool)> {
        detect_device_plan(s, it).and_then(|p| Some((p.steps, p.then?)))
    }

    #[test]
    fn halves_and_points_in_a_length_of_time() {
        for (said, secs) in [
            ("one and a half minute", 90),
            ("two and a half minutes", 150),
            ("one and half minutes", 90),
            ("a minute and a half", 90),
            ("an hour and a half", 5400),
            ("half a minute", 30),
            ("half an hour", 1800),
            ("a half hour", 1800),
            ("quarter of an hour", 900),
            ("three quarters of an hour", 2700),
            ("1.5 minutes", 90),
            ("1\u{bd} hours", 5400),
            ("1 1/2 hours", 5400),
            ("0.5 hours", 1800),
            ("1 hour 30 minutes", 5400),
            ("2 minutes and 30 seconds", 150),
            ("an hour and half a minute", 3630),
            ("twenty five seconds", 25),
            ("30 more seconds", 30),
            ("another 30 seconds", 30),
            ("another minute", 60),
        ] {
            assert_eq!(first_length(&format!("set a timer for {}", said)), Some(secs), "{}", said);
            assert_eq!(spoken_wait(&format!("after {}.", said)), Some(secs), "{}", said);
            assert_eq!(plan(&format!("Can you turn on the tube light for {}?", said)), Some(vec![(0, true), (secs, false)]), "{}", said);
        }
        for t in ["and a half", "half", "a half of it", "more seconds", "three", "version 1.5 of it"] {
            assert_eq!(first_length(t), None, "{}", t);
        }
    }

    #[test]
    fn lengths_with_words_around_them() {
        for (said, secs) in [
            ("Turn on the tube light for the next three minutes.", 180),
            ("Turn on the tube light for, let's say, 70 seconds.", 70),
            ("Turn on the light for like 5 minutes.", 300),
        ] {
            assert_eq!(plan(said), Some(vec![(0, true), (secs, false)]), "{}", said);
        }
        for s in ["Turn on the light for a while.", "Turn on the light until I say stop.", "Keep the light on for now, turn on the light."] {
            if let Some(steps) = plan(s) {
                assert_eq!(steps, vec![(0, true)], "{}", s);
            }
        }
        assert_eq!(plan("Turn on the light until I say stop."), Some(vec![(0, true)]));
    }

    const HOUSE: &str = "Controllable devices:\n- fan.bedroom (Bedroom Fan): off, pct=50\n- input_boolean.porch (Porch light all day): off\n\
        - switch.bedroom_full (Bedroom Fan Full Speed Override): off\n- switch.pump (Water Pump): on\n- sensor.power (Power Draw On): 40";

    #[test]
    fn the_fan_is_a_device_of_its_own() {
        for (s, on) in [("Turn on the fan.", true), ("Okay, turn on silent fans.", true), ("Can you turn on the silent pants?", true), ("Fan off.", false), ("switch the fan off", false)] {
            let p = detect_device_plan(s, None).unwrap_or_else(|| panic!("{s}"));
            assert_eq!((p.device.entity_id, p.steps), (FAN, vec![(0, on)]), "{}", s);
        }
        let p = detect_device_plan("Turn on the fan for 10 minutes.", None).unwrap();
        assert_eq!((p.device.name, p.steps), ("fan", vec![(0, true), (600, false)]));
        assert_eq!(first_fan(HOUSE).as_deref(), Some("fan.bedroom"));
        assert_eq!(first_fan("- switch.pump (Water Pump): on"), None);
        for s in ["I'm a big fan.", "Turn on the fan club song.", "The fan is loud.", "silent pants"] {
            assert!(detect_device_plan(s, None).is_none(), "{}", s);
        }
    }

    #[test]
    fn how_fast_the_fan_turns() {
        let f = |s: &str| {
            let w = crate::basics::core(s);
            fan_speed(&w.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (s, want) in [
            ("Set the fan to 50 percent.", Speed::To(50)),
            ("fan speed 80", Speed::To(80)),
            ("Set the fan speed to thirty percent.", Speed::To(30)),
            ("Full speed fan.", Speed::To(100)),
            ("Put the fan on low.", Speed::To(25)),
            ("Make the fan faster.", Speed::By(20)),
            ("Slow down the fan.", Speed::By(-20)),
            ("Speed up the fan a bit.", Speed::By(20)),
            ("Increase the fan by 30 percent.", Speed::By(30)),
            ("Turn the fan down.", Speed::By(-20)),
        ] {
            assert_eq!(f(s), Some(want), "{}", s);
        }
        for s in ["fan speed", "the fan", "Turn on the fan.", "What is the fan speed?", "Set the fan to 3.", "Speed up.", "fan of the year 2020", "fan at 150 percent"] {
            assert_eq!(f(s), None, "{}", s);
        }
    }

    #[test]
    fn switches_by_the_name_they_have() {
        let n = |s: &str| {
            let w = crate::basics::core(s);
            named_switch(&w.iter().map(String::as_str).collect::<Vec<_>>(), HOUSE).map(|(id, _, on)| (id, on))
        };
        let is = |id: &str, on: bool| Some((id.to_string(), on));
        assert_eq!(n("Turn on porch light all day."), is("input_boolean.porch", true));
        assert_eq!(n("Turn off the torch light all day mode."), is("input_boolean.porch", false));
        assert_eq!(n("Turn on bedroom fan full speed override."), is("switch.bedroom_full", true));
        assert_eq!(n("Turn on full speed override."), is("switch.bedroom_full", true));
        assert_eq!(n("switch the water pump off"), is("switch.pump", false));
        for s in ["Turn on the pump song.", "Turn off the tube light.", "Turn on power draw on.", "Water pump.", "Turn on the TV.", "water the plants"] {
            assert_eq!(n(s), None, "{}", s);
        }
    }

    #[test]
    fn the_light_at_a_time_of_the_clock() {
        let at = |s: &str, h: u32, m: u32| clock_plan(s, h * 3600 + m * 60).map(|(d, on, hh, mm, wait)| (d.name, on, hh, mm, wait));
        assert_eq!(at("Turn off the light at 11:30.", 21, 0), Some(("tube light", false, 23, 30, 9000)));
        assert_eq!(at("Turn on the light at 7 pm.", 18, 0), Some(("tube light", true, 19, 0, 3600)));
        assert_eq!(at("At 7 a.m. turn on the fan.", 6, 59), Some(("fan", true, 7, 0, 60)));
        for s in ["Turn off the light in 10 minutes.", "Look at the light at 7.", "Turn on the light.", "Meet me at 7."] {
            assert_eq!(at(s, 12, 0), None, "{}", s);
        }
    }

    /// 23 Dec: it set a second timer of 30 seconds.
    #[test]
    fn more_time_for_what_waits() {
        let of = |t: &str| asks_longer(t).map(|l| (l.secs, l.light, l.timer));
        assert_eq!(of("Add 30 seconds more to the light timer we just set."), Some((30, true, true)));
        assert_eq!(of("add 5 minutes to the timer"), Some((300, false, true)));
        assert_eq!(of("Can you extend the timer by one and a half minutes?"), Some((90, false, true)));
        assert_eq!(of("make it 30 seconds longer"), Some((30, false, false)));
        assert_eq!(of("30 more seconds please"), Some((30, false, false)));
        assert_eq!(of("give me another minute"), Some((60, false, false)));
        assert_eq!(of("Keep the light on for another 30 seconds."), Some((30, true, false)));
        assert_eq!(of("leave it on for 2 more minutes"), Some((120, true, false)));
        for t in [
            "set a timer for 30 seconds",
            "add a timer for 5 minutes",
            "one more timer for 10 minutes",
            "set another timer for 30 seconds",
            "turn off the light in another 30 seconds",
            "turn on the light for 30 seconds",
            "remind me in 5 more minutes to drink water",
            "add milk to the list",
            "wait 5 seconds",
        ] {
            assert_eq!(of(t), None, "{}", t);
        }
    }

    /// 23 Dec, 7:45 and 7:52 PM: the light only came on, or not at all.
    #[test]
    fn more_light_after_it_went_off_and_an_order_that_did_nothing() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let of = |t: &str| asks_longer(t).map(|l| (l.secs, l.named));
        assert_eq!(of("Turn, keep the light on for another 20 seconds."), Some((20, true)));
        assert_eq!(of("Turn on the light for another minute."), Some((60, true)));
        assert_eq!(on_for(20, true).unwrap().steps, vec![(0, true), (20, false)]);

        *last() = None;
        assert!(on_for(40, false).is_none() && not_done("Lights are still off, man.").is_none());
        remember(&VOICE_DEVICES[0], &[(0, true), (40, false)]);
        assert!(on_for(40, false).is_none(), "it is still on");
        // "on" did nothing: the whole order again
        for t in [
            "But it never turned off. Turned on, I mean.",
            "Lights are still off, man. What are you doing?",
            "The light didn't turn on.",
            "You did not turn on the light, bro",
            "It's still not on.",
            "Still off.",
            "It hasn't come on yet.",
        ] {
            assert_eq!(not_done(t).map(|p| p.steps), Some(vec![(0, true), (40, false)]), "{}", t);
        }
        for t in [
            "The light is still on.",
            "Why is the light still off?",
            "Is it still off?",
            "Don't turn on the light.",
            "Please do not turn on the light",
            "The fan is still off.",
            "The light didn't turn on when I opened the door.",
            "I did not ask you to turn on the light",
            "It never gets old, being on top of things",
            "Turn off the light.",
        ] {
            assert!(not_done(t).is_none(), "{}", t);
        }
        // it went off: more of it, and "still on" is about the end
        last().as_mut().unwrap().over = Some((false, Instant::now()));
        assert_eq!(on_for(40, false).unwrap().steps, vec![(0, true), (40, false)]);
        assert_eq!(not_done("The light is still on.").map(|p| p.steps), Some(vec![(0, false)]));

        for (asked, said) in [
            ("Give me another 40 seconds.", "Tube light's back on, another 40 seconds on the clock, brother."),
            ("But it never turned off. Turned on, I mean.", "My bad, you're right. It's on now, 40 seconds from this moment."),
        ] {
            assert!(says_it_is_switched(asked, said), "{}", said);
        }
        for (asked, said) in [
            ("Is it on?", "Yes, it's on now."),
            ("Thanks.", "Sorry, it's not on, lad."),
            ("Thanks.", "Do you want it back on?"),
            ("Play something.", "Based on what you like, it's on you to choose."),
            ("What a day.", "It's on the house, lad."),
        ] {
            assert!(!says_it_is_switched(asked, said), "{}", said);
        }
        *last() = None;
        assert!(!says_it_is_switched("Give me another 40 seconds.", "Tube light's back on."));
    }

    #[test]
    fn a_waiting_switch_gets_longer() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (id, _) = begin_plan(TUBE);
        assert_eq!(wait_longer(30).as_deref(), Some("30 seconds more, lad, for the tube light."));
        end_plan(TUBE, id);
        assert!(waiting_since().is_none() && wait_longer(30).is_none());
        let (id, _) = begin_plan(TUBE);
        let start = Instant::now();
        let step = std::thread::spawn(move || wait_for_step(TUBE, id, start + Duration::from_millis(700), false));
        std::thread::sleep(Duration::from_millis(350));
        let said = wait_longer(1).unwrap();
        assert!(said.starts_with("1 second more, lad. The tube light goes off in 1 second"), "{}", said);
        step.join().unwrap();
        let took = start.elapsed().as_millis();
        assert!((1690..2200).contains(&took), "{} ms", took);
        end_plan(TUBE, id);
    }

    #[test]
    fn a_whole_switch_command_needs_no_long_pause() {
        for t in ["Turn on the tube light.", "Turn on the lights.", "Hey, switch the light off please", "Lights off.", "of the tube line."] {
            assert!(switches_now(t), "{}", t);
        }
        for t in [
            "Turn off the light and",
            "Turn off the light and turn it on after 10 seconds.",
            "Turn the tube light off and turn it back on after",
            "Turn on the tube light after five minutes",
            "Turn on the tube light after",
            "Turn on the tube light,",
            "Turn it off.",
            "Is the tube light on?",
            "Turn on the",
            "How is the weather today?",
        ] {
            assert!(!switches_now(t), "{}", t);
        }
    }

    #[test]
    fn copes_with_what_speech_to_text_adds() {
        // 9 Dec, 7:59 PM, as speech-to-text wrote it
        assert_eq!(
            plan("um turn off the tube light and turn it on at after 10 minutes"),
            Some(vec![(0, false), (600, true)])
        );
        assert_eq!(plan("Turn off the, uh, tube light."), Some(vec![(0, false)]));
        assert_eq!(plan("turn off the uh tube light"), Some(vec![(0, false)]));
        assert_eq!(plan("turn the tube light off for like ten minutes"), Some(vec![(0, false), (600, true)]));
        assert_eq!(plan("turn on the tube light after about a minute"), Some(vec![(60, true)]));
        assert_eq!(plan("turn on the tube light for a couple of minutes"), Some(vec![(0, true), (120, false)]));
        assert_eq!(plan("turn the light back on in 10 minutes or so"), Some(vec![(600, true)]));
        assert_eq!(plan("turn on the tube light after 10 minutes from now"), Some(vec![(600, true)]));
        // a comma still parts the steps
        assert_eq!(
            plan("Turn on the tube light, wait 5 seconds, then turn it off."),
            Some(vec![(0, true), (5, false)])
        );
    }

    #[test]
    fn asks_how_long_when_the_time_is_cut_off() {
        // 9 Dec, 8 PM, as speech-to-text wrote it: the words stopped at "after"
        assert_eq!(
            unfinished("Turn the tube light off and turn it back on after", None),
            Some((vec![(0, false)], true))
        );
        assert_eq!(unfinished("turn the tube light on for", None), Some((vec![(0, true)], false)));
        assert_eq!(unfinished("Turn off the tube light in...", None), Some((vec![], false)));
        assert_eq!(unfinished("turn it back on after", Some(&VOICE_DEVICES[0])), Some((vec![], true)));
        assert!(detect_device_plan("turn it back on after", None).is_none());
        // only at the end, and only after steps that happen right away
        for s in [
            "turn on the tube light after. Open Spotify",
            "turn the tube light on after 5 seconds and off after",
            "turn on the tube light and after",
            "after",
        ] {
            assert!(detect_device_plan(s, None).is_none(), "{s}");
        }
    }

    #[test]
    fn hears_how_long() {
        for (s, secs) in [
            ("10 minutes", 600),
            ("After 10 minutes.", 600),
            ("in five seconds, lad", 5),
            ("Ten minutes from now.", 600),
            ("About a minute.", 60),
            ("Uh, make it 2 minutes, please.", 120),
            ("half an hour", 1800),
            ("wait 30 seconds", 30),
        ] {
            assert_eq!(spoken_wait(s), Some(secs), "{s}");
        }
        for s in ["10", "turn it on in 10 minutes", "", "13 hours", "What time is it?", "never mind", "0 seconds"] {
            assert_eq!(spoken_wait(s), None, "{s}");
        }
        for s in ["Never mind.", "no", "Cancel that, lad.", "forget it"] {
            assert!(declines(s), "{s}");
        }
        for s in ["No, 10 minutes.", "10 minutes", "turn it on", ""] {
            assert!(!declines(s), "{s}");
        }
    }

    #[test]
    fn catches_the_chat_model_claiming_a_switch() {
        // 9 Dec, 8 PM: nothing had been switched
        assert!(claims_a_switch("turn it back on after", "Done, tube light's back on."));
        assert!(claims_a_switch(
            "Can you turn the lights on and the fan off?",
            "Sure, the lights are on and the fan is off."
        ));
        for (asked, said) in [
            ("Is the tube light on?", "Yes, the tube light's on."),
            ("So did you turn off the light?", "Yes, I turned the tube light off a minute ago."),
            ("Turn on the fan.", "Done, the fan's on."),
            ("Turn the lights on after a while", "Sorry, lad, I couldn't turn the tube light on."),
            ("Tell me a joke", "Why did the light turn off? It was tired."),
        ] {
            assert!(!claims_a_switch(asked, said), "{asked} -> {said}");
        }
    }

    #[test]
    fn turns_the_tube_light_on_however_it_is_asked() {
        for s in [
            // 9 Dec, as speech-to-text wrote them
            "turn on the tube light.",
            "Turn on the tube light.",
            // what the user says to it
            "please turn the tube light switch on",
            "please turn the tube light on",
            "Can you please turn the tube light on?",
            "Uh, can you turn on the tube light?",
            "Turn the tubelight on.",
            "Switch on the tube light, lad.",
            "switch the tube lights on please",
            "Turn on the Tubelight Switch 1.",
            "turn on tube light switch one",
            "Okay, turn the tube light back on.",
            "I said turn on the tube light!",
            "Come on, turn the tube light on.",
            "Turn the tube light switch on. Come on, son.",
            "Turn on the tube light. Turn on the tube light.",
            "tube light on",
            "Turn the light on.",
            "Lights on, please.",
            "turn on the lights in my room",
            "Put the tube light on for me.",
            "Turn on the tube-light now.",
        ] {
            assert_eq!(plan(s), Some(vec![(0, true)]), "{s}");
        }
    }

    #[test]
    fn turns_it_off_too() {
        for s in [
            // 9 Dec, as speech-to-text wrote them
            "Turn the tube light switch off.",
            "Uh, can you turn the tube light off?",
            "Can you turn off the tube light?",
            "switch off the tube light",
            "Turn off all the lights.",
            "Shut off the light.",
            "Lights off.",
            "turn the tube light back off, mate",
        ] {
            assert_eq!(plan(s), Some(vec![(0, false)]), "{s}");
        }
    }

    #[test]
    fn timed_steps_however_they_are_asked() {
        let on_then_off_5s = vec![(0, true), (5, false)];
        for s in [
            // 9 Dec, as speech-to-text wrote it
            "turn the tube light on and then after 5 seconds turn it off",
            "Turn on the tube light and turn it off after 5 seconds.",
            "turn on the tube light then turn it off in 5 seconds",
            "Turn on the tube light, wait 5 seconds, then turn it off.",
            "Turn the tube light on for five seconds.",
            "turn the tube light on and off after 5 seconds",
            "Turn on the tube light. After 5 seconds, turn it off.",
            "turn on the tube light and 5 seconds later turn it off",
            "Turn on the tube light for 5 seconds, then turn it off.",
        ] {
            assert_eq!(plan(s), Some(on_then_off_5s.clone()), "{s}");
        }
        assert_eq!(plan("turn off the tube light in 10 minutes"), Some(vec![(600, false)]));
        assert_eq!(plan("In ten minutes, turn off the light."), Some(vec![(600, false)]));
        assert_eq!(plan("after 30 seconds turn on the tube light please"), Some(vec![(30, true)]));
        assert_eq!(plan("Turn on the tube light in 10 minutes."), Some(vec![(600, true)]));
        assert_eq!(plan("turn the light off for half an hour"), Some(vec![(0, false), (1800, true)]));
        assert_eq!(plan("Switch off the tube light 2 minutes and 30 seconds from now"), Some(vec![(150, false)]));
        assert_eq!(
            plan("turn on the tube light and turn it off after 1 hour 30 minutes"),
            Some(vec![(0, true), (5400, false)])
        );
        assert_eq!(plan("turn off the lights in twenty five seconds"), Some(vec![(25, false)]));
        assert_eq!(
            plan("turn the tube light on, then after five seconds off, then after five seconds on"),
            Some(vec![(0, true), (5, false), (5, true)])
        );
    }

    #[test]
    fn it_means_the_light_switched_just_before() {
        let tube = Some(&VOICE_DEVICES[0]);
        let steps = |s: &str, it| detect_device_plan(s, it).map(|p| p.steps);
        assert_eq!(steps("turn it off after 5 seconds", tube), Some(vec![(5, false)]));
        assert_eq!(steps("Turn it off.", tube), Some(vec![(0, false)]));
        assert_eq!(steps("turn it back on in a minute", tube), Some(vec![(60, true)]));
        assert_eq!(steps("turn it off after 5 seconds", None), None);
        assert_eq!(steps("Turn it off.", None), None);
    }

    #[test]
    fn leaves_everything_else_to_the_chat_model_or_the_timer() {
        for s in [
            "Is the tube light on?",
            "Why did you turn off the tube light?",
            "Did you turn on the tube light?",
            "Don't turn on the tube light.",
            "Can you not turn off the tube light",
            "Turn it back on",
            // two devices are two orders: basics.rs
            "Turn on the tube light and the fan.",
            "Turn on the tube light and off the fan",
            "Turn on the night light.",
            "Turn on the flashlight",
            "Turn off the tube light at 11 pm",
            "Turn on the light in the kitchen.",
            "Turn on the light on my phone",
            "Turn on the light, it's dark.",
            "Turn on the tube light. No wait, turn it off.",
            "Turn on the tube light. Turn it off.",
            "Turn on the tube light. Turn off the tube light.",
            "turn the tube light on and off",
            "Turn on the tube light. Do you want to go back? Yes.",
            "turn on the tube light and wait 5 seconds",
            "turn on the tube light after a few seconds",
            "turn off the tube light in 13 hours",
            "turn on the tube light and turn off the fan after 5 seconds",
            "remind me to turn off the tube light in 10 minutes",
            "Set a timer for 5 minutes.",
            "Shut on the light",
            "Turn on the fan club.",
            "Turn on the fan heater.",
            "Turn the volume up.",
            "Turn on advanced mode.",
            "turn on",
            "tube light",
            "The light is on.",
            "",
        ] {
            assert_eq!(plan(s), None, "{s}");
        }
    }

    #[test]
    fn keep_and_real_quick() {
        // 22 Dec, 7:44 PM: this went to the chat model and took 2.7 seconds
        assert_eq!(plan("Turn on that tube light real quick."), Some(vec![(0, true)]));
        assert_eq!(plan("Quick, turn on the light"), Some(vec![(0, true)]));
        for s in ["Keep the light on.", "Please keep the tube light on, lad.", "Leave the lights on"] {
            assert_eq!(plan(s), Some(vec![(0, true)]), "{s}");
        }
        assert_eq!(plan("keep the light on for 5 minutes"), Some(vec![(0, true), (300, false)]));
        assert_eq!(plan("leave the light off"), Some(vec![(0, false)]));
        assert_eq!(detect_device_plan("leave it on", Some(&VOICE_DEVICES[0])).map(|p| p.steps), Some(vec![(0, true)]));
        for s in [
            "Leave it on",
            "Keep the light",
            "Leave the light alone",
            "Don't keep the light on",
            "Keep an eye on the light",
            "Leave the light on in the kitchen",
            "Keep the light on until I sleep",
        ] {
            assert_eq!(plan(s), None, "{s}");
        }
    }

    #[test]
    fn the_first_wait_begins_when_the_answer_has_been_spoken() {
        // Mimir talks from 0.2 to 0.7 seconds after the request
        let asked = Instant::now();
        let from = once_it_is_said(asked, Duration::from_secs(30), || (200..700).contains(&asked.elapsed().as_millis()));
        let after = (from - asked).as_millis();
        assert!((690..900).contains(&after), "{after} ms");
        // nothing is spoken: the time runs from the request, and a short one is not held up
        let asked = Instant::now();
        assert_eq!(once_it_is_said(asked, Duration::from_millis(300), || false), asked);
        assert!(asked.elapsed() < Duration::from_millis(360), "{:?}", asked.elapsed());
    }

    #[test]
    fn says_what_will_happen() {
        assert_eq!(
            describe("tube light", Some(true), &[(5, false)]),
            "Tube light's on, and after 5 seconds it'll be off, as you asked, lad."
        );
        assert_eq!(describe("tube light", None, &[(600, false)]), "Right, lad, in 10 minutes the tube light goes off.");
        assert_eq!(
            describe("tube light", Some(true), &[(5, false), (5, true)]),
            "Tube light's on, and after 5 seconds it'll be off, then 5 seconds after that it'll be on, as you asked, lad."
        );
    }

    /// A fake Home Assistant on 127.0.0.1 that reports `state` for every entity and accepts every
    /// service call. Returns its URL and, once nothing has called it for `quiet_ms`, the requests it saw.
    fn fake_ha(state: &'static str, quiet_ms: u64) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut quiet_since = Instant::now();
            while quiet_since.elapsed() < Duration::from_millis(quiet_ms) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let len = text[..head_end]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let request_line = text.lines().next().unwrap_or("").to_string();
                let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let reply = if request_line.starts_with("GET ") {
                    format!("{{\"entity_id\":\"x\",\"state\":\"{}\"}}", state)
                } else {
                    "[]".to_string()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.len(),
                    reply
                );
                seen.push(format!("{} {}", request_line, body).trim().to_string());
                quiet_since = Instant::now();
            }
            seen
        });
        (url, handle)
    }

    /// Service calls among the requests the fake Home Assistant saw: "turn_on switch.x".
    fn calls(seen: &[String]) -> Vec<String> {
        seen.iter()
            .filter_map(|r| {
                let path = r.strip_prefix("POST /api/services/")?;
                let service = path.split(' ').next()?.split('/').nth(1)?;
                let entity = r.split("\"entity_id\":\"").nth(1)?.split('"').next()?;
                Some(format!("{} {}", service, entity))
            })
            .collect()
    }

    // Each test that runs a plan uses a device of its own: a plan replaces the plans for its device.
    static LAMP_OFFLINE: VoiceDevice = VoiceDevice { entity_id: "switch.test_offline", name: "test lamp", aliases: &[] };
    static LAMP_DOWN: VoiceDevice = VoiceDevice { entity_id: "switch.test_down", name: "test lamp", aliases: &[] };
    static LAMP_REPLACED: VoiceDevice = VoiceDevice { entity_id: "switch.test_replaced", name: "test lamp", aliases: &[] };
    static LAMP_SPOKEN: VoiceDevice = VoiceDevice { entity_id: "switch.test_spoken", name: "test lamp", aliases: &[] };

    #[test]
    fn mimir_switches_the_tube_light_now_and_later_without_a_timer() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("off", 3000);
        let ha = HaClient::new(url, "test-token".into());
        let mut brain = crate::brain::MimirBrain::new("INVALID_CLOUD_KEY".into(), ha);

        let reply = brain.ask("Please turn the tube light switch on.").expect("ask failed");
        assert_eq!(brain.last_backend, "local-ha");
        assert!(reply.to_ascii_lowercase().contains("tube light's on"), "{reply}");

        let reply = brain.ask("Turn the tube light off and then after 1 second turn it on.").expect("ask failed");
        assert_eq!(brain.last_backend, "local-ha");
        assert_eq!(reply, "Tube light's off, and after 1 second it'll be on, as you asked, lad.");
        assert!(brain.timer_mgr.lock().unwrap().list_timers().is_empty(), "no timer");

        // "it" right after: the tube light
        let reply = brain.ask("Turn it off in 1 second.").expect("ask failed");
        assert_eq!(reply, "Right, lad, in 1 second the tube light goes off. That cancels the timed one from before.");
        std::thread::sleep(Duration::from_millis(1500)); // that "off in 1 second" happens first

        // 9 Dec, 8 PM: the words stopped at "after", so Mimir asks how long and takes the answer
        let reply = brain.ask("Turn the tube light off and turn it back on after").expect("ask failed");
        assert_eq!(brain.last_backend, "local-ha");
        assert_eq!(reply, "Tube light's off. After how long should I turn it back on, lad?");
        assert!(brain.pending_when_followup, "listen for the answer");
        let reply = brain.ask("1 second.").expect("ask failed");
        assert_eq!(reply, "Right, lad, in 1 second the tube light goes on.");
        assert!(!brain.pending_when_followup);

        let seen = server.join().unwrap();
        assert_eq!(
            calls(&seen),
            vec![
                LET_GO.to_string(),
                format!("turn_on {TUBE}"),
                format!("turn_off {TUBE}"),
                LET_GO.to_string(), // "turn it off in 1 second": on until then
                format!("turn_off {TUBE}"),
                format!("turn_off {TUBE}"),
                LET_GO.to_string(),
                format!("turn_on {TUBE}"),
            ],
            "the 'on after 1 second' was replaced by the newer request: {seen:?}"
        );
        assert!(brain.timer_mgr.lock().unwrap().list_timers().is_empty(), "never a timer");
    }

    #[test]
    fn what_the_small_pill_says() {
        assert_eq!(over_text(180, "tube light", false, true), "3 minutes over");
        assert_eq!(over_text(60, "tube light", false, true), "1 minute over");
        assert_eq!(over_text(30, "tube light", true, true), "30 seconds over");
        assert_eq!(over_text(180, "tube light", false, false), "3 minutes over, but the tube light didn't go off");
    }

    /// 24 Dec, 6:17 PM: "Try turning off the light now." went to the chat model, which said that it cannot perform actions.
    #[test]
    fn an_order_in_other_words_switches_the_light() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("on", 1500);
        let mut brain = crate::brain::MimirBrain::new("INVALID_CLOUD_KEY".into(), HaClient::new(url, "test-token".into()));
        brain.private_mode = true; // nothing goes out
        for said in ["Try turning off the light now.", "Would you mind switching the tube light off?"] {
            let reply = brain.ask(said).expect("ask failed");
            assert_eq!(brain.last_backend, "local-ha", "{said} -> {reply}");
        }
        let seen = server.join().unwrap();
        let did = calls(&seen).into_iter().filter(|c| c != LET_GO).collect::<Vec<_>>();
        assert_eq!(did, vec![format!("turn_off {TUBE}"); 2], "{seen:?}");
    }

    /// 23 Dec, 7:52 PM: the light had just gone off, "Give me another 40 seconds" was only answered with "it's back on",
    /// and "it never turned on" with an apology.
    #[test]
    fn more_light_right_after_it_went_off() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("off", 2600);
        let mut brain = crate::brain::MimirBrain::new("INVALID_CLOUD_KEY".into(), HaClient::new(url, "test-token".into()));
        brain.ask("Turn on the tube light for 1 second.").expect("ask failed");
        std::thread::sleep(Duration::from_millis(1500));
        let reply = brain.ask("Give me another 1 second.").expect("ask failed");
        assert_eq!((brain.last_backend.as_str(), reply.as_str()), ("local-ha", "Tube light's on, and after 1 second it'll be off, as you asked, lad."));
        // it did not come on, whatever Home Assistant said
        let reply = brain.ask("Lights are still off, man. What are you doing?").expect("ask failed");
        assert_eq!(brain.last_backend, "local-ha", "{reply}");
        assert!(reply.contains("Once more, then. Tube light's on"), "{reply}");
        let seen = server.join().unwrap();
        let did = calls(&seen).into_iter().filter(|c| c != LET_GO).collect::<Vec<_>>();
        let (on, off) = (format!("turn_on {TUBE}"), format!("turn_off {TUBE}"));
        // on, off a second later; on again; on once more, and off after that second
        assert_eq!(did, vec![on.clone(), off.clone(), on.clone(), on, off], "{seen:?}");
        assert!(brain.timer_mgr.lock().unwrap().list_timers().is_empty(), "never a timer");
    }

    /// 22 Dec, 7:42 PM, "Turn on the lights for about 30 seconds": the user heard "after 30 seconds it'll be off" and
    /// had 23 left, since the time ran while Mimir was still talking.
    #[test]
    fn the_time_runs_from_the_end_of_the_answer() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("off", 2000);
        let ha = HaClient::new(url, "test-token".into());
        let asked = Instant::now();
        run_device_plan(&ha, DevicePlan { device: &LAMP_SPOKEN, steps: vec![(0, true), (1, false)], then: None });
        let speaking = crate::audio::SpeakingGuard::start();
        std::thread::sleep(Duration::from_millis(700));
        drop(speaking);
        let seen = server.join().unwrap();
        assert_eq!(calls(&seen), vec!["turn_on switch.test_spoken", "turn_off switch.test_spoken"], "{seen:?}");
        // off 0.7 + 1 seconds after the request; the stand-in stops 2 seconds after the last call
        let took = asked.elapsed().as_millis();
        assert!((3680..4300).contains(&took), "{took} ms");
    }

    /// "Turn on the light for 30 seconds", then Page Down or the chat model switches it: the light stays as it is then.
    #[test]
    fn a_newer_command_by_another_way_drops_the_waiting_step() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("on", 1800);
        let ha = HaClient::new(url, "test-token".into());
        for newer in [TUBE, TUBELIGHT_CLOUD_ENTITY] {
            run_device_plan(&ha, DevicePlan { device: &VOICE_DEVICES[0], steps: vec![(0, true), (1, false)], then: None });
            call_service_with_fallback(&ha, "switch", "turn_on", newer, None);
        }
        let seen = server.join().unwrap();
        assert!(!calls(&seen).iter().any(|c| c.starts_with("turn_off")), "{seen:?}");
        assert_eq!(calls(&seen).len(), 8, "four times on, each time taken from the door: {seen:?}");
    }

    #[test]
    fn an_offline_switch_is_reported_not_claimed() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("unavailable", 1500);
        let ha = HaClient::new(url, "test-token".into());
        let (reply, done) =
            run_device_plan(&ha, DevicePlan { device: &LAMP_OFFLINE, steps: vec![(0, false), (1, true)], then: None });
        assert!(reply.contains("offline"), "{reply}");
        assert!(!done);
        let seen = server.join().unwrap();
        assert!(calls(&seen).is_empty(), "no service call for an offline switch, and nothing later: {seen:?}");
    }

    #[test]
    fn home_assistant_down_is_not_claimed_either() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        // nothing listens on this port
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let ha = HaClient::new(format!("http://127.0.0.1:{}", port), "test-token".into());
        let (reply, done) = run_device_plan(&ha, DevicePlan { device: &LAMP_DOWN, steps: vec![(0, true)], then: Some(false) });
        // 9 Dec, 7:50 PM: Home Assistant was still starting
        assert_eq!(
            reply,
            "I can't reach Home Assistant right now, lad, so I couldn't turn the test lamp on. The server may be off or still starting."
        );
        assert!(!done, "no question about later when the first step failed");
    }

    #[test]
    fn a_newer_request_drops_the_waiting_step() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (url, server) = fake_ha("off", 2500);
        let ha = HaClient::new(url, "test-token".into());
        let (first, _) =
            run_device_plan(&ha, DevicePlan { device: &LAMP_REPLACED, steps: vec![(0, true), (1, false)], then: None });
        assert_eq!(first, "Test lamp's on, and after 1 second it'll be off, as you asked, lad.");
        let (second, _) = run_device_plan(&ha, DevicePlan { device: &LAMP_REPLACED, steps: vec![(0, true)], then: None });
        assert!(second.ends_with(" That cancels the timed one from before."), "{second}");
        let seen = server.join().unwrap();
        assert_eq!(calls(&seen), vec!["turn_on switch.test_replaced", "turn_on switch.test_replaced"], "{seen:?}");
    }

    #[test]
    fn handles_misheard_tubelight_phrase() {
        let plan = detect_device_plan("turn tubular tops", None).expect("should match tubelight off");
        assert_eq!(plan.device.entity_id, TUBE);
        assert_eq!(plan.steps, vec![(0, false)]);
    }

    #[test]
    fn local_tubelight_falls_back_to_cloud_when_unavailable() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let len = text[..head_end]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                let first = req.lines().next().unwrap_or("").to_string();
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                seen.push(format!("{first} {body}").trim().to_string());
                let reply = if first.starts_with(&format!("GET /api/states/{}", TUBELIGHT_LOCAL_ENTITY)) {
                    format!("{{\"entity_id\":\"{}\",\"state\":\"unavailable\"}}", TUBELIGHT_LOCAL_ENTITY)
                } else if first.starts_with(&format!("GET /api/states/{}", TUBELIGHT_CLOUD_ENTITY)) {
                    format!("{{\"entity_id\":\"{}\",\"state\":\"off\"}}", TUBELIGHT_CLOUD_ENTITY)
                } else {
                    "[]".to_string()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.len(),
                    reply
                );
            }
            seen
        });

        let ha = HaClient::new(url, "test-token".into());
        let (reply, done) =
            run_device_plan(&ha, DevicePlan { device: &VOICE_DEVICES[0], steps: vec![(0, true)], then: None });
        assert!(done, "{reply}");
        let seen = handle.join().unwrap();
        assert_eq!(calls(&seen), vec![LET_GO.to_string(), format!("turn_on {}", TUBELIGHT_CLOUD_ENTITY)], "{seen:?}");
    }

    /// With the real door rule in the real Home Assistant: the tube light is made the door's, with its off timer
    /// running, then Mimir is asked for it. It must still be on when that timer would have switched it off. Nothing is
    /// to be seen while it passes; it only runs when the light is on already.
    /// `cargo test live_light_taken_from_the_door -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_light_taken_from_the_door() {
        const MARK: &str = "input_boolean.light_turned_on_by_door";
        const TIMER: &str = "timer.door_light_off_timer";
        let env = std::fs::read_to_string(crate::personal::base().join(".env")).unwrap_or_default();
        let get = |k: &str| {
            env.lines()
                .map(|l| l.trim_start_matches('\u{feff}').trim())
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.trim_start().strip_prefix('=')))
                .map(|v| v.trim().trim_matches(['"', '\'']).to_string())
                .unwrap_or_default()
        };
        let ha = HaClient::new(get("HA_URL"), get("HA_TOKEN"));
        let state = |e: &str| ha.get_state(e).unwrap_or_default();
        assert_eq!((state(TUBE).as_str(), state(MARK).as_str(), state(TIMER).as_str()), ("on", "off", "idle"), "not now");
        ha.call_service("input_boolean", "turn_on", MARK, None);
        ha.call_service("timer", "start", TIMER, None);
        std::thread::sleep(Duration::from_secs(4));
        println!("before: light {}, the door's {}, timer {}", state(TUBE), state(MARK), state(TIMER));
        assert_eq!((state(MARK).as_str(), state(TIMER).as_str()), ("on", "active"));
        let mut brain = crate::brain::MimirBrain::new("INVALID_CLOUD_KEY".into(), ha.clone());
        println!("Mimir: {}", brain.ask("Keep the light on.").expect("ask failed"));
        std::thread::sleep(Duration::from_millis(700));
        println!("after: light {}, the door's {}, timer {}", state(TUBE), state(MARK), state(TIMER));
        let let_go = (state(MARK), state(TIMER));
        std::thread::sleep(Duration::from_secs(20));
        let still_on = state(TUBE);
        println!("20 seconds later: light {}", still_on);
        if still_on != "on" {
            ha.call_service("switch", "turn_on", TUBE, None);
        }
        assert_eq!((let_go.0.as_str(), let_go.1.as_str(), still_on.as_str()), ("off", "idle", "on"));
    }

    /// Reads the real tube light's state from the real Home Assistant (no switching).
    /// `cargo test live_tube_light_state -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_tube_light_state() {
        let env = std::fs::read_to_string(crate::personal::base().join(".env")).unwrap_or_default();
        let get = |k: &str| {
            env.lines()
                .map(|l| l.trim_start_matches('\u{feff}').trim())
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.trim_start().strip_prefix('=')))
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        };
        let ha = HaClient::new(get("HA_URL"), get("HA_TOKEN"));
        let state = ha.get_state(TUBE).expect("Home Assistant did not answer");
        println!("{} is {}", TUBE, state);
        assert!(matches!(state.as_str(), "on" | "off" | "unavailable" | "unknown"), "{state}");
    }
}
