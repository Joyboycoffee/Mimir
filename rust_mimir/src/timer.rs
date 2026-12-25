//! Persistent Native Timer, Clock-Time Reminder & Daily Recurring Alarm Engine for Mimir.
//! Supports countdown timers ("start a timer for 5 minutes"), clock-time reminders ("remind me at 9 pm"),
//! daily recurring reminders ("tell me everyday that i'm getting late at 8 am"), smart cancellation
//! ("turn off reminder about late forever"), and persistence to `mimir_reminders.json`.

use crate::ha::{format_clock_12h, next_ist_timestamp_for_hh_mm};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Timer {
    pub id: u64,
    pub label: String,
    pub duration_secs: u64,
    #[serde(skip, default = "Instant::now")]
    pub target_instant: Instant,
    pub target_unix_secs: i64,
    pub target_time_str: String,
    pub is_reminder: bool,
    pub repeat_daily: bool,
    pub daily_hh_mm: Option<(u32, u32)>,
    pub completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimerSummary {
    pub id: u64,
    pub label: String,
    pub duration_secs: u64,
    pub remaining_secs: i64,
    pub target_time: String,
    pub is_reminder: bool,
    pub repeat_daily: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedTimers {
    next_id: u64,
    timers: Vec<Timer>,
}

#[derive(Default)]
pub struct TimerManager {
    next_id: u64,
    pub timers: Vec<Timer>,
    store_path: Option<PathBuf>,
    /// When one was up last
    rang: Option<Instant>,
}

impl TimerManager {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            timers: Vec::new(),
            store_path: None,
            rang: None,
        }
    }

    pub fn load(path: PathBuf) -> Self {
        let mut mgr = Self {
            next_id: 1,
            timers: Vec::new(),
            store_path: Some(path.clone()),
            rang: None,
        };
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<PersistedTimers>(&raw) {
                mgr.next_id = parsed.next_id.max(1);
                let now_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
                let now_inst = Instant::now();
                for mut t in parsed.timers {
                    if t.repeat_daily {
                        if let Some((hh, mm)) = t.daily_hh_mm {
                            // If recurring reminder expired while PC was off, advance to next upcoming slot
                            while t.target_unix_secs <= now_epoch - 60 {
                                let (next_ts, _) = next_ist_timestamp_for_hh_mm(hh, mm, false);
                                t.target_unix_secs = next_ts;
                            }
                        }
                    } else if t.target_unix_secs <= now_epoch - 300 {
                        // Drop stale one-shot countdowns long past due on restart
                        continue;
                    }
                    let delta = (t.target_unix_secs - now_epoch).max(1) as u64;
                    t.target_instant = now_inst + Duration::from_secs(delta);
                    mgr.timers.push(t);
                }
            }
        }
        mgr.save();
        mgr
    }

    fn save(&self) {
        if let Some(ref p) = self.store_path {
            let payload = PersistedTimers {
                next_id: self.next_id,
                timers: self.timers.clone(),
            };
            if let Ok(json) = serde_json::to_string_pretty(&payload) {
                let _ = std::fs::write(p, json);
            }
        }
    }

    pub fn add_timer(
        &mut self,
        duration_secs: u64,
        label: &str,
        is_reminder: bool,
    ) -> (Timer, String) {
        // a year at most: a huge number would run past what the clock can hold and stop Mimir
        let duration_secs = duration_secs.min(366 * 86400);
        let label: &str = &label.chars().filter(|c| !c.is_control()).take(200).collect::<String>();
        let id = self.next_id.max(1);
        self.next_id = id + 1;

        let target_instant = Instant::now() + Duration::from_secs(duration_secs);
        let now_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let target_unix_secs = now_epoch + duration_secs as i64;
        let ist_secs = (target_unix_secs + 19800).rem_euclid(86400) as u32;
        let target_str = format_clock_12h(ist_secs / 3600, (ist_secs % 3600) / 60);

        let clean_label = if label.trim().is_empty() {
            format_duration_friendly(duration_secs)
        } else {
            label.trim().to_string()
        };

        let timer = Timer {
            id,
            label: clean_label.clone(),
            duration_secs,
            target_instant,
            target_unix_secs,
            target_time_str: target_str.clone(),
            is_reminder,
            repeat_daily: false,
            daily_hh_mm: None,
            completed: false,
        };

        self.timers.push(timer.clone());
        self.save();

        let friendly_dur = format_duration_friendly(duration_secs);
        let confirmation = if is_reminder {
            format!(
                "Reminder set for {} at {}. I will remind you to {}.",
                friendly_dur, target_str, clean_label
            )
        } else {
            format!("Timer set for {}. It will go off at {}.", friendly_dur, target_str)
        };

        (timer, confirmation)
    }

    pub fn add_scheduled_reminder(
        &mut self,
        hh: u32,
        mm: u32,
        label: &str,
        repeat_daily: bool,
        tomorrow_forced: bool,
    ) -> (Timer, String) {
        let id = self.next_id.max(1);
        self.next_id = id + 1;

        let (target_unix_secs, delta_secs) = next_ist_timestamp_for_hh_mm(hh, mm, tomorrow_forced);
        let target_instant = Instant::now() + Duration::from_secs(delta_secs);
        let target_str = format_clock_12h(hh, mm);
        let clean_label = if label.trim().is_empty() {
            "your reminder".to_string()
        } else {
            label.trim().to_string()
        };

        let timer = Timer {
            id,
            label: clean_label.clone(),
            duration_secs: delta_secs,
            target_instant,
            target_unix_secs,
            target_time_str: target_str.clone(),
            is_reminder: true,
            repeat_daily,
            daily_hh_mm: if repeat_daily { Some((hh, mm)) } else { None },
            completed: false,
        };
        self.timers.push(timer.clone());
        self.save();

        let confirmation = if clean_label == ALARM {
            format!("Alarm set for {}{}, lad.", target_str, if repeat_daily { " every day" } else { "" })
        } else if repeat_daily {
            format!("Daily reminder set for {} every day: {}.", target_str, clean_label)
        } else {
            format!("Reminder set for {}: {}.", target_str, clean_label)
        };
        (timer, confirmation)
    }

    /// The countdown that was set last: its number and when.
    pub fn newest(&self) -> Option<(u64, Instant)> {
        let t = self.timers.iter().filter(|t| !t.repeat_daily).max_by_key(|t| t.id)?;
        Some((t.id, t.target_instant.checked_sub(Duration::from_secs(t.duration_secs)).unwrap_or_else(Instant::now)))
    }

    /// Lets a timer run `secs` longer: how many seconds it has left then, and its label.
    pub fn extend(&mut self, id: u64, secs: u64) -> Option<(u64, String)> {
        let t = self.timers.iter_mut().find(|t| t.id == id)?;
        let own_name = t.label == format_duration_friendly(t.duration_secs);
        t.duration_secs = (t.duration_secs + secs).min(366 * 86400);
        t.target_instant += Duration::from_secs(secs);
        t.target_unix_secs += secs as i64;
        let ist_secs = (t.target_unix_secs + 19800).rem_euclid(86400) as u32;
        t.target_time_str = format_clock_12h(ist_secs / 3600, (ist_secs % 3600) / 60);
        // "5 minutes" is called after its length
        if own_name {
            t.label = format_duration_friendly(t.duration_secs);
        }
        let left = t.target_instant.saturating_duration_since(Instant::now()).as_secs_f32().round() as u64;
        let label = t.label.clone();
        self.save();
        Some((left, label))
    }

    pub fn cancel_timer(&mut self, query: &str) -> (bool, String) {
        let q = query.trim().to_ascii_lowercase();
        if self.timers.is_empty() {
            return (false, "You don't have any active timers or reminders right now.".to_string());
        }

        if q.contains("all") || q.contains("everything") {
            let count = self.timers.len();
            self.timers.clear();
            self.save();
            return (
                true,
                if count == 1 {
                    "Cancelled your active timer.".to_string()
                } else {
                    format!("Cancelled all {} active timers.", count)
                },
            );
        }

        let stop = [
            "turn", "off", "cancel", "stop", "clear", "delete", "remove", "abort", "dismiss",
            "disable", "timer", "timers", "reminder", "reminders", "alarm", "alarms", "about",
            "for", "forever", "daily", "everyday", "every", "day", "my", "the", "at", "please",
            "am", "pm", "morning", "evening", "night",
        ];
        let kw: Vec<String> = q
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 2 && !stop.contains(w))
            .map(|w| w.to_string())
            .collect();
        let time_hint = parse_clock_time_hh_mm(&q).map(|(h, m)| format_clock_12h(h, m).to_ascii_lowercase());

        let mut best_idx = None;
        let mut best_score = 0i32;
        for (idx, t) in self.timers.iter().enumerate() {
            let lbl = t.label.to_ascii_lowercase();
            let tm = t.target_time_str.to_ascii_lowercase();
            let mut score = 0i32;
            for k in &kw {
                if lbl.contains(k.as_str()) {
                    score += 10;
                } else if t.duration_secs.to_string() == *k {
                    score += 5;
                }
            }
            if let Some(ref th) = time_hint {
                if tm == *th {
                    score += 6;
                } else if let (Some(h_q), Some(h_t)) = (th.split(':').next(), tm.split(':').next()) {
                    if h_q == h_t {
                        score += 2; // matches hour even if speaker swapped am/pm
                    }
                }
            }
            if score > best_score {
                best_score = score;
                best_idx = Some(idx);
            }
        }

        if let Some(idx) = best_idx {
            let removed = self.timers.remove(idx);
            self.save();
            if removed.is_reminder {
                return (
                    true,
                    format!(
                        "Turned off {}reminder '{}' at {} permanently.",
                        if removed.repeat_daily { "daily " } else { "" },
                        removed.label,
                        removed.target_time_str
                    ),
                );
            }
            let friendly = format_duration_friendly(removed.duration_secs);
            return (true, format!("Cancelled your {} timer.", friendly));
        }

        let removed = self.timers.remove(0);
        self.save();
        if removed.is_reminder {
            return (true, format!("Cancelled your reminder '{}'.", removed.label));
        }
        let friendly = format_duration_friendly(removed.duration_secs);
        (true, format!("Cancelled your {} timer.", friendly))
    }

    pub fn list_timers(&self) -> Vec<TimerSummary> {
        let now = Instant::now();
        self.timers
            .iter()
            .map(|t| {
                let remaining = if t.target_instant > now {
                    (t.target_instant - now).as_secs() as i64
                } else {
                    -((now - t.target_instant).as_secs() as i64)
                };
                TimerSummary {
                    id: t.id,
                    label: t.label.clone(),
                    duration_secs: t.duration_secs,
                    remaining_secs: remaining,
                    target_time: t.target_time_str.clone(),
                    is_reminder: t.is_reminder,
                    repeat_daily: t.repeat_daily,
                }
            })
            .collect()
    }

    pub fn status_summary(&self) -> String {
        if self.timers.is_empty() {
            return "You don't have any active timers or reminders.".to_string();
        }
        let now = Instant::now();
        let mut parts = Vec::new();
        for t in &self.timers {
            let rem_secs = if t.target_instant > now {
                (t.target_instant - now).as_secs()
            } else {
                0
            };
            let rem_str = format_duration_friendly(rem_secs);
            if t.repeat_daily {
                parts.push(format!("daily reminder '{}' at {}", t.label, t.target_time_str));
            } else if t.is_reminder {
                parts.push(format!("reminder for '{}' with {} remaining", t.label, rem_str));
            } else {
                parts.push(format!("{} timer with {} remaining", format_duration_friendly(t.duration_secs), rem_str));
            }
        }
        format!("You have {}.", parts.join(", and "))
    }

    pub fn today_reminders_labels(&self) -> Vec<String> {
        let now_ist = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64 + 19800;
        let today_day = now_ist.div_euclid(86400);
        let mut out = Vec::new();
        for t in &self.timers {
            if t.is_reminder {
                let t_day = (t.target_unix_secs + 19800).div_euclid(86400);
                if t.repeat_daily || t_day == today_day {
                    out.push(format!("{} at {}", t.label, t.target_time_str));
                }
            }
        }
        out
    }

    /// Polls and drains expired countdowns/one-shot reminders, while rescheduling recurring daily reminders.
    pub fn poll_expired(&mut self) -> Vec<Timer> {
        let now = Instant::now();
        let mut expired = Vec::new();
        let mut idx = 0;
        let mut changed = false;
        while idx < self.timers.len() {
            if now >= self.timers[idx].target_instant {
                changed = true;
                let mut fired = self.timers[idx].clone();
                fired.completed = true;
                expired.push(fired);
                if self.timers[idx].repeat_daily {
                    if let Some((hh, mm)) = self.timers[idx].daily_hh_mm {
                        let (next_unix, delta) = next_ist_timestamp_for_hh_mm(hh, mm, true);
                        self.timers[idx].target_unix_secs = next_unix;
                        self.timers[idx].target_instant = Instant::now() + Duration::from_secs(delta);
                    } else {
                        self.timers[idx].target_unix_secs += 86400;
                        self.timers[idx].target_instant += Duration::from_secs(86400);
                    }
                    idx += 1;
                } else {
                    self.timers.remove(idx);
                }
            } else {
                idx += 1;
            }
        }
        if changed {
            self.rang = Some(now);
            self.save();
        }
        expired
    }

    pub fn rang(&self) -> Option<Instant> {
        self.rang
    }
}

