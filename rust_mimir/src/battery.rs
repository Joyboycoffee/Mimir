//! What Mimir says about the door sensor's battery without being asked at that moment: that it is nearly empty, "remind me
//! when it goes down to 30 percent" (again at its check-ins until it is charged; on 22 Dec the chat model set a one-hour
//! timer for that and said it was done), and "tell me when it reports again" (25 Dec: the chat model promised that, and
//! nothing here watched for it).

use crate::facts::{at_time, unix_of};
use crate::ha::HaClient;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const SENSOR: &str = "sensor.door_node_battery";
pub const USB: &str = "binary_sensor.door_node_on_usb";
pub const REPORT: &str = "sensor.door_node_last_report";
const LOW: &str = "binary_sensor.door_node_battery_low";
pub const NEXT_REPORT: &str = "sensor.door_node_next_report";
const AGAIN_SECS: u64 = 3 * 3600;
/// "Nearly empty" is said once, and once more half a day later. Mimir may have been started again in between.
const LOW_AGAIN_SECS: u64 = 12 * 3600;

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Called once at start-up with the folder mimir.exe runs from.
pub fn init(base: &Path) {
    let _ = PATH.set(base.join("mimir_door_battery.json"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The level to speak up at, in percent
    At(u8),
    /// What it says at its next check-in, or at every one
    Next { each: bool },
    Forget,
}

/// What he asked for. `before`: what was said just before, for "remind me when it gets to 30 percent" after talk about the door.
pub fn parse(text: &str, before: &str) -> Option<Ask> {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase().replace('%', " percent ").split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    let (w, earlier) = (words(text), words(before));
    let any = |w: &[String], list: &[&str]| w.iter().any(|x| list.contains(&x.as_str()));
    let has = |list: &[&str]| any(&w, list);
    const THE_DOOR: &[&str] = &["door", "doors"];
    const BATTERY: &[&str] = &["battery", "batteries"];
    const NODE: &[&str] = &["sensor", "node"];
    let of_the_door = has(THE_DOOR) || any(&earlier, THE_DOOR);
    let named = has(BATTERY) || has(NODE) || (has(&["it"]) && any(&earlier, BATTERY));
    if !(of_the_door && named) || has(&["phone", "mobile", "laptop", "watch", "earbuds", "tablet"]) {
        return None;
    }
    let reminds = has(&["remind", "reminder", "reminders", "reminding", "warn", "notify", "alert", "alerts", "tell", "telling", "updates", "updating"]);
    if reminds && has(&["stop", "cancel", "forget", "remove", "dont"]) && !has(&["when", "percent"]) {
        return Some(Ask::Forget);
    }
    if matches!(w[0].as_str(), "did" | "why" | "what" | "how") {
        return None;
    }
    if let Some(each) = next_report(&w) {
        return Some(Ask::Next { each });
    }
    if !has(BATTERY) || !(reminds || has(&["know"])) || !has(&["when", "if", "once", "whenever", "soon"]) {
        return None;
    }
    let level = w.iter().position(|x| x == "percent").and_then(|i| {
        let tens = |x: &str| {
            ["ten", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"].iter().position(|t| *t == x).map(|p| (p as u8 + 1) * 10)
        };
        let ones = |x: &str| ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine"].iter().position(|t| *t == x).map(|p| p as u8 + 1);
        let last = w.get(i.checked_sub(1)?)?;
        let first = i.checked_sub(2).and_then(|j| w.get(j)).and_then(|x| tens(x));
        last.parse::<u8>().ok().or_else(|| tens(last)).or_else(|| ones(last).map(|o| first.unwrap_or(0) + o)).or_else(|| (last == "fifteen").then_some(15))
    })?;
    (5..=95).contains(&level).then_some(Ask::At(level))
}

/// "Update me whenever it gives you the latest reading", "tell me when it reports again": Some(true) for every time.
fn next_report(w: &[String]) -> Option<bool> {
    const TELL: &[&str] = &["tell", "update", "notify", "inform", "alert", "remind", "ping"];
    const WHEN: &[&str] = &["when", "whenever", "once", "soon", "next", "every", "each"];
    const REPORTS: &[&str] = &[
        "gives", "give", "gets", "sends", "send", "reports", "report", "reading", "readings", "listing", "updates", "checks", "wakes", "online", "awake", "latest",
    ];
    let is = |x: &String, list: &[&str]| list.contains(&x.as_str());
    let at = (0..w.len()).find(|&i| {
        (is(&w[i], TELL) && w.get(i + 1).is_some_and(|x| x == "me")) || (w[i] == "let" && w[i + 1..].starts_with(&["me".to_string(), "know".to_string()]))
    })?;
    let rest = &w[at + 1..];
    // a level is waited for, and "when did it last report" asks for what was
    let other = rest.iter().any(|x| is(x, &["percent", "last", "did", "was", "were", "more"]));
    if other || !rest.iter().any(|x| is(x, WHEN)) || !rest.iter().any(|x| is(x, REPORTS)) {
        return None;
    }
    Some(rest.windows(2).any(|p| is(&p[0], &["every", "each"]) && is(&p[1], &["time", "report", "reading", "one"])))
}

/// What Home Assistant has from the sensor's last report. It sleeps for hours in between.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    percent: String,
    /// "on": under 20 percent and on no charger
    low: String,
    usb: String,
    report: String,
}

impl Reading {
    /// None: Home Assistant does not answer.
    pub fn of(ha: &HaClient) -> Option<Reading> {
        let low = ha.get_state(LOW).ok()?;
        let of = |id: &str| ha.get_state(id).unwrap_or_default();
        Some(Reading { low, percent: of(SENSOR), usb: of(USB), report: of(REPORT) })
    }

    fn level(&self) -> Option<f64> {
        self.percent.trim().parse::<f64>().ok().filter(|p| (0.0..=100.0).contains(p))
    }

    /// Only the board's own USB is seen: a charging module on the cell shows as a rising level, no more.
    fn charging(&self) -> bool {
        self.usb == "on"
    }
}

/// What was asked for, and what was said already (seconds since 1970).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Watch {
    /// The level to speak up at; 0: none
    level: u8,
    /// When that was last said; 0: not since it was charged
    said: u64,
    /// When "nearly empty" was last said; 0: not since it was charged
    low_said: u64,
    /// "Tell me when it reports again": the last report at that time, and its level
    after: String,
    from: Option<u8>,
    each: bool,
    told: u64,
}

fn load_from(p: &Path) -> Option<Watch> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    Some(Watch {
        level: v["level"].as_u64().filter(|l| (1..=99).contains(l)).unwrap_or(0) as u8,
        said: n("said"),
        low_said: n("low_said"),
        after: v["after"].as_str().unwrap_or("").to_string(),
        from: v["from"].as_u64().map(|n| n.min(100) as u8),
        each: v["each"].as_bool().unwrap_or(false),
        told: n("told"),
    })
}

