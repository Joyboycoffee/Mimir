//! Persistent Calendar & Schedule Manager for Mimir.
//! Combines local schedule entries (`mimir_calendar.json`), any local `.ics` / `.env` iCal feeds
//! (`GCAL_ICS_URL` / `CALENDAR_ICS_URLS`), and Home Assistant `calendar.*` entities, and supports
//! due-event spoken + NectarLink phone alerts.

use crate::ha::{current_ist_ymd, current_ist_ymd_offset, format_clock_12h, HaClient};
use crate::timer::parse_clock_time_hh_mm;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub id: u64,
    pub title: String,
    pub date_ymd: String,             // YYYY-MM-DD in IST
    pub time_hh_mm: Option<(u32, u32)>,
    pub notify_phone: bool,
    pub repeat_daily: bool,
    pub notified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedCalendar {
    next_id: u64,
    events: Vec<CalendarEvent>,
}

pub struct CalendarManager {
    store_path: Option<PathBuf>,
    ics_dir: Option<PathBuf>,
    ics_urls: Vec<String>,
    next_id: u64,
    pub events: Vec<CalendarEvent>,
}

impl CalendarManager {
    pub fn load(base_dir: Option<PathBuf>, ics_urls: Vec<String>) -> Self {
        let store_path = base_dir.as_ref().map(|d| d.join("mimir_calendar.json"));
        let ics_dir = base_dir.as_ref().map(|d| d.join("calendars"));
        let mut mgr = Self {
            store_path,
            ics_dir,
            ics_urls,
            next_id: 1,
            events: Vec::new(),
        };
        if let Some(ref p) = mgr.store_path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(parsed) = serde_json::from_str::<PersistedCalendar>(&raw) {
                    mgr.next_id = parsed.next_id.max(1);
                    mgr.events = parsed.events;
                }
            }
        }
        mgr
    }

    fn save(&self) {
        if let Some(ref p) = self.store_path {
            let data = PersistedCalendar {
                next_id: self.next_id,
                events: self.events.clone(),
            };
            if let Ok(json) = serde_json::to_string_pretty(&data) {
                let _ = std::fs::write(p, json);
            }
        }
    }

    pub fn add_event(
        &mut self,
        title: &str,
        date_ymd: &str,
        time_hh_mm: Option<(u32, u32)>,
        notify_phone: bool,
        repeat_daily: bool,
        ha: Option<&HaClient>,
    ) -> String {
        let id = self.next_id;
        self.next_id += 1;
        let clean_title = title.trim().to_string();
        let ev = CalendarEvent {
            id,
            title: clean_title.clone(),
            date_ymd: date_ymd.to_string(),
            time_hh_mm,
            notify_phone,
            repeat_daily,
            notified: false,
        };
        self.events.push(ev);
        self.save();

        // Also mirror into Home Assistant calendar if one is configured on the server
        let mut synced_ha = false;
        if let Some(h) = ha {
            if h.create_calendar_event(&clean_title, date_ymd, time_hh_mm) {
                synced_ha = true;
            }
        }

        let today = current_ist_ymd();
        let tomorrow = current_ist_ymd_offset(1);
        let date_label = if date_ymd == today {
            "today".to_string()
        } else if date_ymd == tomorrow {
            "tomorrow".to_string()
        } else {
            date_ymd.to_string()
        };
        let time_label = match time_hh_mm {
            Some((hh, mm)) => format!(" at {}", format_clock_12h(hh, mm)),
            None => String::new(),
        };
        let mut extras = Vec::new();
        if synced_ha {
            extras.push("synced to Home Assistant calendar");
        }
        if notify_phone {
            extras.push("your phone will notify you automatically when it is time");
        }
        let suffix = if extras.is_empty() {
            String::new()
        } else {
            format!(" ({}).", extras.join(", and "))
        };
        if repeat_daily {
            format!("Added daily schedule event '{}'{} {}", clean_title, time_label, suffix)
                .replace("  ", " ")
        } else {
            format!("Added '{}' to your schedule for {}{}.{}", clean_title, date_label, time_label, if suffix.is_empty() { "" } else { &suffix })
                .replace("..", ".")
        }
    }

    pub fn remove_matching(&mut self, query: &str) -> String {
        let q = query.trim().to_ascii_lowercase();
        let stop = ["remove", "delete", "cancel", "clear", "from", "my", "schedule", "calendar", "event", "the", "about"];
        let keywords: Vec<&str> = q
            .split_whitespace()
            .filter(|w| w.len() >= 2 && !stop.contains(w))
            .collect();
        let before = self.events.len();
        if q.contains("all") || q.contains("everything") {
            self.events.clear();
        } else if !keywords.is_empty() {
            self.events.retain(|e| {
                let t = e.title.to_ascii_lowercase();
                !keywords.iter().any(|k| t.contains(k))
            });
        }
        if self.events.len() < before {
            self.save();
            format!("Removed {} item(s) from your schedule.", before - self.events.len())
        } else {
            "I did not find any matching event in your schedule.".into()
        }
    }

    /// Collects all events in `[start_ymd, end_ymd]` across local store, ICS feeds, and HA calendars.
    pub fn events_for_range(
        &self,
        start_ymd: &str,
        days: i64,
        ha: Option<&HaClient>,
    ) -> Vec<(String, Option<String>, String)> {
        let end_ymd = crate::ha::add_days_ymd(start_ymd, days.max(0))
            .unwrap_or_else(|| start_ymd.to_string());
        let mut list: Vec<(String, Option<String>, String)> = Vec::new();
        for ev in &self.events {
            let ymd = if ev.repeat_daily {
                start_ymd.to_string()
            } else {
                ev.date_ymd.clone()
            };
            if ymd.as_str() >= start_ymd && ymd.as_str() <= end_ymd.as_str() {
                let t = ev.time_hh_mm.map(|(h, m)| format_clock_12h(h, m));
                list.push((ymd, t, ev.title.clone()));
            }
        }
        // Parse local .ics files in base_dir/calendars/
        if let Some(ref dir) = self.ics_dir {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.eq_ignore_ascii_case("ics"))
                        .unwrap_or(false)
                    {
                        if let Ok(txt) = std::fs::read_to_string(&p) {
                            for item in parse_ics_for_range(&txt, start_ymd, &end_ymd) {
                                if !list.iter().any(|(d, _, e)| d == &item.0 && e.eq_ignore_ascii_case(&item.2)) {
                                    list.push(item);
                                }
                            }
                        }
                    }
                }
            }
        }
        // Fetch external iCal feed URLs (e.g., Google Calendar private iCal address)
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .build();
        for url in &self.ics_urls {
            if let Ok(resp) = agent.get(url).call() {
                if let Ok(txt) = resp.into_string() {
                    for item in parse_ics_for_range(&txt, start_ymd, &end_ymd) {
                        if !list.iter().any(|(d, _, e)| d == &item.0 && e.eq_ignore_ascii_case(&item.2)) {
                            list.push(item);
                        }
                    }
                }
            }
        }
        // Fetch live Home Assistant calendar.* entities across the full range
        if let Some(h) = ha {
            for (d, tm, title) in h.list_calendar_events_range(start_ymd, &end_ymd) {
                if !list.iter().any(|(ed, _, existing)| ed == &d && existing.eq_ignore_ascii_case(&title)) {
                    list.push((d, tm, title));
                }
            }
        }
        list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        list
    }

    pub fn events_for_date(&self, target_ymd: &str, ha: Option<&HaClient>) -> Vec<(Option<String>, String)> {
        self.events_for_range(target_ymd, 0, ha)
            .into_iter()
            .map(|(_, tm, title)| (tm, title))
            .collect()
    }

    pub fn upcoming_summary(
        &self,
        start_ymd: &str,
        days: i64,
        label: &str,
        ha: Option<&HaClient>,
        today_reminders: &[String],
    ) -> String {
        let items = self.events_for_range(start_ymd, days, ha);
        let today = current_ist_ymd();
        let tomorrow = current_ist_ymd_offset(1);
        let mut parts = Vec::new();
        for (ymd, tm, title) in items.iter().take(8) {
            let d_str = format_ymd_spoken(ymd, &today, &tomorrow);
            match tm {
                Some(t) => parts.push(format!("On {}, {} at {}", d_str, title, t)),
                None => parts.push(format!("On {}, {}", d_str, title)),
            }
        }
        for r in today_reminders {
            if !items.iter().any(|(_, _, t)| t.eq_ignore_ascii_case(r)) {
                parts.push(format!("Today, {}", r));
            }
        }
        if parts.is_empty() {
            format!("You have no scheduled events {}.", label)
        } else {
            format!("Here is what is {}: {}.", label, parts.join("; "))
        }
    }

    pub fn schedule_summary(&self, target_ymd: &str, label: &str, ha: Option<&HaClient>, extra_reminders: &[String]) -> String {
        let items = self.events_for_date(target_ymd, ha);
        if items.is_empty() && extra_reminders.is_empty() {
            return format!("Your schedule for {} is clear.", label);
        }
        let mut parts = Vec::new();
        for (tm, title) in &items {
            match tm {
                Some(t) => parts.push(format!("{} at {}", title, t)),
                None => parts.push(title.clone()),
            }
        }
        for r in extra_reminders {
            if !parts.iter().any(|p| p.eq_ignore_ascii_case(r)) {
                parts.push(r.clone());
            }
        }
        if parts.len() == 1 {
            format!("Your schedule for {} only says: {}.", label, parts[0])
        } else {
            format!("Here is your schedule for {}: {}.", label, parts.join("; "))
        }
    }

    pub fn poll_due_events(&mut self) -> Vec<CalendarEvent> {
        let now_ist_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
            + 5 * 3600
            + 30 * 60;
        let today_ymd = current_ist_ymd();
        let sec_of_day = now_ist_secs.rem_euclid(86400);
        let cur_hh = (sec_of_day / 3600) as u32;
        let cur_mm = ((sec_of_day % 3600) / 60) as u32;
        let cur_mins = cur_hh * 60 + cur_mm;

        let mut fired = Vec::new();
        let mut dirty = false;
        for ev in &mut self.events {
            if ev.notified {
                if ev.repeat_daily && ev.date_ymd != today_ymd {
                    ev.notified = false;
                    dirty = true;
                } else {
                    continue;
                }
            }
            if !ev.repeat_daily && ev.date_ymd != today_ymd {
                continue;
            }
            if let Some((hh, mm)) = ev.time_hh_mm {
                let target_mins = hh * 60 + mm;
                // Trigger within a 15-minute window once the scheduled minute arrives
                if cur_mins >= target_mins && cur_mins <= target_mins + 15 {
                    ev.notified = true;
                    if ev.repeat_daily {
                        ev.date_ymd = today_ymd.clone();
                    }
                    fired.push(ev.clone());
                    dirty = true;
                }
            }
        }
        if dirty {
            self.save();
        }
        fired
    }
}