pub fn format_duration_friendly(secs: u64) -> String {
    if secs == 0 {
        return "0 seconds".to_string();
    }
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;

    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(if hours == 1 { "1 hour".to_string() } else { format!("{} hours", hours) });
    }
    if mins > 0 {
        parts.push(if mins == 1 { "1 minute".to_string() } else { format!("{} minutes", mins) });
    }
    if s > 0 && hours == 0 {
        parts.push(if s == 1 { "1 second".to_string() } else { format!("{} seconds", s) });
    }
    if parts.is_empty() {
        "less than a second".to_string()
    } else {
        parts.join(" and ")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum TimerIntent {
    SetTimer { duration_secs: u64, label: String, is_reminder: bool },
    SetScheduled { hh: u32, mm: u32, label: String, repeat_daily: bool, tomorrow_forced: bool },
    CancelTimer { query: String },
    StatusQuery,
}

/// Parses spoken or numeric clock times ("8 am", "8:30 pm", "20:00", "8 in the morning", "eight am").
pub fn parse_clock_time_hh_mm(text: &str) -> Option<(u32, u32)> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("midnight") {
        return Some((0, 0));
    }
    if lower.contains("noon") {
        return Some((12, 0));
    }
    let words: Vec<&str> = lower.split_whitespace().collect();
    for i in 0..words.len() {
        let tok = words[i].trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ':');
        // Handle HH:MM [am|pm]
        if let Some((hs, ms)) = tok.split_once(':') {
            if let (Ok(mut h), Ok(m)) = (hs.parse::<u32>(), ms.parse::<u32>()) {
                if h <= 23 && m < 60 {
                    let next = words.get(i + 1).copied().unwrap_or("");
                    if next == "pm" || next == "p.m." {
                        if h < 12 { h += 12; }
                    } else if next == "am" || next == "a.m." {
                        if h == 12 { h = 0; }
                    }
                    return Some((h, m));
                }
            }
        }
        // Handle compact 8am / 8pm
        for (suf, is_pm) in [("pm", true), ("am", false)] {
            if let Some(prefix) = tok.strip_suffix(suf) {
                if let Ok(mut h) = prefix.parse::<u32>() {
                    if (1..=12).contains(&h) {
                        if is_pm && h < 12 { h += 12; }
                        if !is_pm && h == 12 { h = 0; }
                        return Some((h, 0));
                    }
                }
            }
        }
        // Handle "<num> am/pm" or "<num> in the morning/evening"
        if let Some(h_u64) = word_to_num(tok) {
            if (1..=23).contains(&h_u64) {
                let next1 = words.get(i + 1).copied().unwrap_or("");
                let next2 = words.get(i + 2).copied().unwrap_or("");
                let mut hh = h_u64 as u32;
                let mut mm = 0u32;
                let mut period = next1;
                if let Some(m_u64) = word_to_num(next1) {
                    if m_u64 < 60 && (next2 == "am" || next2 == "pm") {
                        mm = m_u64 as u32;
                        period = next2;
                    }
                }
                if period == "am" || period == "a.m." || (next1 == "in" && words.get(i + 3) == Some(&"morning")) {
                    if hh == 12 { hh = 0; }
                    return Some((hh, mm));
                }
                if period == "pm"
                    || period == "p.m."
                    || (next1 == "in" && words.get(i + 3) == Some(&"evening"))
                    || (next1 == "at" && next2 == "night")
                {
                    if hh < 12 { hh += 12; }
                    return Some((hh, mm));
                }
            }
        }
    }
    None
}

