//! Lights and switches by name, straight to Home Assistant: "turn the tube light on",
//! "please turn the tube light switch off", "lights off", and timed ones: "turn the tube light on and
//! then after 5 seconds turn it off", "turn off the light in 10 minutes", "turn it on for 5 seconds".
//! When the time is cut off ("turn the tube light off and turn it back on after"), Mimir does the first
//! part and asks how long.
//!
//! These never go to the chat model, which answers from a snapshot of the house that can be seconds
//! old: on 9 Dec it said "it's on already" right after switching the tube light off, without switching
//! anything. Timed ones never become a timer that rings and asks to be dismissed: the later steps run
//! quietly in the background. Anything that is not plainly such a command ("is the light on?",
//! "turn on the light and the fan") still goes to the chat model and its Home Assistant tool.

use crate::ha::HaClient;
use crate::timer::format_duration_friendly;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

pub const VOICE_DEVICES: &[VoiceDevice] = &[VoiceDevice {
    entity_id: TUBELIGHT_LOCAL_ENTITY,
    name: "tube light",
    aliases: &[
        "tubelight", "tubelight switch", "tubelight switch 1", "tubelight switch one", "light", "lights",
        "light switch", "room light", "room lights", "bedroom light", "bedroom lights", "main light",
        "ceiling light",
    ],
}];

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
    "would you please", "will you please", "can you", "could you", "would you", "will you", "go ahead and",
    "i said", "i told you to", "i asked you to", "i want you to", "i need you to", "i would like you to",
    "id like you to", "come on", "lad", "mate", "bro", "brother", "buddy", "dude", "man", "son", "maybe",
    "quickly", "quick",
];

/// Said after it: "... on, please", "... off for me, lad", "... on again".
const TRAILING: &[&str] = &[
    "please", "for me", "now", "right now", "again", "quickly", "already", "too", "as well", "lad", "mate",
    "bro", "brother", "buddy", "dude", "man", "son", "mimir", "thanks", "thank you", "will you", "would you",
    "could you", "can you", "ok", "okay", "in my room", "in the room", "in here", "or so",
];

/// Words between the steps of one request: "turn it on and then after 5 seconds turn it off".
const JOINERS: &[&str] = &["and then", "and after that", "after that", "and afterwards", "afterwards", "then", "and"];