fn parse_ics_dtstart_ist(dtstart: &str) -> Option<(String, Option<String>)> {
    let s = dtstart.trim();
    if s.len() < 8 {
        return None;
    }
    let Some(tpos) = s.find('T') else {
        return Some((s[0..8].to_string(), None));
    };
    let dpart = &s[..tpos];
    let tpart = &s[tpos + 1..];
    if dpart.len() < 8 || tpart.len() < 4 {
        return None;
    }
    let yr = dpart[0..4].parse::<i64>().ok()?;
    let mo = dpart[4..6].parse::<i64>().ok()?;
    let da = dpart[6..8].parse::<i64>().ok()?;
    let hh = tpart[0..2].parse::<i64>().ok()?;
    let mm = tpart[2..4].parse::<i64>().ok()?;
    let ss = if tpart.len() >= 6 && tpart[4..6].chars().all(|c| c.is_ascii_digit()) {
        tpart[4..6].parse::<i64>().ok().unwrap_or(0)
    } else {
        0
    };

    if s.ends_with('Z') {
        let ist = crate::ha::days_from_civil(yr, mo, da) * 86400
            + hh * 3600
            + mm * 60
            + ss
            + 19800;
        let (iy, im, id) = crate::ha::civil_from_days(ist.div_euclid(86400));
        let rem = ist.rem_euclid(86400);
        let ih = (rem / 3600) as u32;
        let imin = ((rem % 3600) / 60) as u32;
        return Some((
            format!("{:04}{:02}{:02}", iy, im, id),
            Some(format_clock_12h(ih, imin)),
        ));
    }

    Some((dpart[0..8].to_string(), Some(format_clock_12h(hh as u32, mm as u32))))
}