/// Parses common speech patterns for timers, clock-time reminders, and daily recurring reminders.
pub fn parse_timer_intent(text: &str) -> Option<TimerIntent> {
    let lower: String = crate::home::plain_lengths(text)
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c.is_whitespace() || c == ':' { c } else { ' ' })
        .collect();
    let norm = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() {
        return None;
    }

    let padded = format!(" {} ", norm);

    // Cancel / turn off intents ("turn off reminder about 8 pm late", "cancel timer")
    let cancel_verbs = ["cancel", "stop", "clear", "delete", "remove", "abort", "dismiss", "turn off", "disable"];
    let timer_nouns = ["timer", "timers", "reminder", "reminders", "alarm", "alarms"];
    let has_cancel_verb = cancel_verbs.iter().any(|v| padded.contains(&format!(" {} ", v)));
    let has_timer_noun = timer_nouns.iter().any(|n| padded.contains(&format!(" {} ", n)));

    if has_cancel_verb && has_timer_noun {
        return Some(TimerIntent::CancelTimer { query: norm });
    }

    // Status / query intents
    let status_cues = [
        "how much time is left",
        "how much time left",
        "how much time on my timer",
        "how much time is remaining",
        "timer status",
        "check timer",
        "check the timer",
        "check my timer",
        "do i have any timers",
        "any timers running",
        "what timers are running",
        "list timers",
        "list reminders",
        "my reminders",
        "remaining time on timer",
        "how long is left on",
        "how long left on",
        "what timers do i have",
        "which timers",
        "do i have a timer",
        "do i have any reminders",
        "do i have reminders",
        "any reminders",
        "any timers",
        "what reminders",
        "show my timers",
        "show the timers",
        "is the timer running",
        "is my timer running",
        "is there a timer",
        "how long until the timer",
        "how long till the timer",
        "when does the timer",
        "when does my timer",
        "when is my alarm",
        "when is the alarm",
        "what alarms",
        "any alarms",
    ];
    if status_cues.iter().any(|c| padded.contains(c)) {
        return Some(TimerIntent::StatusQuery);
    }

    // Scheduled / daily recurring reminders ("tell me everyday that im getting late at 8 am", "remind me at 9 pm")
    let repeat_daily = padded.contains(" everyday ")
        || padded.contains(" every day ")
        || padded.contains(" every morning ")
        || padded.contains(" every evening ")
        || padded.contains(" every night ")
        || padded.contains(" daily ");
    // "wake me up at 7": an alarm; "wake me up in ten minutes" stays a countdown
    let alarm = padded.contains(" alarm ") || padded.contains(" wake me ");
    let is_reminder = padded.contains(" remind ")
        || padded.contains(" reminder ")
        || padded.contains(" tell me ")
        || padded.contains(" alert me ")
        || repeat_daily;
    let is_timer = padded.contains(" timer ") || padded.contains(" alarm ") || padded.contains(" countdown ");

    if !is_reminder && !is_timer && !(alarm && alarm_clock(&norm).is_some()) {
        if !padded.contains(" minute") && !padded.contains(" second") && !padded.contains(" hour") {
            return None;
        }
        if !padded.contains(" in ") && !padded.contains(" after ") && !padded.contains(" for ") {
            return None;
        }
        // With no timer word, the sentence must be about the time alone ("for five minutes", "wake me up in
        // ten minutes"). "In a minute, select all this text." (21 Dec: a misheard "Hey Mimir") is not a timer
        const TIME_WORDS: &[&str] = &[
            "in", "after", "for", "set", "start", "put", "and", "half", "a", "an", "quarter", "of", "the", "please",
            "me", "just", "now", "okay", "ok", "minute", "minutes", "min", "mins", "second", "seconds", "sec", "secs",
            "hour", "hours", "hr", "hrs", "another", "more", "wake", "up", "ping", "buzz", "call", "go", "off", "ring", "beep",
        ];
        let other = norm.split(' ').filter(|w| !TIME_WORDS.contains(w) && word_to_num(w).is_none()).count();
        if other > 0 {
            return None;
        }
    }

    // Check clock-time reminder first (e.g. "at 8 am", "at 8:30 pm") when not explicitly a relative duration ("in 5 minutes")
    let has_clock = parse_clock_time_hh_mm(&norm).or_else(|| if alarm { alarm_clock(&norm) } else { None });
    if (is_reminder || alarm) && !padded.contains(" calendar") && !padded.contains(" schedule") {
        if let Some((hh, mm)) = has_clock {
            let tomorrow_forced = padded.contains(" tomorrow ");
            let says_why = [" that ", " to ", " about "].iter().any(|c| padded.contains(c));
            let label = if alarm && !says_why { ALARM.to_string() } else { extract_scheduled_label(&norm) };
            return Some(TimerIntent::SetScheduled {
                hh,
                mm,
                label,
                repeat_daily,
                tomorrow_forced,
            });
        }
    }

    // Fallback: parse relative countdown duration
    let duration_secs = crate::home::first_length(&norm)?;
    if duration_secs == 0 {
        return None;
    }

    let label = if is_reminder {
        extract_reminder_label(&norm)
    } else {
        format_duration_friendly(duration_secs)
    };

    Some(TimerIntent::SetTimer {
        duration_secs,
        label,
        is_reminder,
    })
}