fn store_to(p: &Path, w: &Watch) -> Result<(), String> {
    if *w == Watch::default() {
        return if p.exists() { std::fs::remove_file(p).map_err(|e| e.to_string()) } else { Ok(()) };
    }
    let v = json!({"level": w.level, "said": w.said, "low_said": w.low_said, "after": w.after, "from": w.from, "each": w.each, "told": w.told});
    std::fs::write(p, v.to_string()).map_err(|e| e.to_string())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Keeps what he asked for; the words to answer with.
pub fn handle(ask: Ask, ha: &HaClient) -> String {
    let Some(p) = PATH.get() else { return "I couldn't save that, lad.".into() };
    let next = ha.get_state(NEXT_REPORT).ok().and_then(|s| unix_of(&s));
    handle_in(p, ask, &Reading::of(ha).unwrap_or_default(), next, now())
}

fn handle_in(p: &Path, ask: Ask, r: &Reading, next: Option<i64>, now: u64) -> String {
    let mut w = load_from(p).unwrap_or_default();
    let reply = match ask {
        Ask::Forget => {
            w = Watch { low_said: w.low_said.max(w.said), ..Watch::default() };
            "Okay, lad, no more reminders about the door sensor's battery. I'll still tell you when it's nearly empty.".to_string()
        }
        Ask::Next { each } => {
            if unix_of(&r.report).is_none() {
                return "I can't see the door sensor's reports right now, lad, so I can't promise you that.".into();
            }
            w = Watch { after: r.report.clone(), from: r.level().map(|p| p.round() as u8), each, told: 0, ..w };
            let due = next.filter(|t| *t > now as i64).map_or(String::new(), |t| format!(" The next report should come {}.", at_time(t, now as i64)));
            format!("Okay, lad. I'll tell you {} the door sensor reports.{}", if each { "every time" } else { "as soon as" }, due)
        }
        Ask::At(level) => {
            let low = r.level().is_some_and(|p| p <= f64::from(level));
            w = Watch { level, said: if low { now } else { 0 }, ..w };
            match r.level() {
                Some(p) if low && r.charging() => format!("It's at {} percent, lad, and on the charger. If it comes off too early, I'll tell you.", p.round()),
                Some(p) if low => format!("It's at {} percent already, lad, so charge it. I'll remind you every three hours until you do.", p.round()),
                Some(p) => format!(
                    "Okay, lad. When the door sensor's battery is down to {} percent I'll tell you, and again every three hours until it's charged. It's at {} percent now.",
                    level,
                    p.round()
                ),
                None => format!("Okay, lad. When the door sensor's battery is down to {} percent I'll tell you, and again every three hours until it's charged.", level),
            }
        }
    };
    match store_to(p, &w) {
        Ok(()) => reply,
        Err(e) => format!("I couldn't save that, lad: {}", e),
    }
}

/// What to say about the battery now, if anything.
pub fn due(r: &Reading) -> Option<String> {
    due_in(PATH.get()?, r, now())
}

fn due_in(p: &Path, r: &Reading, now: u64) -> Option<String> {
    let before = load_from(p).unwrap_or_default();
    let mut w = before.clone();
    let say = w.speaks(r, now);
    if w != before {
        let _ = store_to(p, &w);
    }
    say
}

impl Watch {
    /// One thing at most: every sentence here has the level in it.
    fn speaks(&mut self, r: &Reading, now: u64) -> Option<String> {
        let report = unix_of(&r.report);
        let mut say = None;
        // awake in the evening it reports all the time: "every time" is every three hours then
        let waited = !self.after.is_empty() && report.is_some() && r.report != self.after && (!self.each || now >= self.told + AGAIN_SECS - 900);
        if let Some(p) = r.level().filter(|_| waited) {
            let p = p.round() as u8;
            let change = match self.from {
                Some(f) if p > f => format!(", up from {}", f),
                Some(f) if p < f => format!(", down from {}", f),
                Some(_) => ", the same as before".to_string(),
                None => String::new(),
            };
            let charger = if r.charging() { ", and it's on the charger" } else { "" };
            say = Some(format!("The door sensor has reported, lad: {} percent{}{}.", p, change, charger));
            (self.after, self.from, self.told) = if self.each { (r.report.clone(), Some(p), now) } else { Default::default() };
        }
        match r.low.as_str() {
            "on" => {
                let last = self.low_said.max(self.said);
                if last == 0 || now >= last + LOW_AGAIN_SECS {
                    self.low_said = now;
                    let level = r.level().map_or("under 20 percent".to_string(), |p| format!("{} percent", p.round()));
                    say = say.or(Some(format!("Heads up, lad: the door sensor's battery is down to {}. Charge it soon.", level)));
                }
            }
            "off" => self.low_said = 0,
            _ => {} // unavailable: wait for a clear answer
        }
        let Some(p) = r.level().filter(|_| self.level > 0) else { return say };
        if p > f64::from(self.level) {
            // charged: ready for the next time
            if p >= f64::from(self.level) + 5.0 {
                self.said = 0;
            }
        } else if !r.charging() {
            let first = self.said == 0;
            // again at a later check-in; the same report is not told twice
            let news = report.map_or(true, |t| t > self.said as i64);
            if first || (now >= self.said + AGAIN_SECS && news) {
                self.said = now;
                say = say.or(Some(if first {
                    format!("The door sensor's battery is down to {} percent, lad. You asked me to remind you to charge it.", p.round())
                } else {
                    format!("The door sensor still needs charging, lad. It's at {} percent.", p.round())
                }));
            }
        }
        say
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_battery_reminder_is_no_timer() {
        for (t, level) in [
            ("Can you remind me when the door battery goes down to 30% that I need to charge it?", 30),
            ("Remind me to charge the door sensor when its battery is at thirty percent.", 30),
            ("Tell me when the door node's battery drops below 25 percent, and remind me again after every check-in.", 25),
            ("let me know if the door battery gets to forty five percent", 45),
        ] {
            assert_eq!(parse(t, ""), Some(Ask::At(level)), "{t}");
        }
        assert_eq!(parse("Remind me when the battery gets to 30%.", "How much battery does the door sensor have?"), Some(Ask::At(30)));
        assert_eq!(parse("Stop reminding me about the door battery.", ""), Some(Ask::Forget));
        for t in [
            "Remind me when the battery gets to 30%.",
            "Remind me when my phone's battery is at 30%.",
            "What is the door sensor's battery at?",
            "Is the door battery at 30 percent?",
            "Remind me to charge the door sensor in one hour.",
            "How will you remind me when the door battery is at 30 percent?",
            "I don't know how much battery the door node has.",
        ] {
            assert_eq!(parse(t, ""), None, "{t}");
        }
    }

    #[test]
    fn its_next_report_can_be_waited_for() {
        for (t, each) in [
            (
                "Then the door node sensor gives its battery after like every 3 hours. So like after the last check which was yesterday I guess or \
                 today please update me whenever it is it gives you the latest listing of the battery.",
                false,
            ),
            ("Tell me when the door sensor reports again.", false),
            ("Can you let me know once the door node gives a new reading?", false),
            ("Tell me the door sensor's next battery reading.", false),
            ("Let me know as soon as the door node wakes up.", false),
            ("Tell me the door battery every time it reports.", true),
            ("Notify me each time the door sensor sends its battery.", true),
        ] {
            assert_eq!(parse(t, ""), Some(Ask::Next { each }), "{t}");
        }
        assert_eq!(parse("Tell me when it reports again.", "The door sensor was at 9 percent. What's its battery?"), Some(Ask::Next { each: false }));
        for t in [
            "Tell me when the door sensor last reported.",
            "Tell me the latest reading of the door battery.",
            "Do you know the latest percentage of the door node battery?",
            "Tell me when I should charge the door battery.",
            "Tell me if the door sensor is working.",
            "Tell me when the door opens.",
            "Tell me when the next match is.",
            "Tell me the reading of the door battery once more.",
        ] {
            assert_eq!(parse(t, ""), None, "{t}");
        }
    }

    /// 25 Dec 2026, 12:30 PM
    const NOON: u64 = 1_798_182_000;

    fn reading(percent: &str, low: bool, usb: bool, report: &str) -> Reading {
        let state = |on| if on { "on" } else { "off" }.to_string();
        Reading { percent: percent.into(), low: state(low), usb: state(usb), report: report.into() }
    }

    fn file(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mimir_door_battery_{}_{}.json", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn it_is_said_at_the_level_and_every_three_hours() {
        let p = file("level");
        // no time of a report known: by the clock alone
        let at = |pct: &str| reading(pct, false, false, "unknown");
        assert_eq!(due_in(&p, &at("10"), 1_000_000), None, "nobody asked");
        assert!(handle_in(&p, Ask::At(30), &at("47"), None, 1_000_000).contains("47 percent now"));
        assert_eq!(due_in(&p, &at("31"), 1_000_100), None);
        assert!(due_in(&p, &at("30"), 1_000_200).unwrap().contains("down to 30 percent"));
        assert_eq!(due_in(&p, &at("29"), 1_000_500), None, "said a moment ago");
        assert!(due_in(&p, &at("28.4"), 1_000_200 + AGAIN_SECS).unwrap().contains("28 percent"));
        // charged, and down again weeks later
        assert_eq!(due_in(&p, &at("100"), 1_100_000), None);
        assert!(due_in(&p, &at("30"), 2_000_000).unwrap().contains("down to 30"));
        // asked for when it is there already: the answer says so, and the next one is three hours later
        assert!(handle_in(&p, Ask::At(40), &at("35"), None, 3_000_000).contains("35 percent already"));
        assert_eq!(due_in(&p, &at("35"), 3_000_100), None);
        assert!(handle_in(&p, Ask::Forget, &at("35"), None, 3_000_200).contains("no more"));
        assert_eq!(due_in(&p, &at("10"), 4_000_000), None);
        assert_eq!(at("unavailable").level(), None);
        assert!(!p.exists(), "nothing left to remember");
    }

    #[test]
    fn nearly_empty_is_said_once_even_after_a_new_start() {
        let p = file("low");
        let at = |pct: &str, low: bool| reading(pct, low, false, "unknown");
        assert_eq!(due_in(&p, &at("85", false), 1_000_000), None);
        assert!(due_in(&p, &at("18", true), 1_000_300).unwrap().contains("down to 18 percent"));
        // every call reads the file anew, as after a new start
        assert_eq!(due_in(&p, &at("17", true), 1_000_600), None);
        assert_eq!(due_in(&p, &Reading { low: "unavailable".into(), ..Reading::default() }, 1_000_900), None);
        assert_eq!(due_in(&p, &at("16", true), 1_020_000), None);
        assert!(due_in(&p, &at("12", true), 1_000_300 + LOW_AGAIN_SECS).unwrap().contains("12 percent"), "the next morning");
        assert_eq!(due_in(&p, &at("100", false), 1_100_000), None);
        assert!(due_in(&p, &at("19.4", true), 1_100_300).unwrap().contains("19 percent"));
        // told to stop, he does not start again at once
        handle_in(&p, Ask::Forget, &at("19", true), None, 1_100_400);
        assert_eq!(due_in(&p, &at("19", true), 1_100_700), None);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn one_reminder_for_one_report_and_none_on_the_charger() {
        let p = file("report");
        std::fs::write(&p, format!("{{\"level\":30,\"said\":{}}}", NOON - 7200)).unwrap();
        // the file as it was before 25 Dec; the last report is older than what was said
        let old = reading("9", true, false, "2026-12-25T03:29:28+00:00");
        assert_eq!(due_in(&p, &old, NOON), None);
        assert_eq!(due_in(&p, &old, NOON + AGAIN_SECS), None, "the same report");
        // on the charger, whatever the level is
        let charging = reading("12", false, true, "2026-12-25T06:29:28+00:00");
        assert_eq!(due_in(&p, &charging, NOON + AGAIN_SECS), None);
        // taken off too early
        let off = reading("15", true, false, "2026-12-25T09:29:28+00:00");
        assert_eq!(due_in(&p, &off, NOON + 2 * AGAIN_SECS).unwrap(), "The door sensor still needs charging, lad. It's at 15 percent.");
        assert_eq!(due_in(&p, &off, NOON + 2 * AGAIN_SECS + 300), None);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn the_next_report_is_told() {
        let p = file("next");
        let old = reading("9", true, false, "2026-12-25T03:29:28+00:00");
        let new = reading("14", false, true, "2026-12-25T06:29:28+00:00");
        std::fs::write(&p, format!("{{\"level\":30,\"said\":{}}}", NOON - 7200)).unwrap();
        // 11:15 AM, and the next one is due at 11:59
        let asked = NOON - 4500;
        let said = handle_in(&p, Ask::Next { each: false }, &old, unix_of("2026-12-25T06:29:28+00:00"), asked);
        assert_eq!(said, "Okay, lad. I'll tell you as soon as the door sensor reports. The next report should come at 11:59 AM.");
        assert_eq!(due_in(&p, &old, asked + 300), None, "nothing new yet");
        assert_eq!(due_in(&p, &new, NOON - 1700).unwrap(), "The door sensor has reported, lad: 14 percent, up from 9, and it's on the charger.");
        assert_eq!(due_in(&p, &reading("15", false, true, "2026-12-25T09:29:28+00:00"), NOON + 9000), None, "only the next one");
        // every time, but not every five minutes while it is awake
        let said = handle_in(&p, Ask::Next { each: true }, &new, None, NOON);
        assert_eq!(said, "Okay, lad. I'll tell you every time the door sensor reports.");
        let at = |h: u64| reading("20", false, false, &format!("2026-12-25T{:02}:00:00+00:00", h));
        assert_eq!(due_in(&p, &at(9), NOON + 7200).unwrap(), "The door sensor has reported, lad: 20 percent, up from 14.");
        assert_eq!(due_in(&p, &at(10), NOON + 7500), None);
        assert_eq!(due_in(&p, &at(12), NOON + 7200 + AGAIN_SECS).unwrap(), "The door sensor has reported, lad: 20 percent, the same as before.");
        // Home Assistant gone: no promise
        assert!(handle_in(&p, Ask::Next { each: false }, &Reading::default(), None, NOON).contains("can't promise"));
        let _ = std::fs::remove_file(&p);
    }
}
