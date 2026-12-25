//! Offline replays of recordings through Mimir's own code, for measuring the wake word and what follows it.
//!
//! `replay_wav_diag`: the standby wake path only. It mirrors the live loop in main.rs: 48 kHz -> 16 kHz decimation
//! like `open_wasapi_16k`, `SoftMicAgc::process_for_kws`, `NeuralWakeSpotter::feed` and the "too quiet" gate.
//! Run: `$env:MIMIR_REPLAY_WAV="C:\path\a.wav"; cargo test --release replay_wav_diag -- --ignored --nocapture`
//! (several files: separate with ';'). Each file is replayed twice: with the standard rules only ("old") and as
//! Mimir runs now ("new"). Optional env: MIMIR_REPLAY_OLD_HEAD=path (the "old" run uses that head file),
//! MIMIR_REPLAY_MANIFEST (a training manifest: per-take hit/miss), MIMIR_REPLAY_SHIFT (prepend N zero samples),
//! MIMIR_REPLAY_VERBOSE, MIMIR_REPLAY_VOSK (also run the chatter veto and print what the offline listener heard).
//!
//! `replay_requests`: whole requests ("Hey Mimir, turn off the light") from the microphone to the words, with the
//! real recording code, the echo of the listening tune, and Mimir's local speech-to-text (its voice server has to
//! be running; nothing leaves this PC). MIMIR_REQ_DIR holds cases.json and the WAVs, MIMIR_REQ_PART="0/4" runs
//! every fourth case. One JSON line per case.

use crate::audio::{self, wake_too_quiet, SoftMicAgc};
use crate::kws::NeuralWakeSpotter;
use std::collections::VecDeque;
use std::path::PathBuf;

fn read_wav_ch0(path: &str) -> (Vec<f32>, u32) {
    let b = std::fs::read(path).expect("read wav");
    assert!(&b[0..4] == b"RIFF" && &b[8..12] == b"WAVE", "not a WAV");
    let (mut sr, mut ch, mut bits) = (0u32, 1usize, 16u16);
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
        let body = &b[i + 8..(i + 8 + len).min(b.len())];
        if id == b"fmt " {
            ch = u16::from_le_bytes([body[2], body[3]]) as usize;
            sr = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            assert_eq!(bits, 16, "expect s16 WAV");
            let out = body
                .chunks_exact(2 * ch)
                .map(|f| i16::from_le_bytes([f[0], f[1]]) as f32 / 32768.0)
                .collect();
            return (out, sr);
        }
        i += 8 + len + (len & 1);
    }
    panic!("no data chunk");
}

fn to_16k_like_mimir(x: &[f32], sr: u32) -> Vec<f32> {
    match sr {
        16000 => x.to_vec(),
        48000 => x.chunks_exact(3).map(|c| (c[0] + c[1] + c[2]) / 3.0).collect(),
        _ => {
            let step = sr as f64 / 16000.0;
            let mut out = Vec::new();
            let mut ph = 0.0f64;
            while (ph as usize) + 1 < x.len() {
                let i = ph as usize;
                let fr = (ph - i as f64) as f32;
                out.push(x[i] * (1.0 - fr) + x[i + 1] * fr);
                ph += step;
            }
            out
        }
    }
}

fn other_head(base: &std::path::Path, head: &str) -> NeuralWakeSpotter {
    let read = |n: &str| std::fs::read(base.join("rust_mimir\\assets").join(n)).expect("asset");
    NeuralWakeSpotter::from_bytes(&read("melspectrogram.onnx"), &read("embedding_model.onnx"), &std::fs::read(head).expect("head")).expect("head file")
}

#[derive(Default)]
struct Tally {
    fires: usize,
    too_quiet: usize,
    vetoed: usize,
    unfired: usize,
}