/// The name of an alarm that has none.
pub const ALARM: &str = "your alarm";

/// "Set an alarm for 7", "wake me up at half past six": without am or pm the next time the clock says so.
fn alarm_clock(norm: &str) -> Option<(u32, u32)> {
    let w: Vec<&str> = norm.split(' ').collect();
    let clock = w.iter().enumerate().find_map(|(i, x)| matches!(*x, "at" | "for" | "to" | "by").then(|| spoken_clock(&w[i + 1..])).flatten())?.0;
    let now = (SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() + 19800) % 86400;
    let (hh, mm, _) = clock.next_from(now as u32);
    Some((hh, mm))
}

/// A time of the clock as it is said. `exact`: morning or evening is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub hh: u32,
    pub mm: u32,
    pub exact: bool,
}

impl Clock {
    /// When the clock says so next: hour, minute, and the seconds until then. `now`: seconds of the day.
    pub fn next_from(self, now: u32) -> (u32, u32, u64) {
        let hours = if self.exact { vec![self.hh] } else { vec![self.hh % 12, self.hh % 12 + 12] };
        let wait = |hh: u32| match (hh * 3600 + self.mm * 60 + 86400 - now) % 86400 {
            0 => 86400,
            s => s,
        };
        let hh = hours.into_iter().min_by_key(|h| wait(*h)).unwrap_or(self.hh);
        (hh, self.mm, wait(hh) as u64)
    }
}

