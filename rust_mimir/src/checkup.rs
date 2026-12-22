//! "Check yourself": asks every part Mimir needs whether it answers, all at the same time, and says in a sentence
//! or two what is wrong and what to do about it. The full list goes into mimir.log.

use std::sync::mpsc;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(5);

/// "check yourself", "are you working properly?", "run a self check". `true` in it: the PC's numbers too ("check my
/// computer").
pub fn parse(text: &str) -> Option<bool> {
    let c = crate::desk::core(text);
    const SELF: &[&str] = &[
        "check yourself", "check up on yourself", "test yourself", "diagnose yourself", "self check", "self test", "run a self check",
        "run a self test", "do a self check", "do a self test", "run a check on yourself", "run a checkup", "run a check up",
        "do a checkup", "run diagnostics", "run a diagnostic", "run your diagnostics", "are you working properly", "are you working",
        "are you working correctly", "are you working fine", "is everything working", "is everything working properly",
        "is everything working fine", "is everything okay with you", "check your systems", "check all your systems", "system check",
        "run a system check", "why are you not working", "why arent you working", "whats not working", "what is not working",
        "check your connections", "check your connection", "check if everything is working", "check that everything is working",
    ];
    const PC: &[&str] = &[
        "check my computer", "check my pc", "check the computer", "check the pc", "check this computer", "check this pc",
        "check up on my computer", "check up on my pc", "is my computer okay", "is my pc okay", "is my computer fine", "is my pc fine",
        "is my pc healthy", "is my computer healthy",
    ];
    if SELF.contains(&c.as_str()) {
        Some(false)
    } else {
        PC.contains(&c.as_str()).then_some(true)
    }
}

/// A part, and what is wrong with it (nothing when it answers).
struct Part {
    name: &'static str,
    trouble: Option<String>,
    ms: u128,
}

type Probe = Box<dyn FnOnce() -> Option<String> + Send>;

/// Runs the checks. `limits`: a sentence about chat models at their limit, if there are any.
pub fn run(ha: &crate::ha::HaClient, groq_key: &str, private: bool, limits: Option<String>, voice_port: u16) -> String {
    let local = |port: u16, trouble: &'static str| -> Probe {
        Box::new(move || {
            let url = format!("http://127.0.0.1:{}/health", port);
            ureq::get(&url).timeout(Duration::from_secs(2)).call().err().map(|_| trouble.to_string())
        })
    };
    let mut probes: Vec<(&'static str, Probe)> = vec![
        ("my voice", local(voice_port, "my voice server isn't answering, so you hear the spare voice; restart me to bring it back")),
        (
            "speech-to-text",
            local(crate::brain::LOCAL_STT_PORT, "the speech-to-text on this PC isn't answering, so I'm using Groq's hundred a day; restart me to bring it back"),
        ),
    ];
    if ha.enabled() {
        let home = ha.clone();
        probes.push((
            "Home Assistant",
            Box::new(move || home.answers().err().map(|e| {
                if e.contains("401") {
                    "Home Assistant refuses my token, so it needs a new one in the .env file".to_string()
                } else {
                    "Home Assistant isn't answering, so lights and sensors won't work; is the server on?".to_string()
                }
            })),
        ));
    }
    if !private {
        let key = groq_key.to_string();
        probes.push(("the internet and Groq", Box::new(move || crate::brain::groq_trouble(&key))));
    }
    let names: Vec<&'static str> = probes.iter().map(|(n, _)| *n).collect();
    let (tx, rx) = mpsc::channel();
    for (name, probe) in probes {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let at = Instant::now();
            let trouble = probe();
            let _ = tx.send(Part { name, trouble, ms: at.elapsed().as_millis() });
        });
    }
    drop(tx);
    let mut parts: Vec<Part> = Vec::new();
    let end = Instant::now() + LIMIT;
    while let Ok(p) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        parts.push(p);
    }
    for name in &names {
        if !parts.iter().any(|p| p.name == *name) {
            parts.push(Part { name, trouble: Some(format!("{} didn't answer in time", name)), ms: LIMIT.as_millis() });
        }
    }
    parts.sort_by_key(|p| names.iter().position(|n| *n == p.name));
    for p in &parts {
        crate::log(&format!("Checkup: {} {} ({} ms)", p.name, p.trouble.as_deref().unwrap_or("ok"), p.ms));
    }
    let good: Vec<&str> = parts.iter().filter(|p| p.trouble.is_none()).map(|p| p.name).collect();
    let mut wrong: Vec<String> = parts.iter().filter_map(|p| p.trouble.clone()).collect();
    wrong.extend(limits);
    summary(&good, &wrong)
}

fn listed(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => one.to_string(),
        [most @ .., last] => format!("{} and {}", most.join(", "), last),
    }
}

fn summary(good: &[&str], wrong: &[String]) -> String {
    if wrong.is_empty() {
        return format!("All good, lad: {} all answer.", listed(good));
    }
    let head = match wrong.len() {
        1 => "One thing's off, lad:".to_string(),
        n => format!("{} things are off, lad:", ["Two", "Three", "Four", "Five"].get(n - 2).unwrap_or(&"Several")),
    };
    let rest = if good.is_empty() { String::new() } else { format!(" The rest is fine: {}.", listed(good)) };
    format!("{} {}.{}", head, wrong.join(". Also, "), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_and_answers() {
        assert_eq!(parse("Hey Mimir, check yourself."), Some(false));
        assert_eq!(parse("Are you working properly?"), Some(false));
        assert_eq!(parse("Check my computer please"), Some(true));
        for t in ["check my battery", "are you okay", "how are you", "is the light working", "check the weather"] {
            assert_eq!(parse(t), None, "{}", t);
        }
        assert_eq!(summary(&["my voice", "Groq", "the lights"], &[]), "All good, lad: my voice, Groq and the lights all answer.");
        assert_eq!(
            summary(&["my voice"], &["Groq is down".into(), "the server sleeps".into()]),
            "Two things are off, lad: Groq is down. Also, the server sleeps. The rest is fine: my voice."
        );
    }

    /// The real parts on this PC (sends nothing that counts against Groq's chat limits).
    #[test]
    #[ignore]
    fn live_checkup() {
        let env = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".env")).unwrap_or_default();
        let get = |k: &str| {
            env.lines()
                .filter_map(|l| l.trim_start_matches('\u{feff}').trim().strip_prefix(&format!("{}=", k)))
                .map(|v| v.trim().to_string())
                .next()
                .unwrap_or_default()
        };
        let ha = crate::ha::HaClient::new(get("HA_URL"), get("HA_TOKEN"));
        let t = Instant::now();
        println!("{} ({} ms)", run(&ha, &get("GROQ_API_KEY"), false, None, 9878), t.elapsed().as_millis());
    }
}