fn replay(
    kws: &mut NeuralWakeSpotter,
    chunks: &[Vec<f32>],
    new_rules: bool,
    verbose: bool,
    mut vosk: Option<&mut crate::vosk::VoskWakeSpotter>,
) -> (Tally, Vec<usize>) {
    let mut pre_pcm: VecDeque<Vec<f32>> = VecDeque::new();
    let mut by_rule: std::collections::BTreeMap<&str, usize> = Default::default();
    kws.reset();
    kws.confirm.standard_only = !new_rules;
    let mut agc = SoftMicAgc::new();
    let mut pre_rms: VecDeque<f32> = VecDeque::new();
    let (mut ev_start, mut ev_peak, mut ev_hi, mut ev_quiet) = (None::<usize>, 0.0f32, 0usize, 0usize);
    let mut t = Tally::default();
    let mut fire_times = Vec::new();
    let tag = if new_rules { "new" } else { "old" };
    let mut i = 0usize;
    while i < chunks.len() {
        let mut c = chunks[i].clone();
        let (raw_rms, _) = agc.process_for_kws(&mut c);
        if pre_rms.len() >= 30 {
            pre_rms.pop_front();
        }
        pre_rms.push_back(raw_rms);
        if vosk.is_some() {
            if pre_pcm.len() >= 22 {
                pre_pcm.pop_front();
            }
            pre_pcm.push_back(c.clone());
        }
        let hit = if new_rules {
            kws.feed(&c, raw_rms >= audio::audible_level(agc.baseline_raw_rms))
        } else {
            kws.process_f32_chunk(&c)
        };
        let p = kws.last_prob();
        let ts = i as f32 * 0.08;
        if p >= 0.30 {
            if ev_start.is_none() {
                ev_start = Some(i);
                ev_peak = 0.0;
                ev_hi = 0;
            }
            ev_peak = ev_peak.max(p);
            if p >= 0.774 {
                ev_hi += 1;
            }
            ev_quiet = 0;
        } else if let Some(s) = ev_start {
            ev_quiet += 1;
            if ev_quiet >= 3 {
                t.unfired += 1;
                if verbose {
                    println!(
                        "  [{}] {:6.2}s  no fire   peak={:.2} frames>=0.774:{} rms={:.5} base={:.5}",
                        tag, s as f32 * 0.08, ev_peak, ev_hi, pre_rms.iter().fold(0.0f32, |m, &r| m.max(r)), agc.baseline_raw_rms
                    );
                }
                ev_start = None;
            }
        }
        i += 1;
        let Some(h) = hit else { continue };
        t.fires += 1;
        fire_times.push(i * 1280);
        ev_start = None;
        let max_rms = pre_rms.iter().fold(0.0f32, |m, &r| m.max(r));
        let quiet = wake_too_quiet(max_rms, agc.baseline_raw_rms, h.peak_prob);
        if quiet {
            t.too_quiet += 1;
            if verbose {
                println!("  [{}] {:6.2}s  FIRE p={:.2} -> SKIPPED too quiet (rms={:.5} base={:.5})", tag, ts, h.peak_prob, max_rms, agc.baseline_raw_rms);
            }
            kws.reset();
            continue;
        }
        if let Some(v) = vosk.as_deref_mut().filter(|_| h.peak_prob < 0.94) {
            let pcm: Vec<f32> = pre_pcm.iter().flatten().copied().collect();
            let text = v.transcribe_offline_f32(&crate::normalize_peak(&pcm)).unwrap_or_default();
            let veto = crate::wake_vetoed(&h, &text);
            println!("  VOSK [{}] {:7.2}s p={:.2} {:11} veto={} '{}'", tag, ts, h.peak_prob, h.rule, veto as u8, text);
            if veto {
                t.vetoed += 1;
                fire_times.pop();
                kws.reset();
                continue;
            }
        }
        *by_rule.entry(h.rule).or_insert(0) += 1;
        if verbose {
            println!("  [{}] {:6.2}s  FIRE p={:.2} ({}, rise={:+.0} dB) rms={:.5} base={:.5}", tag, ts, h.peak_prob, h.rule, h.rise_db, max_rms, agc.baseline_raw_rms);
        }
        pre_rms.clear();
        kws.reset();
    }
    println!("  [{}] by rule: {:?}", tag, by_rule);
    (t, fire_times)
}