/// The time at the start of `w`, and how many words it took: "7", "7:30", "7 pm", "seven thirty", "half past 6", "8 in the
/// evening". Lowercase words, "p.m." as "pm". None for "7 minutes" and the like.
pub fn spoken_clock(w: &[&str]) -> Option<(Clock, usize)> {
    match w {
        ["noon", ..] => return Some((Clock { hh: 12, mm: 0, exact: true }, 1)),
        ["midnight", ..] => return Some((Clock { hh: 0, mm: 0, exact: true }, 1)),
        [part @ ("half" | "quarter"), side @ ("past" | "to"), rest @ ..] => {
            let (c, k) = spoken_clock(rest)?;
            let mm = if *part == "half" { 30 } else { 15 };
            if c.mm != 0 || (*part == "half" && *side == "to") {
                return None;
            }
            let (hh, mm) = if *side == "past" { (c.hh, mm) } else { ((c.hh + 23) % 24, 60 - mm) };
            return Some((Clock { hh, mm, exact: c.exact }, k + 2));
        }
        _ => {}
    }
    let first = *w.first()?;
    let glued = [("am", false), ("pm", true)].into_iter().find_map(|(s, pm)| first.strip_suffix(s).filter(|n| n.starts_with(|c: char| c.is_ascii_digit())).map(|n| (n, pm)));
    let (num, mut pm) = glued.map_or((first, None), |(n, pm)| (n, Some(pm)));
    let at = |i: usize| w.get(i).copied().unwrap_or("");
    let mut k = 1;
    let (mut hh, mut mm) = match num.split_once(':') {
        Some((h, m)) => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None if matches!(num, "a" | "an") => return None,
        None => (u32::try_from(word_to_num(num)?).ok()?, 0),
    };
    // "7 30", "seven thirty"
    if !num.contains(':') && pm.is_none() {
        if let Some(m) = word_to_num(at(1)).filter(|m| (10..60).contains(m) && !matches!(at(1), "a" | "an")) {
            mm = m as u32;
            k = 2;
        }
    }
    const NO_CLOCK: &[&str] = &["percent", "degrees", "times", "days", "day", "weeks", "week", "more", "minute", "minutes", "min", "mins", "second", "seconds", "sec", "secs", "hour", "hours", "hr", "hrs"];
    if NO_CLOCK.contains(&at(k)) || hh > 23 || mm > 59 {
        return None;
    }
    if at(k) == "oclock" {
        k += 1;
    } else if at(k) == "o" && at(k + 1) == "clock" {
        k += 2;
    }
    let mut take = |words: &[&str], evening: bool| {
        if pm.is_none() && w.get(k..k + words.len()) == Some(words) {
            pm = Some(evening);
            k += words.len();
        }
    };
    take(&["am"], false);
    take(&["pm"], true);
    take(&["in", "the", "morning"], false);
    take(&["in", "the", "evening"], true);
    take(&["in", "the", "afternoon"], true);
    take(&["at", "night"], hh >= 6 && hh < 12);
    take(&["tonight"], hh >= 5 && hh < 12);
    match pm {
        Some(true) if hh < 12 => hh += 12,
        Some(false) if hh == 12 => hh = 0,
        _ => {}
    }
    Some((Clock { hh, mm, exact: pm.is_some() || hh > 12 || hh == 0 }, k))
}