fn format_ymd_spoken(ymd: &str, today: &str, tomorrow: &str) -> String {
    if ymd == today {
        return "today".to_string();
    }
    if ymd == tomorrow {
        return "tomorrow".to_string();
    }
    let parts: Vec<&str> = ymd.split('-').collect();
    if parts.len() == 3 {
        let mo = parts[1].parse::<usize>().unwrap_or(0);
        let da = parts[2].parse::<u32>().unwrap_or(0);
        let months = [
            "", "January", "February", "March", "April", "May", "June",
            "July", "August", "September", "October", "November", "December",
        ];
        if (1..=12).contains(&mo) && da > 0 {
            return format!("{} {}", months[mo], da);
        }
    }
    ymd.to_string()
}

fn compact_to_dashed(c: &str) -> String {
    if c.len() >= 8 {
        format!("{}-{}-{}", &c[0..4], &c[4..6], &c[6..8])
    } else {
        c.to_string()
    }
}

fn parse_ics_for_range(
    ics: &str,
    start_ymd: &str,
    end_ymd: &str,
) -> Vec<(String, Option<String>, String)> {
    let mut out = Vec::new();
    let mut in_ev = false;
    let mut summary = String::new();
    let mut dtstart = String::new();

    for raw in ics.lines() {
        let line = raw.trim();
        if line == "BEGIN:VEVENT" {
            in_ev = true;
            summary.clear();
            dtstart.clear();
        } else if line == "END:VEVENT" {
            if in_ev && !summary.is_empty() {
                if let Some((ev_ymd_compact, tm)) = parse_ics_dtstart_ist(&dtstart) {
                    let ev_ymd = compact_to_dashed(&ev_ymd_compact);
                    if ev_ymd.as_str() >= start_ymd && ev_ymd.as_str() <= end_ymd {
                        out.push((ev_ymd, tm, summary.clone()));
                    }
                }
            }
            in_ev = false;
        } else if in_ev {
            if let Some(val) = line.strip_prefix("SUMMARY:") {
                summary = val
                    .replace("\\,", ",")
                    .replace("\\;", ";")
                    .trim()
                    .to_string();
            } else if let Some(rest) = line.strip_prefix("DTSTART") {
                if let Some((_, val)) = rest.split_once(':') {
                    dtstart = val.trim().to_string();
                }
            }
        }
    }
    out
}