const VERBS: &[&str] = &["turn", "switch", "put", "power", "flip", "flick", "shut"];
const DETERMINERS: &[&str] = &["the", "my", "that", "this", "our", "all"];
/// "after 5 seconds", "in 10 minutes", "within a minute"
const DELAY_WORDS: &[&str] = &["after", "in", "within"];
/// Sounds that carry nothing, dropped wherever they are: "turn off the uh tube light".
const HESITATIONS: &[&str] = &["uh", "uhh", "uhm", "um", "umm", "er", "erm", "hmm", "ah", "eh"];
/// Said before a time without changing it: "after about 10 minutes", "in like five seconds".
const HEDGES: &[&str] = &["about", "around", "roughly", "approximately", "like", "just", "maybe", "exactly"];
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
    let cleaned = crate::speech::fix_misheard_names(text);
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
    let last = t.trim_end_matches(|c: char| !c.is_alphanumeric()).rsplit(' ').next().unwrap_or("").to_lowercase();
    const GOES_ON: &[&str] = &["and", "then", "after", "for", "in", "at", "but", "or", "when", "if", "until", "till", "the", "a"];
    if t.ends_with(['\u{2026}', ',', '-']) || t.ends_with("...") || GOES_ON.contains(&last.as_str()) {
        return false;
    }
    detect_device_plan(t, None)
        .or_else(|| crate::speech::heard_light_command(t).and_then(|meant| detect_device_plan(meant, None)))
        .is_some_and(|p| p.then.is_none() && matches!(p.steps.as_slice(), [(0, _)]))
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
    for chunk in text.split(['.', ',', '?', '!', ';', ':']) {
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
    let names_a_light = VOICE_DEVICES.iter().any(|d| d.aliases.iter().any(|a| has(a)));
    let negated = ["not", "didnt", "couldnt", "cant", "cannot", "wont", "unable", "failed", "sorry", "dont", "isnt"]
        .iter()
        .any(|w| has(w));
    names_a_light && (has("on") || has("off")) && !negated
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
    if later.is_empty() {
        end_plan(dev.entity_id, id);
    } else {
        run_later(ha.clone(), dev, id, later.to_vec());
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

/// Call a Home Assistant service on `entity_id`, falling back to its backup entity when offline.
pub fn call_service_with_fallback(
    ha: &HaClient,
    domain: &str,
    service: &str,
    entity_id: &str,
    data: Option<&serde_json::Value>,
) -> (String, serde_json::Value) {
    match switch_with_fallback_inner(ha, domain, service, entity_id, data) {
        (Ok((used, _)), res) => (used, res),
        (Err(_), res) => (entity_id.to_string(), res),
    }
}

/// Switch `dev` right away. Err is what to tell the user when that did not happen.
fn switch_now(ha: &HaClient, dev: &VoiceDevice, on: bool) -> Result<(), String> {
    let (service, word) = if on { ("turn_on", "on") } else { ("turn_off", "off") };
    let domain = dev.entity_id.split('.').next().unwrap_or("switch");
    match switch_with_fallback_inner(ha, domain, service, dev.entity_id, None).0 {
        Ok(_) => Ok(()),
        Err(SwitchFailure::Offline) => Err(format!(
            "The {}'s switch is offline right now, lad, so I can't turn it {}. It has no power or no Wi-Fi.",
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

/// The steps after the first, in a background thread: no timer, no alarm, nothing said, only a line
/// in mimir.log. A newer plan for the same device stops whatever is still waiting here.
fn run_later(ha: HaClient, dev: &'static VoiceDevice, id: u64, steps: Vec<(u64, bool)>) {
    std::thread::spawn(move || {
        for (delay, on) in steps {
            std::thread::sleep(Duration::from_secs(delay));
            if !is_current(dev.entity_id, id) {
                return;
            }
            let msg = match switch_now(&ha, dev, on) {
                Ok(()) => format!("Timed switch: {} {}", dev.name, if on { "on" } else { "off" }),
                Err(why) => format!("Timed switch failed: {}", why),
            };
            match ha.base_dir() {
                Some(dir) => crate::log_line(&dir, &msg),
                None => println!("{}", msg),
            }
        }
        end_plan(dev.entity_id, id);
    });
}

/// Per device: the number of its newest plan, and whether that plan still has steps waiting.
fn plans() -> &'static Mutex<HashMap<&'static str, (u64, bool)>> {
    static PLANS: OnceLock<Mutex<HashMap<&'static str, (u64, bool)>>> = OnceLock::new();
    PLANS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A new plan for `entity`: earlier ones stop. Its number, and whether an earlier one had steps waiting.
fn begin_plan(entity: &'static str) -> (u64, bool) {
    let mut all = plans().lock().unwrap();
    let entry = all.entry(entity).or_insert((0, false));
    let replaced = entry.1;
    *entry = (entry.0 + 1, true);
    (entry.0, replaced)
}

fn is_current(entity: &str, id: u64) -> bool {
    plans().lock().unwrap().get(entity).is_some_and(|e| e.0 == id)
}

fn end_plan(entity: &str, id: u64) {
    if let Some(e) = plans().lock().unwrap().get_mut(entity) {
        if e.0 == id {
            e.1 = false;
        }
    }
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
        let hedge = usize::from(HEDGES.contains(&words[i].as_str()) && read_duration(&words[i + 1..]).is_some());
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

/// A spoken duration at the start of `w`, in seconds, and how many words it took: "5 seconds",
/// "an hour", "half an hour", "1 hour 30 minutes", "2 minutes and 30 seconds", "twenty five seconds".
fn read_duration(w: &[String]) -> Option<(u64, usize)> {
    let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
    if at(0) == "half" && matches!(at(1), "an" | "a") && unit_secs(at(2)) == Some(3600) {
        return Some((1800, 3));
    }
    let mut total = 0;
    let mut used = 0;
    while let Some((n, k)) = read_number(&w[used..]) {
        let Some(unit) = unit_secs(at(used + k)) else { break };
        total += n * unit;
        used += k + 1;
        // "2 minutes and 30 seconds"
        if at(used) == "and" && read_number(&w[used + 1..]).is_some_and(|(_, k2)| unit_secs(at(used + 1 + k2)).is_some()) {
            used += 1;
        }
    }
    (used > 0).then_some((total, used))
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
    if words == ["it"] {
        return Some(Target::It);
    }
    let start = words.iter().take_while(|w| DETERMINERS.contains(w)).count();
    let name = words[start..].join(" ");
    VOICE_DEVICES.iter().find(|d| d.aliases.contains(&name.as_str())).map(Target::Named)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    const TUBE: &str = TUBELIGHT_LOCAL_ENTITY;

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
            "Turn on the fan.",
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

    #[test]
    fn mimir_switches_the_tube_light_now_and_later_without_a_timer() {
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
                format!("turn_on {TUBE}"),
                format!("turn_off {TUBE}"),
                format!("turn_off {TUBE}"),
                format!("turn_off {TUBE}"),
                format!("turn_on {TUBE}"),
            ],
            "the 'on after 1 second' was replaced by the newer request: {seen:?}"
        );
        assert!(brain.timer_mgr.lock().unwrap().list_timers().is_empty(), "never a timer");
    }

    #[test]
    fn an_offline_switch_is_reported_not_claimed() {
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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..3 {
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
        assert_eq!(calls(&seen), vec![format!("turn_on {}", TUBELIGHT_CLOUD_ENTITY)], "{seen:?}");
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