fn extract_scheduled_label(norm: &str) -> String {
    let mut s = norm.to_string();
    for cue in [" that ", " to ", " about "] {
        if let Some(pos) = s.find(cue) {
            s = s[pos + cue.len()..].trim().to_string();
            break;
        }
    }
    // Strip trailing time/recurrence clauses cleanly
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut kept = Vec::new();
    let mut skip_next = false;
    for (i, &w) in words.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if w == "everyday" || w == "daily" || w == "tomorrow" {
            continue;
        }
        if w == "every" && matches!(words.get(i + 1).copied(), Some("day" | "morning" | "evening" | "night")) {
            skip_next = true;
            continue;
        }
        if w == "at" {
            if let Some(nw) = words.get(i + 1) {
                if nw.chars().next().map_or(false, |c| c.is_ascii_digit()) || word_to_num(nw).is_some() {
                    break;
                }
            }
        }
        if w == "am" || w == "pm" {
            if kept.last().and_then(|lw: &&str| lw.trim_end_matches(':').chars().all(|c| c.is_ascii_digit() || c == ':').then_some(())).is_some() {
                kept.pop();
            }
            continue;
        }
        kept.push(w);
    }
    let res = kept.join(" ").trim().to_string();
    if res.is_empty() {
        "your reminder".to_string()
    } else {
        res
    }
}