#[cfg(test)]
fn parse_ics_for_date(ics: &str, target_ymd: &str) -> Vec<(Option<String>, String)> {
    parse_ics_for_range(ics, target_ymd, target_ymd)
        .into_iter()
        .map(|(_, tm, sum)| (tm, sum))
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum CalendarIntent {
    QuerySchedule {
        date_ymd: String,
        date_label: String,
    },
    QueryUpcoming {
        start_ymd: String,
        days: i64,
        label: String,
    },
    AddEvent {
        title: String,
        date_ymd: String,
        time_hh_mm: Option<(u32, u32)>,
        notify_phone: bool,
        repeat_daily: bool,
    },
    RemoveEvent {
        query: String,
    },
}

pub fn detect_calendar_intent(text: &str) -> Option<CalendarIntent> {
    let lower: String = text
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c.is_whitespace() || c == ':' { c } else { ' ' })
        .collect();
    let norm = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() {
        return None;
    }
    let padded = format!(" {} ", norm);

    let has_cal_noun = padded.contains(" schedule")
        || padded.contains(" calendar")
        || padded.contains(" agenda")
        || padded.contains(" events ")
        || padded.contains(" appointment");
    if !has_cal_noun {
        return None;
    }

    let (date_ymd, date_label, explicit_day) = match named_day(&norm, crate::facts::today()) {
        Some((offset, label)) => (current_ist_ymd_offset(offset), label, true),
        None => (current_ist_ymd(), "today".to_string(), false),
    };

    if ["remove ", "delete ", "clear ", "cancel "]
        .iter()
        .any(|v| padded.contains(v))
    {
        return Some(CalendarIntent::RemoveEvent { query: norm });
    }

    let wants_add = padded.contains(" add ")
        || padded.contains(" put ")
        || padded.contains(" schedule a ")
        || padded.contains(" schedule an ")
        || padded.contains(" create ");
    if wants_add {
        let notify_phone = padded.contains(" phone ")
            || padded.contains(" notify ")
            || padded.contains(" alert ")
            || padded.contains(" tell me ");
        let repeat_daily = padded.contains(" everyday ")
            || padded.contains(" every day ")
            || padded.contains(" daily ");
        let time_hh_mm = parse_clock_time_hh_mm(&norm);
        let title = extract_event_title(&norm);
        return Some(CalendarIntent::AddEvent {
            title,
            date_ymd,
            time_hh_mm,
            notify_phone,
            repeat_daily,
        });
    }

    let wants_upcoming = !explicit_day
        && (padded.contains(" incoming ")
            || padded.contains(" upcoming ")
            || padded.contains(" coming soon ")
            || padded.contains(" coming up ")
            || padded.contains(" soon ")
            || padded.contains(" future ")
            || padded.contains(" next ")
            || padded.contains(" week ")
            || padded.contains(" month ")
            || padded.contains(" schedules ")
            || padded.contains(" events ")
            || padded.contains(" appointments "));
    if wants_upcoming {
        let (days, label) = if padded.contains(" week ") {
            (7, "coming up this week".to_string())
        } else {
            (30, "coming up over the next 30 days".to_string())
        };
        return Some(CalendarIntent::QueryUpcoming {
            start_ymd: current_ist_ymd(),
            days,
            label,
        });
    }

    Some(CalendarIntent::QuerySchedule {
        date_ymd,
        date_label,
    })
}