#[test]
#[ignore]
fn replay_wav_diag() {
    let base = crate::personal::base();
    let paths = std::env::var("MIMIR_REPLAY_WAV").unwrap_or_default();
    let verbose = std::env::var("MIMIR_REPLAY_VERBOSE").is_ok();
    let shift: usize = std::env::var("MIMIR_REPLAY_SHIFT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    // Another head than the one in assets, with the rules as they are
    let mut kws = match std::env::var("MIMIR_REPLAY_HEAD") {
        Ok(p) => other_head(&base, &p),
        Err(_) => NeuralWakeSpotter::load_default(&base).expect("kws"),
    };
    let mut old_kws = std::env::var("MIMIR_REPLAY_OLD_HEAD").ok().map(|p| other_head(&base, &p));
    let new_only = std::env::var("MIMIR_REPLAY_NEW_ONLY").is_ok();
    let mut vosk = std::env::var("MIMIR_REPLAY_VOSK")
        .ok()
        .map(|_| crate::vosk::VoskWakeSpotter::new(&base, &base.join("models\\vosk-model-small-en-in-0.4")).expect("vosk"));
    for path in paths.split(';').filter(|p| !p.trim().is_empty()) {
        let (raw, sr) = read_wav_ch0(path.trim());
        let mut x = to_16k_like_mimir(&raw, sr);
        if shift > 0 {
            x.splice(0..0, std::iter::repeat(0.0f32).take(shift));
        }
        let chunks: Vec<Vec<f32>> = x.chunks_exact(1280).map(|c| c.to_vec()).collect();
        println!("== {} ({} Hz, {:.1}s)", path, sr, x.len() as f32 / 16000.0);
        for new_rules in [false, true] {
            if new_only && !new_rules {
                continue;
            }
            let k = if new_rules { &mut kws } else { old_kws.as_mut().unwrap_or(&mut kws) };
            let (t, fires) = replay(k, &chunks, new_rules, verbose, vosk.as_mut());
            let tag = if new_rules { "new" } else { "old" };
            let takes = std::env::var("MIMIR_REPLAY_MANIFEST")
                .map(|mf| {
                    let ft: Vec<usize> = fires.iter().map(|&f| f.saturating_sub(shift)).collect();
                    score_manifest(&mf, &ft)
                })
                .unwrap_or_default();
            println!(
                "  [{}] fires={} too_quiet={} vetoed={} unfired(p>=0.30)={} {}",
                tag, t.fires, t.too_quiet, t.vetoed, t.unfired, takes
            );
        }
    }
}

/// Per-take scoring against a training manifest (segs in 16 kHz samples): a take counts as heard when a
/// fire lands between its start and 1.2 s after its end.
fn score_manifest(path: &str, fires: &[usize]) -> String {
    let m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("manifest")).expect("json");
    let segs: Vec<(usize, usize)> = m["segs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s[0].as_u64().unwrap() as usize, s[1].as_u64().unwrap() as usize))
        .collect();
    let ids = |k: &str| -> Vec<usize> {
        m[k].as_array().map(|a| a.iter().map(|v| v.as_u64().unwrap() as usize).collect()).unwrap_or_default()
    };
    let held: std::collections::HashSet<usize> = ids("heldout_pos_ids").into_iter().collect();
    let hit = |id: usize| fires.iter().any(|&f| f >= segs[id].0 && f <= segs[id].1 + 19200);
    let (mut h_all, mut n_all, mut h_ho, mut n_ho) = (0, 0, 0, 0);
    let mut missed = Vec::new();
    for id in ids("pos_ids") {
        let ok = hit(id);
        n_all += 1;
        h_all += ok as usize;
        if held.contains(&id) {
            n_ho += 1;
            h_ho += ok as usize;
        }
        if !ok {
            missed.push(format!("{}", id));
        }
    }
    let neg_fp = ids("neg_ids").into_iter().filter(|&id| hit(id)).count();
    format!("| takes {}/{} (held-out {}/{}), neg firing {}, missed [{}]", h_all, n_all, h_ho, n_ho, neg_fp, missed.join(" "))
}

/// Quiet room at night: "Hey Mimir" and the command sit ~1.9x above a fan floor. Before 12-21 the command never
/// crossed the 2.15x onset, so Mimir said nothing; after a soft wake it must be captured, and noise alone must not be.
#[test]
fn soft_wake_command_capture() {
    use crate::audio::{record_after_wake, record_command_raw_guarded, AfterWake};
    let mut seed = 12345u64;
    let mut gauss = move || {
        // Box-Muller from a small LCG: deterministic, no extra crates
        let mut u = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let (a, b) = (u(), u());
        ((-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()) as f32
    };
    let mut make = |speech: bool| -> Vec<Vec<f32>> {
        let mut out = Vec::new();
        for c in 0..70 {
            let is_sp = speech && (10..29).contains(&c); // 1.5 s of "command" after 0.8 s
            out.push(
                (0..1280)
                    .map(|i| {
                        let n = gauss() * 0.00075;
                        let t = (c * 1280 + i) as f32 / 16000.0;
                        n + if is_sp { 0.00185 * (2.0 * std::f32::consts::PI * 300.0 * t).sin() } else { 0.0 }
                    })
                    .collect(),
            );
        }
        out
    };
    let run = |chunks: Vec<Vec<f32>>, wake: Option<f32>| {
        let (tx, rx) = std::sync::mpsc::sync_channel(200);
        for c in chunks {
            tx.send(c).unwrap();
        }
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0015;
        match wake {
            Some(w) => {
                let after = AfterWake { word: w, before: 0.0015, pre: Vec::new(), around: Default::default(), over: false, tune: &|_| {} };
                record_after_wake(&rx, &mut agc, &after, None).map(|r| r.samples)
            }
            None => record_command_raw_guarded(&rx, &mut agc, 4, 3, None, 8),
        }
    };
    assert!(run(make(true), None).is_none(), "old thresholds should miss this soft command (regression baseline)");
    assert!(run(make(true), Some(0.003)).is_some(), "soft command after a soft wake must be captured");
    assert!(run(make(false), Some(0.003)).is_none(), "fan noise alone after a soft wake must stay 'nothing said'");
    assert!(run(make(true), Some(0.05)).is_none(), "a loud wake keeps the normal thresholds");
}

/// One request from the standby loop to the words. `force`: the wake "fires" at this chunk (a false wake).
#[allow(clippy::type_complexity)]
fn run_request(
    kws: &mut NeuralWakeSpotter,
    vosk: &mut crate::vosk::VoskWakeSpotter,
    chunks: &[Vec<f32>],
    pc_peaks: &[f32],
    force: Option<usize>,
) -> serde_json::Value {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    kws.reset();
    kws.confirm.standard_only = std::env::var("MIMIR_REQ_STANDARD").is_ok();
    let mut agc = SoftMicAgc::new();
    let mut pre_buf: VecDeque<(Vec<f32>, f32)> = VecDeque::new();
    for i in 0..chunks.len() {
        let mut c = chunks[i].clone();
        let (raw_rms, _) = agc.process_for_kws(&mut c);
        if pre_buf.len() >= 30 {
            pre_buf.pop_front();
        }
        pre_buf.push_back((c.clone(), raw_rms));
        let hit = kws.feed(&c, raw_rms >= audio::audible_level(agc.baseline_raw_rms));
        let rule = match (&hit, force) {
            (_, Some(at)) if at == i => "forced",
            (Some(h), None) => h.rule,
            _ => continue,
        };
        if let Some(h) = hit.as_ref().filter(|_| force.is_none()) {
            let max_rms = pre_buf.iter().map(|(_, r)| *r).fold(0.0f32, f32::max);
            if wake_too_quiet(max_rms, agc.baseline_raw_rms, h.peak_prob) {
                return serde_json::json!({"at": i, "rule": h.rule, "stopped": "too quiet"});
            }
            if h.peak_prob < 0.94 {
                let pcm: Vec<f32> = pre_buf.iter().skip(pre_buf.len().saturating_sub(22)).flat_map(|(c, _)| c.iter().copied()).collect();
                let text = vosk.transcribe_offline_f32(&crate::normalize_peak(&pcm)).unwrap_or_default();
                if crate::wake_vetoed(h, &text) {
                    kws.reset();
                    continue;
                }
            }
        }
        if std::env::var("MIMIR_REQ_WAKE_ONLY").is_ok() {
            return serde_json::json!({"at": i, "rule": rule});
        }
        // the microphone, with the echo of the listening tune while it plays
        let chime: Vec<f32> = {
            let x = crate::build_wake_detected_chime();
            let y: Vec<f32> = (0..x.len() * 2 / 3).map(|k| x[k * 3 / 2]).collect();
            let rms = (y.iter().map(|v| v * v).sum::<f32>() / y.len() as f32).sqrt();
            y.iter().map(|v| v / rms * 0.003).collect()
        };
        let (on, started) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        // words being written down take their time: three more chunks, then the microphone waits for them
        let busy = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(0);
        let sent = Arc::new(AtomicUsize::new(0));
        let pc = Arc::new(crate::pcsound::PcSound::start());
        let feeder = {
            let (on, busy, sent, pc) = (on.clone(), busy.clone(), sent.clone(), pc.clone());
            // what the PC plays now is heard by the microphone 0.2 s later
            let pc_peaks = if std::env::var("MIMIR_REQ_NO_PC").is_ok() { &[] } else { pc_peaks };
            let mut peaks = pc_peaks.iter().skip((i + 1) * 4 + 10).copied().collect::<Vec<_>>().into_iter();
            let rest: Vec<Vec<f32>> = chunks[i + 1..].to_vec();
            std::thread::spawn(move || {
                let (mut pos, mut grace) = (0usize, 3usize);
                for mut c in rest {
                    if busy.load(Ordering::SeqCst) > 0 {
                        if grace == 0 {
                            while busy.load(Ordering::SeqCst) > 0 {
                                std::thread::sleep(std::time::Duration::from_millis(2));
                            }
                        } else {
                            grace -= 1;
                        }
                    } else {
                        grace = 3;
                    }
                    if on.load(Ordering::SeqCst) {
                        for (k, v) in c.iter_mut().enumerate() {
                            *v += chime.get(pos + k).copied().unwrap_or(0.0);
                        }
                        pos += c.len();
                    }
                    pc.feed(&peaks.by_ref().take(4).collect::<Vec<_>>());
                    if tx.send(c).is_err() {
                        break;
                    }
                    sent.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let tune = |play: bool| {
            on.store(play, Ordering::SeqCst);
            if play {
                started.store(sent.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
            }
        };
        let early = {
            let busy = busy.clone();
            audio::EarlyEnd {
                transcribe: Arc::new(move |mut clip: Vec<f32>| {
                    busy.fetch_add(1, Ordering::SeqCst);
                    audio::normalize_recording(&mut clip);
                    let wav = audio::floats_to_wav16k(audio::trim_trailing_silence_for_stt(&clip));
                    let r = crate::brain::local_stt(&wav).ok();
                    busy.fetch_sub(1, Ordering::SeqCst);
                    r
                }),
                is_complete: Some(crate::early_complete),
                is_switch: crate::early_switch,
                only_wake: crate::speech::is_only_wake,
                nothing: crate::no_request,
                holds_request: crate::holds_request,
                quick: crate::quick_words,
            }
        };
        let after = audio::AfterWake::new(&pre_buf, rule == crate::kws::RULE_ALONE, &tune);
        let (word, before) = (after.word, after.before);
        let rec = audio::record_after_wake_over(&rx, &mut agc, &after, Some(&early), &pc);
        drop(rx);
        let _ = feeder.join();
        let used = sent.load(Ordering::SeqCst);
        let mut out = serde_json::json!({
            "at": i, "rule": rule, "tune": started.load(Ordering::SeqCst), "used": used, "word": word, "before": before,
        });
        let around = after.around.take();
        let rec = rec.or_else(|| audio::Recording::around_wake(&around, crate::quick_words, crate::holds_request));
        if let Some(r) = rec {
            let raw = r.transcript.clone().unwrap_or_else(|| {
                let wav = audio::floats_to_wav16k(audio::trim_trailing_silence_for_stt(&r.samples));
                crate::brain::local_stt(&wav).unwrap_or_else(|e| format!("({})", e))
            });
            let text = crate::request_in(&raw, r.one_breath);
            let secs = r.samples.len() as f32 / 16000.0;
            let nothing = crate::is_non_command_after_wake(&text, r.samples.len())
                || crate::is_hint_echo(&text)
                || (r.one_breath && crate::speech::is_only_wake(&raw));
            let again = (nothing && !r.one_breath)
                .then(|| audio::Recording::around_wake(&around, crate::quick_words, crate::holds_request))
                .flatten();
            let (text, nothing) = match &again {
                Some(a) => (crate::request_in(a.transcript.as_deref().unwrap_or(""), true), false),
                None => (text, nothing),
            };
            let r = again.unwrap_or(r);
            out["looked_back"] = r.looked_back.into();
            let wake = Some((word, before, 0.0005));
            out["not_you"] = crate::background_sound(&r, wake).or_else(|| crate::sung(r.fits_pc, wake, &text)).into();
            out["fits_pc"] = r.fits_pc.into();
            out["voice"] = r.voice_chunks.into();
            out["secs"] = secs.into();
            out["raw"] = raw.into();
            out["text"] = if nothing { "".into() } else { text.into() };
            out["one_breath"] = r.one_breath.into();
            out["early"] = r.ended_early.into();
            out["ran_out"] = r.ran_out.into();
        }
        return out;
    }
    serde_json::json!({"at": null})
}

#[test]
#[ignore]
fn replay_requests() {
    let base = crate::personal::base();
    let dir = PathBuf::from(std::env::var("MIMIR_REQ_DIR").expect("MIMIR_REQ_DIR"));
    let part = std::env::var("MIMIR_REQ_PART").unwrap_or_else(|_| "0/1".into());
    let (k, n) = part.split_once('/').map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())).unwrap();
    let mut kws = match std::env::var("MIMIR_REQ_HEAD") {
        Ok(p) => other_head(&base, &p),
        Err(_) => NeuralWakeSpotter::load_default(&base).expect("kws"),
    };
    let mut vosk = crate::vosk::VoskWakeSpotter::new(&base, &base.join("models\\vosk-model-small-en-in-0.4")).expect("vosk");
    let cases: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("cases.json")).unwrap()).unwrap();
    for (_, case) in cases.as_array().unwrap().iter().enumerate().filter(|(i, _)| i % n == k) {
        let (raw, sr) = read_wav_ch0(&dir.join(format!("{}.wav", case["name"].as_str().unwrap())).to_string_lossy());
        let x = to_16k_like_mimir(&raw, sr);
        let chunks: Vec<Vec<f32>> = x.chunks_exact(1280).map(|c| c.to_vec()).collect();
        let force = (case["kind"] == "music, false wake").then_some(60);
        // what the PC's level meter would show: the loudest sample of every other 10 ms
        let peaks: Vec<f32> = match std::fs::metadata(dir.join(format!("{}.pc.wav", case["name"].as_str().unwrap()))) {
            Ok(_) => {
                let (p, _) = read_wav_ch0(&dir.join(format!("{}.pc.wav", case["name"].as_str().unwrap())).to_string_lossy());
                p.chunks_exact(320).map(|c| c[160..].iter().fold(0.0f32, |m, v| m.max(v.abs()))).collect()
            }
            Err(_) => Vec::new(),
        };
        let out = run_request(&mut kws, &mut vosk, &chunks, &peaks, force);
        println!("REQ {}", serde_json::json!({"case": case, "got": out}));
    }
}
