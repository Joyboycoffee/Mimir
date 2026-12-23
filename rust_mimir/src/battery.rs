//! "Remind me when the door sensor's battery goes down to 30 percent": said when it is there, and again every three hours
//! (its check-ins) until it is charged. On 22 Dec the chat model set a one-hour timer for that and said it was done.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const SENSOR: &str = "sensor.door_node_battery";
const AGAIN_SECS: u64 = 3 * 3600;

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Called once at start-up with the folder mimir.exe runs from.
pub fn init(base: &Path) {
    let _ = PATH.set(base.join("mimir_door_battery.json"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The level to speak up at, in percent
    At(u8),
    Forget,
}

/// What he asked for. `before`: what was said just before, for "remind me when it gets to 30 percent" after talk about the door.
pub fn parse(text: &str, before: &str) -> Option<Ask> {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase().replace('%', " percent ").split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    let w = words(text);
    let has = |list: &[&str]| w.iter().any(|x| list.contains(&x.as_str()));
    let door = |w: &[String]| w.iter().any(|x| matches!(x.as_str(), "door" | "doors"));
    if !has(&["battery", "batteries"]) || has(&["phone", "mobile", "laptop", "watch", "earbuds", "tablet"]) || !(door(&w) || door(&words(before))) {
        return None;
    }
    let reminds = has(&["remind", "reminder", "reminding", "warn", "notify", "alert", "tell", "know"]);
    if reminds && has(&["stop", "cancel", "forget", "remove", "dont"]) && !has(&["when", "percent"]) {
        return Some(Ask::Forget);
    }
    let waits = has(&["when", "if", "once", "whenever", "soon"]);
    if !(reminds && waits) || matches!(w[0].as_str(), "did" | "why" | "what" | "how") {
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

/// The level he asked for, and when it was last said (seconds since 1970; 0: not since it was charged).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    pub level: u8,
    pub said: u64,
}

fn load_from(p: &Path) -> Option<Watch> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
    Some(Watch { level: v["level"].as_u64().filter(|l| (1..=99).contains(l))? as u8, said: v["said"].as_u64().unwrap_or(0) })
}

fn store_to(p: &Path, w: Option<Watch>) -> Result<(), String> {
    match w {
        Some(w) => std::fs::write(p, json!({"level": w.level, "said": w.said}).to_string()).map_err(|e| e.to_string()),
        None if p.exists() => std::fs::remove_file(p).map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

fn percent(state: &str) -> Option<f64> {
    state.trim().parse::<f64>().ok().filter(|p| (0.0..=100.0).contains(p))
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Keeps what he asked for; the words to answer with. `state`: the battery's reading now, when there is one.
pub fn handle(ask: Ask, state: Option<&str>) -> String {
    let Some(p) = PATH.get() else { return "I couldn't save that, lad.".into() };
    handle_in(p, ask, state.and_then(percent), now())
}

fn handle_in(p: &Path, ask: Ask, pct: Option<f64>, now: u64) -> String {
    let Ask::At(level) = ask else {
        return match store_to(p, None) {
            Ok(()) => "Okay, lad, no more reminders about the door sensor's battery. I'll still tell you when it's nearly empty.".into(),
            Err(e) => format!("I couldn't drop that reminder, lad: {}", e),
        };
    };
    let low = pct.is_some_and(|p| p <= f64::from(level));
    if let Err(e) = store_to(p, Some(Watch { level, said: if low { now } else { 0 } })) {
        return format!("I couldn't save that, lad: {}", e);
    }
    match pct {
        Some(p) if low => format!("It's at {} percent already, lad, so charge it. I'll remind you every three hours until you do.", p.round()),
        Some(p) => format!(
            "Okay, lad. When the door sensor's battery is down to {} percent I'll tell you, and again every three hours until it's charged. It's at {} percent now.",
            level,
            p.round()
        ),
        None => format!("Okay, lad. When the door sensor's battery is down to {} percent I'll tell you, and again every three hours until it's charged.", level),
    }
}

/// What to say about the battery's reading, if he asked for it and it is time.
pub fn due(state: &str) -> Option<String> {
    due_in(PATH.get()?, percent(state)?, now())
}

fn due_in(p: &Path, pct: f64, now: u64) -> Option<String> {
    let w = load_from(p)?;
    if pct > f64::from(w.level) {
        // charged: ready for the next time
        if w.said > 0 && pct >= f64::from(w.level) + 5.0 {
            let _ = store_to(p, Some(Watch { said: 0, ..w }));
        }
        return None;
    }
    if now < w.said.saturating_add(AGAIN_SECS) {
        return None;
    }
    let _ = store_to(p, Some(Watch { said: now, ..w }));
    Some(if w.said == 0 {
        format!("The door sensor's battery is down to {} percent, lad. You asked me to remind you to charge it.", pct.round())
    } else {
        format!("The door sensor still needs charging, lad. It's at {} percent.", pct.round())
    })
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
        ] {
            assert_eq!(parse(t, ""), None, "{t}");
        }
    }

    #[test]
    fn it_is_said_at_the_level_and_every_three_hours() {
        let p = std::env::temp_dir().join(format!("mimir_door_battery_test_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        assert_eq!(due_in(&p, 10.0, 1_000_000), None, "nobody asked");
        assert!(handle_in(&p, Ask::At(30), Some(47.0), 1_000_000).contains("47 percent now"));
        assert_eq!(due_in(&p, 31.0, 1_000_100), None);
        assert!(due_in(&p, 30.0, 1_000_200).unwrap().contains("down to 30 percent"));
        assert_eq!(due_in(&p, 29.0, 1_000_500), None, "said a moment ago");
        assert!(due_in(&p, 28.4, 1_000_200 + AGAIN_SECS).unwrap().contains("28 percent"));
        // charged, and down again weeks later
        assert_eq!(due_in(&p, 100.0, 1_100_000), None);
        assert!(due_in(&p, 30.0, 2_000_000).unwrap().contains("down to 30"));
        // asked for when it is there already: the answer says so, and the next one is three hours later
        assert!(handle_in(&p, Ask::At(40), Some(35.0), 3_000_000).contains("35 percent already"));
        assert_eq!(due_in(&p, 35.0, 3_000_100), None);
        assert!(handle_in(&p, Ask::Forget, None, 3_000_200).contains("no more"));
        assert_eq!(due_in(&p, 10.0, 4_000_000), None);
        assert_eq!(percent("unavailable"), None);
        assert!(!p.exists());
    }
}