/// The day a request names, as days from today, and how to say it: "tomorrow", "on monday", "15th of december". `today`:
/// days since 1970.
pub(crate) fn named_day(norm: &str, today: i64) -> Option<(i64, String)> {
    const DAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
    const MONTHS: [&str; 12] =
        ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    let w: Vec<&str> = norm.split_whitespace().collect();
    let has = |x: &str| w.iter().any(|w| *w == x || w.strip_suffix('s') == Some(x));
    if norm.contains("day after tomorrow") {
        return Some((2, "the day after tomorrow".into()));
    }
    if has("tomorrow") {
        return Some((1, "tomorrow".into()));
    }
    if has("today") || has("tonight") {
        return Some((0, "today".into()));
    }
    let number = |x: &str| {
        let digits = x.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let end = &x[digits.len()..];
        digits.parse::<i64>().ok().filter(|n| (1..=31).contains(n) && matches!(end, "" | "st" | "nd" | "rd" | "th"))
    };
    // "15th of december", "december 15"; this year, or next year when it is long gone
    if let Some((at, m)) = w.iter().enumerate().find_map(|(i, x)| MONTHS.iter().position(|m| m == x || (x.len() >= 3 && *x != "mar" && m.starts_with(x))).map(|m| (i, m as i64 + 1))) {
        let before = at.checked_sub(1).map(|i| if w[i] == "of" { i.checked_sub(1) } else { Some(i) }).flatten().and_then(|i| number(w[i]));
        let after = w.get(at + 1).and_then(|x| if *x == "the" { w.get(at + 2) } else { Some(x) }).and_then(|x| number(x));
        if let Some(d) = before.or(after) {
            let (year, _, _) = crate::ha::civil_from_days(today);
            let mut offset = crate::ha::days_from_civil(year, m, d) - today;
            if offset < -120 {
                offset = crate::ha::days_from_civil(year + 1, m, d) - today;
            }
            let month = MONTHS[m as usize - 1];
            return Some((offset, format!("{} {}", d, month[..1].to_uppercase() + &month[1..])));
        }
    }
    let day = DAYS.iter().position(|d| has(d))? as i64;
    let offset = (day - (today + 4).rem_euclid(7)).rem_euclid(7);
    let name = DAYS[day as usize];
    Some((offset, name[..1].to_uppercase() + &name[1..]))
}

/// "a meeting tomorrow at 5 pm" -> "meeting": the day and the time stand in the entry itself.
fn without_day_and_time(title: &str) -> String {
    let w: Vec<&str> = title.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < w.len() {
        if matches!(w[i], "at" | "by" | "from") {
            if let Some((_, k)) = crate::timer::spoken_clock(&w[i + 1..]) {
                i += 1 + k;
                continue;
            }
        }
        if let ["on" | "for" | "this" | "next", "monday" | "tuesday" | "wednesday" | "thursday" | "friday" | "saturday" | "sunday", ..] = w[i..] {
            i += 2;
            continue;
        }
        if matches!(w[i], "tomorrow" | "today" | "tonight") {
            i += 1;
            continue;
        }
        out.push(w[i]);
        i += 1;
    }
    if out.len() > 1 && matches!(out[0], "a" | "an" | "the") {
        out.remove(0);
    }
    if out.is_empty() { title.to_string() } else { out.join(" ") }
}

