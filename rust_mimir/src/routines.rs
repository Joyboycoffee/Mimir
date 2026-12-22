//! Routines: named lists of requests Mimir runs in order, saved in `mimir_routines.json` next to mimir.exe
//! (from saadkamal/opensky's workflows). Each step is said the way you would say it to Mimir:
//!
//!   "Create a routine called study mode: open Brave, then wait 3 seconds, then pause the music"
//!   "Run study mode" / "start the study mode routine"
//!   "What routines do I have?"  "Delete the study mode routine"
//!
//! Steps run through the normal request path, so instant commands, apps, media and lights are all local
//! and fast. A step cannot run another routine.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const MAX_STEPS: usize = 12;
pub const FILE_NAME: &str = "mimir_routines.json";

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Called once at start-up with the folder mimir.exe runs from.
pub fn init(base: &std::path::Path) {
    let _ = PATH.set(base.join(FILE_NAME));
}

fn path() -> Option<&'static PathBuf> {
    PATH.get()
}

pub fn load() -> BTreeMap<String, Vec<String>> {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn store(all: &BTreeMap<String, Vec<String>>) -> Result<(), String> {
    let p = path().ok_or("routines are not set up")?;
    let json = serde_json::to_string_pretty(all).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

pub fn save(name: &str, steps: &[String]) -> Result<(), String> {
    let mut all = load();
    all.insert(name.to_string(), steps.to_vec());
    store(&all)
}

pub fn delete(name: &str) -> Result<bool, String> {
    let mut all = load();
    let had = all.remove(name).is_some();
    if had {
        store(&all)?;
    }
    Ok(had)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Cmd {
    /// `run_after`: the last thing said was "then run it" / "then run the study mode routine"
    Save { name: String, steps: Vec<String>, run_after: bool },
    /// "create a routine called X" with no steps
    SaveNoSteps { name: String },
    Run(String),
    List,
    Delete(String),
}

fn words(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_name(s: &str) -> String {
    let mut n = words(s);
    for lead in ["the ", "my ", "a ", "called ", "named "] {
        if let Some(r) = n.strip_prefix(lead) {
            n = r.to_string();
        }
    }
    if let Some(r) = n.strip_suffix(" routine") {
        n = r.to_string();
    }
    n.trim().to_string()
}

/// Splits spoken steps: "open Brave, then wait 3 seconds and then pause the music".
pub fn split_steps(text: &str) -> Vec<String> {
    let mut s = format!(" {} ", text.trim().trim_end_matches(['.', '!']));
    for sep in [", and then ", " and then ", ", then ", " then ", " after that ", "; ", ". ", ", "] {
        s = s.replace(sep, "\u{1}");
    }
    let mut out = Vec::new();
    for part in s.split('\u{1}') {
        let part = part.trim().trim_matches(',').trim();
        if part.is_empty() {
            continue;
        }
        for clause in crate::multi::split_commands(part) {
            let c = base_verb(clause.trim().trim_end_matches(['.', ',']).trim());
            if !c.is_empty() {
                out.push(c);
            }
        }
    }
    out.truncate(MAX_STEPS);
    out
}

/// "turns the light off" -> "turn the light off" (a step said as a description).
fn base_verb(step: &str) -> String {
    let mut parts = step.splitn(2, ' ');
    let first = parts.next().unwrap_or("");
    let rest = parts.next();
    let lower = first.to_lowercase();
    let stem = match lower.as_str() {
        "opens" | "turns" | "plays" | "pauses" | "sets" | "closes" | "starts" | "scrolls" | "mutes" | "unmutes"
        | "types" | "presses" | "launches" | "resumes" | "skips" | "switches" | "locks" | "searches" | "clicks"
        | "minimizes" | "maximizes" | "waits" | "shows" | "goes" => {
            let l = lower.as_str();
            if l.ends_with("ches") || l.ends_with("shes") || l == "goes" {
                &l[..l.len() - 2]
            } else {
                &l[..l.len() - 1]
            }
        }
        _ => return step.to_string(),
    };
    match rest {
        Some(r) => format!("{} {}", stem, r),
        None => stem.to_string(),
    }
}

/// Words in front that ask for nothing: "Yeah, so start the study mode routine", "so can you create ...".
const FILLER_WORDS: &[&str] = &[
    "yeah", "yes", "so", "okay", "ok", "now", "please", "hey", "alright", "um", "uh", "and", "then", "just", "well",
    "oh", "mimir", "kindly", "let s", "lets",
];
const FILLER_PHRASES: &[&[&str]] = &[
    &["can", "you"], &["could", "you"], &["would", "you"], &["will", "you"], &["i", "want", "you", "to"],
    &["go", "ahead", "and"], &["i", "want", "to"],
];

fn strip_lead(raw: &str) -> String {
    let toks: Vec<&str> = raw.split_whitespace().collect();
    let norm: Vec<String> = toks.iter().map(|t| words(t)).collect();
    let mut i = 0;
    'outer: while i < toks.len() {
        for phrase in FILLER_PHRASES {
            if i + phrase.len() <= toks.len() && (0..phrase.len()).all(|k| norm[i + k] == phrase[k]) {
                i += phrase.len();
                continue 'outer;
            }
        }
        if FILLER_WORDS.contains(&norm[i].as_str()) {
            i += 1;
            continue;
        }
        break;
    }
    toks[i..].join(" ")
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &s[prefix.len()..])
}

/// "then pause, then pause the music": a step said again in full replaces the half one before it.
fn drop_restarts(steps: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in steps {
        if let Some(prev) = out.last() {
            if words(&s).starts_with(&format!("{} ", words(prev))) {
                out.pop();
            }
        }
        out.push(s);
    }
    out
}

/// The last step runs the routine being made ("then run the study mode routine", "and run it"): it is
/// not a step, the routine runs once it is saved.
fn take_run_step(steps: &mut Vec<String>, name: &str) -> bool {
    let Some(last) = steps.last() else {
        return false;
    };
    let w = words(last);
    let w = w.strip_prefix("and ").or_else(|| w.strip_prefix("then ")).unwrap_or(&w).to_string();
    let target = ["run ", "start ", "do ", "begin ", "launch ", "play ", "try "]
        .iter()
        .find_map(|v| w.strip_prefix(v))
        .map(|rest| clean_name(rest.trim_end_matches(" now").trim_end_matches(" once").trim_end_matches(" right away")));
    let runs = match target.as_deref() {
        Some("it") | Some("this") | Some("that") | Some("routine") | Some("this routine") | Some("that routine") => true,
        Some(t) => t == name,
        None => false,
    };
    if runs {
        steps.pop();
    }
    runs
}

/// Steps said for routine `name`: split, a restarted step kept once, a final "run it" taken out.
fn steps_for(text: &str, name: &str) -> (Vec<String>, bool) {
    let mut steps = drop_restarts(split_steps(text));
    let run_after = take_run_step(&mut steps, name);
    (steps, run_after)
}

/// The answer to "What should study mode do?": its steps, and whether to run it now. `None` when the
/// answer has no step in it ("Yeah, that's the steps").
pub fn steps_answer(text: &str, name: &str) -> Option<(Vec<String>, bool)> {
    let t = strip_lead(text);
    let t = ["it should ", "it will ", "it ll ", "it'll ", "should ", "first "]
        .iter()
        .find_map(|p| strip_prefix_ci(&t, p))
        .unwrap_or(&t)
        .to_string();
    let (steps, run_after) = steps_for(&t, name);
    let first = words(steps.first()?);
    let first_word = first.split(' ').next().unwrap_or("");
    const NOT_A_STEP: &[&str] = &[
        "that", "those", "these", "it", "the", "same", "like", "as", "yes", "yeah", "no", "what", "i", "you", "ok",
        "okay", "sure", "nothing",
    ];
    if NOT_A_STEP.contains(&first_word) {
        return None;
    }
    Some((steps, run_after))
}

/// A saved routine called `name`, give or take a space or a letter or two ("studymode", "study mod").
pub fn closest_name(all: &BTreeMap<String, Vec<String>>, name: &str) -> Option<String> {
    if all.contains_key(name) {
        return Some(name.to_string());
    }
    let squash = |s: &str| s.replace(' ', "");
    let n = squash(name);
    all.keys()
        .map(|k| (crate::speech::edit_distance(&squash(k), &n), k))
        .filter(|(d, k)| *d == 0 || (*d <= 2 && squash(k).len() >= 6 && n.len() >= 5))
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k.clone())
}

/// A routine request, if `text` is one. `Run` is only returned for names that exist, unless the word
/// "routine" was said.
pub fn parse(text: &str) -> Option<Cmd> {
    let stripped = strip_lead(text.trim());
    let raw = stripped.as_str();
    let low = raw.to_ascii_lowercase();
    let w = words(raw);
    let padded = format!(" {} ", w);
    if !padded.contains(" routine ") && !padded.contains(" routines ") {
        // "run study mode" / "start study mode" for a saved routine
        for verb in ["run ", "start ", "do ", "begin ", "launch "] {
            if let Some(rest) = w.strip_prefix(verb) {
                let name = clean_name(rest);
                if let Some(saved) = (!name.is_empty()).then(|| closest_name(&load(), &name)).flatten() {
                    return Some(Cmd::Run(saved));
                }
            }
        }
        return None;
    }

    if ["list my routines", "list routines", "list the routines", "what routines do i have", "what are my routines",
        "my routines", "show my routines", "which routines do i have", "tell me my routines"]
        .iter()
        .any(|p| w.ends_with(p))
    {
        return Some(Cmd::List);
    }

    // create / save
    let creates = ["create ", "make ", "save ", "add ", "set up ", "setup ", "new ", "build "];
    let after_routine = low.find("routine").map(|i| &raw[i + "routine".len()..]);
    let routine_at = padded.find(" routine").unwrap_or(0);
    let create_said = creates
        .iter()
        .any(|c| padded.find(&format!(" {} ", c.trim())).map_or(false, |i| i < routine_at));
    if create_said {
        if let Some(rest) = after_routine {
            let rest = rest.trim_start();
            let rest_l = rest.to_ascii_lowercase();
            let rest_l = rest_l.trim_start();
            let (rest, rest_l) = {
                let mut r = rest.trim_start();
                let mut rl = rest_l.to_string();
                for lead in ["called ", "named ", "name "] {
                    if rl.starts_with(lead) {
                        r = &r[lead.len()..];
                        rl = rl[lead.len()..].to_string();
                    }
                }
                (r, rl)
            };
            // the name ends at ":" "," "?" "." " that " " which " " to " " where " " with " " as " " then "
            let seps = [
                ":", ",", "?", ".", " that ", " which ", " where ", " with ", " it should ", " to ", " as ", " -",
                " then ", " so it ",
            ];
            let cut = seps.iter().filter_map(|s| rest_l.find(s).map(|i| (i, s.len()))).min_by_key(|(i, _)| *i);
            let (name_raw, steps_raw) = match cut {
                Some((i, len)) => (&rest[..i], &rest[i + len..]),
                None => (rest, ""),
            };
            let name = clean_name(name_raw);
            if name.is_empty() || name.split_whitespace().count() > 5 {
                return None;
            }
            let steps_raw = steps_raw.trim();
            let steps_raw = ["do ", "does ", "runs ", "will ", "should ", "first ", "and "]
                .iter()
                .fold(steps_raw, |s, p| strip_prefix_ci(s, p).unwrap_or(s));
            let (steps, run_after) = steps_for(steps_raw, &name);
            return Some(if steps.is_empty() { Cmd::SaveNoSteps { name } } else { Cmd::Save { name, steps, run_after } });
        }
    }

    for verb in ["delete ", "remove ", "forget ", "erase "] {
        if let Some(rest) = w.strip_prefix(verb) {
            let name = clean_name(rest.trim_start_matches("the routine ").trim_start_matches("routine "));
            if !name.is_empty() {
                return Some(Cmd::Delete(name));
            }
        }
    }

    for verb in ["run ", "start ", "do ", "begin ", "launch ", "play "] {
        if let Some(rest) = w.strip_prefix(verb) {
            let rest = rest.trim_start_matches("the routine ").trim_start_matches("routine ");
            let name = clean_name(rest);
            if !name.is_empty() {
                return Some(Cmd::Run(name));
            }
        }
    }
    None
}

/// "wait 3 seconds" inside a routine: how long, at most a minute.
pub fn wait_step(step: &str) -> Option<std::time::Duration> {
    let w = words(step);
    let rest = w.strip_prefix("wait ").or_else(|| w.strip_prefix("pause for ")).or_else(|| w.strip_prefix("wait for "))?;
    let mut it = rest.split_whitespace();
    let n_word = it.next()?;
    let unit = it.next().unwrap_or("seconds");
    let n: f32 = match n_word {
        "a" | "one" => 1.0,
        "two" => 2.0,
        "three" => 3.0,
        "four" => 4.0,
        "five" => 5.0,
        "ten" => 10.0,
        "half" => 0.5,
        other => other.parse().ok()?,
    };
    let secs = if unit.starts_with("min") { n * 60.0 } else { n };
    Some(std::time::Duration::from_secs_f32(secs.clamp(0.0, 60.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_with_steps() {
        let c = parse("Create a routine called study mode: open Brave, then wait 3 seconds, then pause the music.");
        assert_eq!(
            c,
            Some(Cmd::Save {
                name: "study mode".into(),
                steps: vec!["open Brave".into(), "wait 3 seconds".into(), "pause the music".into()],
                run_after: false
            })
        );
        // as said on 21 Dec: the name ends at "?", "pause" said again in full, and run at the end
        let c = parse("so can you create a routine called study mode? Open brave, then wait 3 seconds, then pause, then pause the music, then run the study mode routine.");
        assert_eq!(
            c,
            Some(Cmd::Save {
                name: "study mode".into(),
                steps: vec!["Open brave".into(), "wait 3 seconds".into(), "pause the music".into()],
                run_after: true
            })
        );
        let c = parse("Hey Mimir, make a new routine named night that turns the light off and then opens Spotify");
        match c {
            Some(Cmd::Save { name, steps, .. }) => {
                assert_eq!(name, "night");
                assert_eq!(steps.len(), 2, "{:?}", steps);
            }
            other => panic!("{:?}", other),
        }
        assert_eq!(parse("create a routine called gaming"), Some(Cmd::SaveNoSteps { name: "gaming".into() }));
    }

    #[test]
    fn run_list_delete() {
        assert_eq!(parse("Run the study mode routine."), Some(Cmd::Run("study mode".into())));
        assert_eq!(parse("start routine night"), Some(Cmd::Run("night".into())));
        assert_eq!(parse("What routines do I have?"), Some(Cmd::List));
        assert_eq!(parse("delete the night routine"), Some(Cmd::Delete("night".into())));
        // without the word "routine", only saved names run
        assert_eq!(parse("start Spotify"), None);
        assert_eq!(parse("Yeah, so start the study mode routine."), Some(Cmd::Run("study mode".into())));
        assert_eq!(parse("so create a routine called study mode."), Some(Cmd::SaveNoSteps { name: "study mode".into() }));
        assert_eq!(parse("what's my morning routine like, lol"), None);
    }

    #[test]
    fn answers_to_what_should_it_do() {
        assert_eq!(
            steps_answer("Open Brave, then pause the music.", "study mode"),
            Some((vec!["Open Brave".to_string(), "pause the music".to_string()], false))
        );
        assert_eq!(
            steps_answer("It should open YouTube and then run it.", "night"),
            Some((vec!["open YouTube".to_string()], true))
        );
        assert_eq!(steps_answer("Yeah, that's the steps.", "study mode"), None);
        let mut all = BTreeMap::new();
        all.insert("study mode".to_string(), vec!["open brave".to_string()]);
        assert_eq!(closest_name(&all, "studymode"), Some("study mode".into()));
        assert_eq!(closest_name(&all, "study mod"), Some("study mode".into()));
        assert_eq!(closest_name(&all, "night"), None);
    }

    #[test]
    fn waits() {
        assert_eq!(wait_step("wait 3 seconds"), Some(std::time::Duration::from_secs(3)));
        assert_eq!(wait_step("wait two minutes"), Some(std::time::Duration::from_secs(60)));
        assert_eq!(wait_step("open brave"), None);
    }
}