fn word_to_num(w: &str) -> Option<u64> {
    match w {
        "one" | "a" | "an" => Some(1),
        "two" => Some(2),
        "three" => Some(3),
        "four" => Some(4),
        "five" => Some(5),
        "six" => Some(6),
        "seven" => Some(7),
        "eight" => Some(8),
        "nine" => Some(9),
        "ten" => Some(10),
        "eleven" => Some(11),
        "twelve" => Some(12),
        "fifteen" => Some(15),
        "twenty" => Some(20),
        "thirty" => Some(30),
        "forty" => Some(40),
        "fifty" => Some(50),
        "sixty" => Some(60),
        _ => w.parse::<u64>().ok(),
    }
}

fn extract_reminder_label(text: &str) -> String {
    // Look for "to <action>" or "about <action>"
    let lower = text.to_ascii_lowercase();
    if let Some(to_pos) = lower.find(" to ") {
        let label = text[to_pos + 4..].trim();
        if !label.is_empty() {
            return label.to_string();
        }
    }
    if let Some(about_pos) = lower.find(" about ") {
        let label = text[about_pos + 7..].trim();
        if !label.is_empty() {
            return label.to_string();
        }
    }
    // Fallback: look for "that <action>"
    if let Some(that_pos) = lower.find(" that ") {
        let label = text[that_pos + 6..].trim();
        if !label.is_empty() {
            return label.to_string();
        }
    }
    "your reminder".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_runs_longer() {
        let mut m = TimerManager::new();
        assert!(m.newest().is_none() && m.extend(1, 30).is_none());
        m.add_timer(300, "", false);
        let (t, _) = m.add_timer(60, "tea", false);
        let (id, set) = m.newest().unwrap();
        assert!(id == t.id && set.elapsed() < Duration::from_secs(1));
        assert_eq!(m.extend(id, 30), Some((90, "tea".into())));
        assert_eq!(m.extend(1, 60), Some((360, "6 minutes".into())));
        assert_eq!(m.timers[1].duration_secs, 90);
        for (said, secs) in [("set a timer for 1.5 minutes", 90), ("timer for two and a half minutes", 150), ("set a timer for twenty five minutes", 1500)] {
            assert!(matches!(parse_timer_intent(said), Some(TimerIntent::SetTimer { duration_secs, .. }) if duration_secs == secs), "{}", said);
        }
    }

    #[test]
    fn times_of_the_clock() {
        let read = |s: &str| {
            let w: Vec<&str> = s.split(' ').collect();
            spoken_clock(&w).map(|(c, k)| (c.hh, c.mm, c.exact, k))
        };
        for (s, want) in [
            ("7", (7, 0, false, 1)),
            ("7 pm", (19, 0, true, 2)),
            ("7pm please", (19, 0, true, 1)),
            ("11:30", (11, 30, false, 1)),
            ("7:30 am", (7, 30, true, 2)),
            ("seven thirty", (7, 30, false, 2)),
            ("8 oclock in the evening", (20, 0, true, 5)),
            ("half past 6", (6, 30, false, 3)),
            ("quarter to 8 pm", (19, 45, true, 4)),
            ("10 at night", (22, 0, true, 3)),
            ("12 am", (0, 0, true, 2)),
            ("22:15", (22, 15, true, 1)),
        ] {
            assert_eq!(read(s), Some(want), "{s}");
        }
        for s in ["7 minutes", "50 percent", "a", "the door", "25", "3 more"] {
            assert_eq!(read(s), None, "{s}");
        }
        let at = |hh: u32, mm: u32| hh * 3600 + mm * 60;
        let seven = Clock { hh: 7, mm: 0, exact: false };
        assert_eq!(seven.next_from(at(23, 0)), (7, 0, 8 * 3600));
        assert_eq!(seven.next_from(at(14, 0)), (19, 0, 5 * 3600));
        assert_eq!(Clock { exact: true, ..seven }.next_from(at(14, 0)), (7, 0, 17 * 3600));
        assert_eq!(seven.next_from(at(7, 0)).2, 12 * 3600);
    }

    #[test]
    fn alarms() {
        let set = |s: &str| match parse_timer_intent(s) {
            Some(TimerIntent::SetScheduled { hh, mm, label, tomorrow_forced, .. }) => Some((hh, mm, label, tomorrow_forced)),
            _ => None,
        };
        assert_eq!(set("Set an alarm for 6:30 am."), Some((6, 30, ALARM.into(), false)));
        assert_eq!(set("Wake me up at 7 am tomorrow."), Some((7, 0, ALARM.into(), true)));
        assert_eq!(set("wake me up at 7 am to study"), Some((7, 0, "study".into(), false)));
        let (hh, mm, label, _) = set("Wake me up at 7.").unwrap();
        assert!(hh % 12 == 7 && mm == 0 && label == ALARM);
        assert!(set("set an alarm for 7").is_some_and(|a| a.0 % 12 == 7));
        // a length of time is a countdown
        assert!(matches!(parse_timer_intent("set an alarm for 10 minutes"), Some(TimerIntent::SetTimer { duration_secs: 600, .. })));
        assert!(matches!(parse_timer_intent("wake me up in 10 minutes"), Some(TimerIntent::SetTimer { duration_secs: 600, .. })));
        for s in ["wake me up before you go", "wake me up", "wake me up when it ends", "the alarm went off"] {
            assert_eq!(parse_timer_intent(s), None, "{s}");
        }
        for s in ["How long is left on the timer?", "What timers do I have?", "Do I have any reminders?", "Is the timer running?"] {
            assert_eq!(parse_timer_intent(s), Some(TimerIntent::StatusQuery), "{s}");
        }
        let (_, said) = TimerManager::new().add_scheduled_reminder(6, 30, ALARM, false, false);
        assert_eq!(said, "Alarm set for 6:30 AM, lad.");
    }

    #[test]
    fn a_duration_next_to_another_command_is_not_a_timer() {
        assert_eq!(parse_timer_intent("In a minute, select all this text."), None);
        assert_eq!(parse_timer_intent("turn off the fan in 10 minutes and open Brave"), None);
        assert!(matches!(parse_timer_intent("for five minutes"), Some(TimerIntent::SetTimer { duration_secs: 300, .. })));
        assert!(matches!(parse_timer_intent("wake me up in 10 minutes"), Some(TimerIntent::SetTimer { duration_secs: 600, .. })));
        assert!(matches!(parse_timer_intent("set 2 minutes"), None | Some(TimerIntent::SetTimer { .. })));
        // set here, without the chat model: Google's quick one said "I'll nag you" twice in 8 tries and set nothing (22 Dec)
        let laundry = parse_timer_intent("Remind me in 20 minutes to check the washing machine.");
        assert!(matches!(laundry, Some(TimerIntent::SetTimer { duration_secs: 1200, is_reminder: true, .. })), "{:?}", laundry);
    }

    #[test]
    fn test_parse_timer_intent() {
        assert_eq!(
            parse_timer_intent("Can you remind me after 5 minutes?"),
            Some(TimerIntent::SetTimer {
                duration_secs: 300,
                label: "your reminder".to_string(),
                is_reminder: true
            })
        );

        assert_eq!(
            parse_timer_intent("Can you set a timer for 5 minutes please?"),
            Some(TimerIntent::SetTimer {
                duration_secs: 300,
                label: "5 minutes".to_string(),
                is_reminder: false
            })
        );

        assert_eq!(
            parse_timer_intent("remind me in 10 minutes to turn off the stove"),
            Some(TimerIntent::SetTimer {
                duration_secs: 600,
                label: "turn off the stove".to_string(),
                is_reminder: true
            })
        );

        assert_eq!(
            parse_timer_intent("set a 30 second timer"),
            Some(TimerIntent::SetTimer {
                duration_secs: 30,
                label: "30 seconds".to_string(),
                is_reminder: false
            })
        );

        assert_eq!(
            parse_timer_intent("cancel the timer"),
            Some(TimerIntent::CancelTimer {
                query: "cancel the timer".to_string()
            })
        );

        assert_eq!(
            parse_timer_intent("how much time is left on my timer"),
            Some(TimerIntent::StatusQuery)
        );

        assert_eq!(
            parse_timer_intent("tell me everyday that im getting late at 8 am"),
            Some(TimerIntent::SetScheduled {
                hh: 8,
                mm: 0,
                label: "im getting late".to_string(),
                repeat_daily: true,
                tomorrow_forced: false,
            })
        );

        assert_eq!(
            parse_timer_intent("turn off reminder about 8 pm late"),
            Some(TimerIntent::CancelTimer {
                query: "turn off reminder about 8 pm late".to_string()
            })
        );
    }

    #[test]
    fn test_timer_manager_lifecycle() {
        let mut mgr = TimerManager::new();
        let (t, conf) = mgr.add_timer(300, "5 minutes", false);
        assert_eq!(t.id, 1);
        assert!(conf.contains("Timer set for 5 minutes"));
        assert_eq!(mgr.timers.len(), 1);

        let status = mgr.status_summary();
        assert!(status.contains("5 minutes timer"));

        let (cancelled, cancel_msg) = mgr.cancel_timer("cancel timer");
        assert!(cancelled);
        assert!(cancel_msg.contains("Cancelled your 5 minutes timer"));
        assert_eq!(mgr.timers.len(), 0);

        let (_r1, r1_conf) = mgr.add_scheduled_reminder(8, 0, "im getting late", true, false);
        assert!(r1_conf.contains("Daily reminder set for 8:00 AM"));
        assert_eq!(mgr.timers.len(), 1);
        let (ok, msg) = mgr.cancel_timer("turn off reminder about 8 pm late");
        assert!(ok);
        assert!(msg.contains("Turned off daily reminder"));
        assert_eq!(mgr.timers.len(), 0);
    }
}