fn extract_event_title(norm: &str) -> String {
    let mut s = norm.to_string();
    for lead in ["add ", "put ", "schedule ", "create "] {
        if let Some(pos) = s.find(lead) {
            s = s[pos + lead.len()..].trim().to_string();
            break;
        }
    }
    for cut in [
        " to my schedule",
        " to my calendar",
        " on my schedule",
        " on my calendar",
        " in my schedule",
        " in my calendar",
        " and my phone",
        " and notify",
        " and tell me",
    ] {
        if let Some(pos) = s.find(cut) {
            s = s[..pos].trim().to_string();
        }
    }
    for tail in [" today", " tomorrow", " everyday", " every day", " daily"] {
        if s.ends_with(tail) {
            s = s[..s.len() - tail.len()].trim().to_string();
        }
    }
    let clean = s
        .trim_start_matches("this ")
        .trim_start_matches("that ")
        .trim_start_matches("event ")
        .trim_start_matches("to ")
        .trim();
    if clean.is_empty() {
        "scheduled event".to_string()
    } else {
        without_day_and_time(clean)
    }
}

#[cfg(test)]
mod tests {
    use super::parse_ics_for_date;

    #[test]
    fn days_by_name_and_date() {
        // Friday, 25 December 2026
        let today = crate::ha::days_from_civil(2026, 12, 25);
        let day = |s: &str| super::named_day(s, today);
        for (s, offset, label) in [
            ("what is on my schedule tomorrow", 1, "tomorrow"),
            ("my schedule for the day after tomorrow", 2, "the day after tomorrow"),
            ("today s schedule", 0, "today"),
            ("my schedule on monday", 3, "Monday"),
            ("fridays schedule", 0, "Friday"),
            ("my schedule on 15th of december", -10, "15 December"),
            ("my schedule january 3rd", 9, "3 January"),
            ("my schedule on the 2nd of march", 67, "2 March"),
        ] {
            assert_eq!(day(s), Some((offset, label.to_string())), "{s}");
        }
        for s in ["my schedule", "what may be on my schedule", "my schedule this week", "march to the schedule"] {
            assert_eq!(day(s), None, "{s}");
        }
    }

    #[test]
    fn an_event_without_its_day_and_time() {
        for (s, want) in [
            ("add a meeting tomorrow at 5 pm to my schedule", "meeting"),
            ("add make a restore point to my schedule", "make a restore point"),
            ("add dinner with sam on monday at 8 to my calendar", "dinner with sam"),
            ("add buy milk to my schedule", "buy milk"),
        ] {
            assert_eq!(super::extract_event_title(s), want, "{s}");
        }
        let Some(super::CalendarIntent::AddEvent { title, time_hh_mm, date_ymd, .. }) =
            super::detect_calendar_intent("add a meeting tomorrow at 5 pm to my schedule")
        else {
            panic!("not an event")
        };
        assert_eq!((title.as_str(), time_hh_mm, date_ymd), ("meeting", Some((17, 0)), crate::ha::current_ist_ymd_offset(1)));
    }

    #[test]
    fn test_parse_ics_utc_to_ist_and_all_day() {
        let ics = "\
BEGIN:VCALENDAR
BEGIN:VEVENT
DTSTART:20261202T190000Z
SUMMARY:Midnight IST call
END:VEVENT
BEGIN:VEVENT
DTSTART:20261202T093000Z
SUMMARY:Afternoon sync
END:VEVENT
BEGIN:VEVENT
DTSTART;VALUE=DATE:20261225
SUMMARY:Christmas Day
END:VEVENT
BEGIN:VEVENT
DTSTART;TZID=Asia/Kolkata:20261202T200000
SUMMARY:Dinner\\, family
END:VEVENT
END:VCALENDAR
";
        let dec2 = parse_ics_for_date(ics, "2026-12-02");
        assert_eq!(
            dec2,
            vec![
                (Some("3:00 PM".to_string()), "Afternoon sync".to_string()),
                (Some("8:00 PM".to_string()), "Dinner, family".to_string()),
            ]
        );
        let dec3 = parse_ics_for_date(ics, "2026-12-03");
        assert_eq!(
            dec3,
            vec![(Some("12:30 AM".to_string()), "Midnight IST call".to_string())]
        );
        let xmas = parse_ics_for_date(ics, "2026-12-25");
        assert_eq!(xmas, vec![(None, "Christmas Day".to_string())]);

        assert!(matches!(
            super::detect_calendar_intent("uh can you tell me about my incoming schedules"),
            Some(super::CalendarIntent::QueryUpcoming { days: 30, .. })
        ));
        assert!(matches!(
            super::detect_calendar_intent("Can you tell me about the schedules coming soon?"),
            Some(super::CalendarIntent::QueryUpcoming { days: 30, .. })
        ));
        assert!(matches!(
            super::detect_calendar_intent("Can you tell me about today's schedule please?"),
            Some(super::CalendarIntent::QuerySchedule { .. })
        ));
    }
}
