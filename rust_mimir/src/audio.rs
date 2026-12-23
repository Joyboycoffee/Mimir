//! Native Windows WASAPI mic capture + WASAPI speaker playback + raw RMS endpointing + Mimir local voice synthesis.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use crate::ear;
use crate::pcsound::{self, PcSound};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn shared_tts_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(300))
            .timeout(Duration::from_secs(8))
            .build()
    })
}

const CREATE_NO_WINDOW: u32 = 0x08000000;

fn add_crystal_note(
    buf: &mut [f32],
    sr: usize,
    start_s: f32,
    freq: f32,
    amp: f32,
    decay_s: f32,
) {
    let start_idx = (start_s * sr as f32) as usize;
    let total = buf.len();
    let attack_samples = (0.016 * sr as f32).max(1.0); // 16ms silky fade-in eliminates any click
    for i in start_idx..total {
        let dt = (i - start_idx) as f32 / sr as f32;
        let k = (i - start_idx) as f32;
        let atk = if k < attack_samples {
            let u = k / attack_samples;
            (u * std::f32::consts::FRAC_PI_2).sin().powi(2)
        } else {
            1.0
        };
        let env = atk * (-dt / decay_s).exp();
        if env < 0.0005 && k >= attack_samples {
            break;
        }
        // Warm Gemini-Live-like crystalline shimmer: fundamental + soft octave + subtle fifth & detune
        let w = 2.0 * std::f32::consts::PI * freq * dt;
        let wave = 0.72 * w.sin()
            + 0.16 * (2.0 * w).sin()
            + 0.07 * (1.5 * w).sin()
            + 0.05 * (w * 1.003).sin();
        buf[i] += wave * amp * env;
    }
}

/// Soothing ascending Gemini-Live-style listening chime (D5 -> A5 crystalline bloom).
#[allow(dead_code)]
pub fn build_gemini_listen_chime() -> Vec<f32> {
    let sr = 44100usize;
    let total = (sr as f32 * 0.34) as usize;
    let mut pcm = vec![0.0f32; total];
    add_crystal_note(&mut pcm, sr, 0.000, 587.33, 0.36, 0.13); // D5 warm bloom
    add_crystal_note(&mut pcm, sr, 0.078, 880.00, 0.44, 0.19); // A5 luminous fifth resolve
    let peak = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    if peak > 1e-4 {
        let s = 0.46 / peak;
        for x in &mut pcm {
            *x *= s;
        }
    }
    pcm
}

/// Matching calming descending chime when listening finishes (A5 -> E5 soft resolve).
#[allow(dead_code)]
pub fn build_gemini_done_chime() -> Vec<f32> {
    let sr = 44100usize;
    let total = (sr as f32 * 0.30) as usize;
    let mut pcm = vec![0.0f32; total];
    add_crystal_note(&mut pcm, sr, 0.000, 880.00, 0.34, 0.11); // A5
    add_crystal_note(&mut pcm, sr, 0.075, 659.25, 0.40, 0.17); // E5 gentle settle
    let peak = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    if peak > 1e-4 {
        let s = 0.40 / peak;
        for x in &mut pcm {
            *x *= s;
        }
    }
    pcm
}

fn load_embedded_pcm_i16(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect()
}

/// Custom wake-word detected tune (24 kHz mono).
pub fn build_wake_detected_chime() -> Vec<f32> {
    load_embedded_pcm_i16(include_bytes!("../assets/wake_detected_24k.pcm"))
}

/// Custom listening-stopped tune (24 kHz mono).
pub fn build_done_detection_chime() -> Vec<f32> {
    load_embedded_pcm_i16(include_bytes!("../assets/done_detection_24k.pcm"))
}

pub fn build_soft_pip() -> Vec<f32> {
    // Keep standby ready-chime under 150ms (< 3 x 80ms speech chunks) so speaker bleed never falsely trips command VAD as "Oh"
    let sr = 44100usize;
    let total = (sr as f32 * 0.145) as usize;
    let mut pcm = vec![0.0f32; total];
    add_crystal_note(&mut pcm, sr, 0.000, 587.33, 0.30, 0.060);
    add_crystal_note(&mut pcm, sr, 0.048, 880.00, 0.34, 0.090);
    let peak = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    if peak > 1e-4 {
        let s = 0.30 / peak;
        for x in &mut pcm {
            *x *= s;
        }
    }
    pcm
}

fn normalize_chime(pcm: &mut [f32], target_peak: f32) {
    let peak = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    if peak > 1e-4 {
        let s = target_peak / peak;
        for x in pcm.iter_mut() {
            *x *= s;
        }
    }
}

/// Page Up long press, microphone OFF: three falling notes (B5 -> F#5 -> B4) settling low, like
/// something powering down. Deliberately unlike the wake tune and the rising "mic on" chime.
pub fn build_mic_off_chime() -> Vec<f32> {
    let sr = 44100usize;
    let mut pcm = vec![0.0f32; (sr as f32 * 0.62) as usize];
    add_crystal_note(&mut pcm, sr, 0.000, 987.77, 0.34, 0.09);
    add_crystal_note(&mut pcm, sr, 0.120, 739.99, 0.36, 0.10);
    add_crystal_note(&mut pcm, sr, 0.240, 493.88, 0.42, 0.20);
    normalize_chime(&mut pcm, 0.42);
    pcm
}

/// Page Up long press again, microphone ON: the same notes rising (B4 -> F#5 -> B5), bright at the end.
pub fn build_mic_on_chime() -> Vec<f32> {
    let sr = 44100usize;
    let mut pcm = vec![0.0f32; (sr as f32 * 0.58) as usize];
    add_crystal_note(&mut pcm, sr, 0.000, 493.88, 0.34, 0.08);
    add_crystal_note(&mut pcm, sr, 0.095, 739.99, 0.36, 0.09);
    add_crystal_note(&mut pcm, sr, 0.190, 987.77, 0.44, 0.22);
    normalize_chime(&mut pcm, 0.42);
    pcm
}

#[allow(dead_code)]
pub fn build_chime_samples(f1: f32, f2: f32) -> Vec<f32> {
    if f1 < f2 {
        build_gemini_listen_chime()
    } else {
        build_gemini_done_chime()
    }
}

#[repr(C)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C)]
struct WaveHdr {
    lp_data: *mut u8,
    dw_buffer_length: u32,
    dw_bytes_recorded: u32,
    dw_user: usize,
    dw_flags: u32,
    dw_loops: u32,
    lp_next: *mut WaveHdr,
    reserved: usize,
}

#[link(name = "winmm")]
extern "system" {
    fn waveOutOpen(
        phwo: *mut isize,
        u_device_id: u32,
        pwfx: *const WaveFormatEx,
        dw_callback: usize,
        dw_instance: usize,
        fdw_open: u32,
    ) -> u32;
    fn waveOutPrepareHeader(hwo: isize, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveOutWrite(hwo: isize, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveOutUnprepareHeader(hwo: isize, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveOutReset(hwo: isize) -> u32;
    fn waveOutClose(hwo: isize) -> u32;
}

/// True while Mimir is speaking a reply (speak_mimir, including its Piper fallback).
static SPEAKING: AtomicBool = AtomicBool::new(false);
/// Set by a Page Up tap or a "Hey Mimir" (`ear`) while Mimir speaks. The reply stops at once, and any further speech
/// this turn is skipped until the next listen takes the cut (take_speech_cut), so Mimir never talks over the user.
static SPEECH_CUT: AtomicBool = AtomicBool::new(false);
/// Tests that cut his speech take turns: there is one `SPEECH_CUT`.
#[cfg(test)]
pub static ONE_TALKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A command is being recorded right now (after the wake word or a Page Up tap).
static RECORDING: AtomicBool = AtomicBool::new(false);
/// Set by a Page Up tap while a command is being recorded: the recording stops and is thrown away.
static RECORD_CANCEL: AtomicBool = AtomicBool::new(false);
/// The last recording ended because of RECORD_CANCEL; the caller takes it with take_record_cancelled.
static RECORD_WAS_CANCELLED: AtomicBool = AtomicBool::new(false);
/// The next Page Up tap keeps this listening open: he was called by name and the request has not begun. The user taps as
/// well when he thinks he was not heard, and that used to throw the listening away (six times on 22 and 23 Dec).
static TAP_KEEPS: AtomicBool = AtomicBool::new(false);
/// Set by such a tap: the listening begins anew.
static RECORD_AFRESH: AtomicBool = AtomicBool::new(false);
/// Tests that record take turns: there is one of each of these marks.
#[cfg(test)]
pub static ONE_RECORDS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What a Page Up tap did to the command that is being recorded.
#[derive(Debug, PartialEq, Eq)]
pub enum Tap {
    /// Nothing is being recorded
    Idle,
    KeptOpen,
    Cancelled,
}

/// Page Up tap while Mimir records a command: right after "Hey Mimir" it means "I am talking to you", later "never mind".
pub fn tap_while_recording() -> Tap {
    if !RECORDING.load(Ordering::SeqCst) {
        return Tap::Idle;
    }
    if TAP_KEEPS.swap(false, Ordering::SeqCst) {
        RECORD_AFRESH.store(true, Ordering::SeqCst);
        return Tap::KeptOpen;
    }
    RECORD_CANCEL.store(true, Ordering::SeqCst);
    Tap::Cancelled
}

/// Whether the last recording was cancelled by a Page Up tap. Clears the mark.
pub fn take_record_cancelled() -> bool {
    RECORD_WAS_CANCELLED.swap(false, Ordering::SeqCst)
}

struct RecordingGuard;
impl Drop for RecordingGuard {
    fn drop(&mut self) {
        RECORDING.store(false, Ordering::SeqCst);
        RECORD_CANCEL.store(false, Ordering::SeqCst);
        TAP_KEEPS.store(false, Ordering::SeqCst);
    }
}

/// Whether Mimir is speaking right now (from making the first sentence to the end of the last).
pub fn is_speaking() -> bool {
    SPEAKING.load(Ordering::SeqCst)
}

/// Page Up tap: if Mimir is speaking, cut the speech short. Returns whether it was speaking.
pub fn cut_speech_if_speaking() -> bool {
    if SPEAKING.load(Ordering::SeqCst) {
        SPEECH_CUT.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}

/// Page Up tap while Mimir is still working out a reply: nothing more is said this turn.
pub fn cut_pending_speech() {
    SPEECH_CUT.store(true, Ordering::SeqCst);
}

/// Whether a Page Up tap cut the speech and no listen has taken that cut yet.
pub fn speech_was_cut() -> bool {
    SPEECH_CUT.load(Ordering::SeqCst)
}

/// Called when a listen starts: whether this listen answers a Page Up speech cut. Clears the cut.
pub fn take_speech_cut() -> bool {
    SPEECH_CUT.swap(false, Ordering::SeqCst)
}

pub(crate) struct SpeakingGuard;

impl SpeakingGuard {
    pub(crate) fn start() -> Self {
        SPEAKING.store(true, Ordering::SeqCst);
        SpeakingGuard
    }
}

impl Drop for SpeakingGuard {
    fn drop(&mut self) {
        SPEAKING.store(false, Ordering::SeqCst);
    }
}

/// Play mono float PCM directly over the default Windows sound device via bounded winmm waveOut.
pub fn play_f32_wasapi(mono_pcm: &[f32], src_sr: u32) -> Result<(), String> {
    play_waveout(mono_pcm, src_sr, None, None)
}

/// Speech playback: like play_f32_wasapi, but stops within a few ms when Page Up or "Hey Mimir" cuts the speech.
/// Chimes keep using play_f32_wasapi, so the listening tune after a cut still plays in full.
/// `named`: Mimir says his own name in it.
fn play_speech(mono_pcm: &[f32], src_sr: u32, named: bool) -> Result<(), String> {
    if speech_was_cut() {
        return Ok(());
    }
    play_waveout(mono_pcm, src_sr, Some(&SPEECH_CUT), Some(named))
}

/// `speech`: this is Mimir's voice (and whether he says his name), so the ear listens for "Hey Mimir" meanwhile.
fn play_waveout(mono_pcm: &[f32], src_sr: u32, stop: Option<&AtomicBool>, speech: Option<bool>) -> Result<(), String> {
    if mono_pcm.is_empty() {
        return Ok(());
    }
    let mut pcm16: Vec<i16> = Vec::with_capacity(mono_pcm.len());
    for &s in mono_pcm {
        pcm16.push((s * 32767.0).clamp(-32768.0, 32767.0) as i16);
    }
    let byte_len = (pcm16.len() * 2) as u32;
    let wfx = WaveFormatEx {
        w_format_tag: 1, // WAVE_FORMAT_PCM
        n_channels: 1,
        n_samples_per_sec: src_sr.max(8000),
        n_avg_bytes_per_sec: src_sr.max(8000) * 2,
        n_block_align: 2,
        w_bits_per_sample: 16,
        cb_size: 0,
    };

    unsafe {
        let mut hwo: isize = 0;
        let rc = waveOutOpen(&mut hwo, u32::MAX, &wfx, 0, 0, 0);
        if rc != 0 || hwo == 0 {
            return Err(format!("waveOutOpen failed with code {}", rc));
        }

        let mut hdr = WaveHdr {
            lp_data: pcm16.as_mut_ptr() as *mut u8,
            dw_buffer_length: byte_len,
            dw_bytes_recorded: 0,
            dw_user: 0,
            dw_flags: 0,
            dw_loops: 0,
            lp_next: std::ptr::null_mut(),
            reserved: 0,
        };
        let hdr_sz = std::mem::size_of::<WaveHdr>() as u32;
        let p_rc = waveOutPrepareHeader(hwo, &mut hdr, hdr_sz);
        if p_rc != 0 {
            waveOutClose(hwo);
            return Err(format!("waveOutPrepareHeader failed ({})", p_rc));
        }

        let w_rc = waveOutWrite(hwo, &mut hdr, hdr_sz);
        if w_rc != 0 {
            waveOutUnprepareHeader(hwo, &mut hdr, hdr_sz);
            waveOutClose(hwo);
            return Err(format!("waveOutWrite failed ({})", w_rc));
        }
        if let Some(named) = speech {
            ear::plays(mono_pcm, src_sr, named);
        }

        let expected_ms = ((mono_pcm.len() as u64 * 1000) / src_sr.max(1) as u64) + 1500;
        let deadline = Instant::now() + Duration::from_millis(expected_ms);
        let mut cut = false;
        while (std::ptr::read_volatile(&hdr.dw_flags) & 1) == 0 && Instant::now() < deadline {
            if stop.is_some_and(|f| f.load(Ordering::SeqCst)) {
                cut = true;
                break;
            }
            if speech.is_some() {
                ear::poll();
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        // Brief tail settle before returning to capture; after a cut, waveOutReset silences it at once
        if !cut {
            std::thread::sleep(Duration::from_millis(15));
        }
        waveOutReset(hwo);
        if cut && speech.is_some() {
            ear::stops();
        }
        waveOutUnprepareHeader(hwo, &mut hdr, hdr_sz);
        waveOutClose(hwo);
    }
    Ok(())
}

/// Fire-and-forget playback on a background thread so chimes never stall speech capture or STT.
pub fn play_f32_wasapi_async(mono_pcm: Vec<f32>, src_sr: u32) {
    std::thread::spawn(move || {
        let _ = play_f32_wasapi(&mono_pcm, src_sr);
    });
}

/// `play_f32_wasapi_async` that stops at once when `hush` is set.
pub fn play_chime_async(mono_pcm: Vec<f32>, src_sr: u32, hush: std::sync::Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let _ = play_waveout(&mono_pcm, src_sr, Some(&hush), None);
    });
}

/// Starts chime playback asynchronously and returns the JoinHandle so processing runs concurrently.
pub fn play_f32_wasapi_handle(mono_pcm: Vec<f32>, src_sr: u32) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = play_f32_wasapi(&mono_pcm, src_sr);
    })
}

pub fn floats_to_wav16k(samples: &[f32]) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = (s * 32767.0).clamp(-32768.0, 32767.0) as i16;
        pcm.extend_from_slice(&clamped.to_le_bytes());
    }
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&32000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);
    wav
}

/// Rewrites words whose standard spelling eSpeak/Piper mispronounces (preserving text logs).
pub fn format_for_speech(text: &str) -> String {
    let cleaned = text
        .replace('\u{2019}', "'")
        .replace('\u{2018}', "'")
        .replace(['\u{201C}', '\u{201D}'], "\"")
        .replace(['\u{2014}', '\u{2013}'], ", ")
        .replace(['\u{2010}', '\u{2011}', '\u{2012}', '\u{2015}'], "-")
        .replace('\u{00A0}', " ");
    let text = cleaned.as_str();
    let mut out = String::with_capacity(text.len() + 8);
    let bytes = text.as_bytes();
    let me = crate::personal::me();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &text[i..];
        let at_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_start && rem.get(..me.len()).is_some_and(|w| w.eq_ignore_ascii_case(me)) {
            let after = bytes.get(i + me.len()).copied();
            if after.map_or(true, |b| !b.is_ascii_alphanumeric()) {
                out.push_str(&crate::personal::get().name_spoken);
                i += me.len();
                continue;
            }
        }
        if at_start && rem.get(..5).is_some_and(|w| w.eq_ignore_ascii_case("mimir")) {
            let after = bytes.get(i + 5).copied();
            if after.map_or(true, |b| !b.is_ascii_alphanumeric()) {
                out.push_str("Mee-meer");
                i += 5;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    // a helpline is dialled digit by digit, and read out that way
    if out.contains(HELPLINE[0].0) {
        out = HELPLINE.iter().fold(out, |t, (written, spoken)| t.replace(written, spoken));
    }
    out
}

/// As written, and as spoken: the voice spells "MANAS" wrong.
const HELPLINE: [(&str, &str); 3] = [("14416", "1 4 4 1 6"), ("112", "1 1 2"), ("Tele-MANAS", "Telly Maanas")];

fn split_tts_chunks(spoken: &str) -> Vec<String> {
    let trimmed = spoken.trim();
    if trimmed.len() <= 75 {
        return vec![trimmed.to_string()];
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let ch = trimmed[i..].chars().next().unwrap();
        // where this letter ends: the Hindi ones are three bytes long
        let end = i + ch.len_utf8();
        let next_is_space = end == bytes.len() || bytes[end].is_ascii_whitespace();
        let piece_len = end - start;
        let rem_len = bytes.len() - end;
        let is_sentence_end = matches!(ch, '.' | '!' | '?' | '।') && next_is_space && piece_len >= 28;
        // Split an overly long opening clause (>95 chars without sentence punctuation) at a comma/semicolon
        // so the first audio chunk starts playing fast while later chunks synthesize in parallel.
        let ahead = &trimmed[start..];
        let near_sentence_end = ahead
            .find(". ")
            .or_else(|| ahead.find("! "))
            .or_else(|| ahead.find("? "))
            .map_or(false, |idx| idx < 95);
        let is_long_first_clause = parts.is_empty()
            && matches!(b, b',' | b';')
            && next_is_space
            && piece_len >= 36
            && rem_len >= 28
            && ahead.len() > 95
            && !near_sentence_end;
        if is_sentence_end || is_long_first_clause {
            let seg = trimmed[start..end].trim();
            if !seg.is_empty() {
                parts.push(seg.to_string());
            }
            start = end;
            while start < bytes.len() && bytes[start].is_ascii_whitespace() {
                start += 1;
            }
            i = start;
            continue;
        }
        i = end;
    }
    if start < trimmed.len() {
        let rem = trimmed[start..].trim();
        if !rem.is_empty() {
            if rem.len() < 22 && !parts.is_empty() {
                if let Some(last) = parts.last_mut() {
                    last.push(' ');
                    last.push_str(rem);
                }
            } else {
                parts.push(rem.to_string());
            }
        }
    }
    if parts.is_empty() {
        vec![trimmed.to_string()]
    } else {
        parts
    }
}

/// `pace`: how fast to say it, when that is not the usual.
fn fetch_tts_pcm(voice_port: u16, spoken_chunk: &str, pace: Option<f32>) -> Option<(Vec<f32>, u32)> {
    let url = format!("http://127.0.0.1:{}/tts", voice_port);
    let mut body = serde_json::json!({"text": spoken_chunk});
    if let Some(p) = pace {
        body["speed"] = serde_json::json!(p);
    }
    let resp = shared_tts_agent()
        .post(&url)
        .set("Content-Type", "application/json")
        .timeout(Duration::from_secs(10))
        .send_json(body)
        .ok()?;
    let sr: u32 = resp
        .header("X-Sample-Rate")
        .and_then(|s| s.parse().ok())
        .unwrap_or(32000);
    let mut raw = Vec::new();
    if resp.into_reader().read_to_end(&mut raw).is_ok() && raw.len() >= 100 {
        let mono: Vec<f32> = raw
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect();
        return Some((mono, sr));
    }
    None
}

pub fn speak_mimir(voice_port: u16, piper_exe: &str, model_onnx: &str, text: &str) -> Result<(), String> {
    speak_mimir_after(voice_port, piper_exe, model_onnx, text, None)
}

/// When the first sound of the last reply came out of the speakers (for the timing line).
static FIRST_AUDIO: Mutex<Option<Instant>> = Mutex::new(None);

/// When the first word of the last reply played, if it has not been asked for yet.
pub fn take_first_audio() -> Option<Instant> {
    FIRST_AUDIO.lock().unwrap().take()
}

/// The words of a sentence as written (the pronunciation fixes undone), for the pill.
fn caption(chunk: &str) -> String {
    let shown = chunk.replace(&crate::personal::get().name_spoken, crate::personal::me()).replace("Mee-meer", "Mimir");
    HELPLINE.iter().fold(shown, |t, (written, spoken)| t.replace(spoken, written))
}

/// Whether Mimir says his own name in this sentence.
fn says_mimir(spoken: &str) -> bool {
    let t = spoken.to_lowercase();
    ["mimir", "mee-meer", "मिमिर", "मीमिर", "मीमीर", "मिमीर"].iter().any(|n| t.contains(n))
}

struct SpeechDone;
impl Drop for SpeechDone {
    fn drop(&mut self) {
        crate::overlay::speech_done();
    }
}

/// Speaks `text`. The voice for it is made while `before` (the done chime) still plays, so the first word
/// follows the chime at once instead of waiting for the voice server after it. Sentences are made in order
/// on one thread and each plays as soon as it is ready; the pill scrolls along with them.
pub fn speak_mimir_after(
    voice_port: u16,
    piper_exe: &str,
    model_onnx: &str,
    text: &str,
    before: Option<std::thread::JoinHandle<()>>,
) -> Result<(), String> {
    let wait_before = |b: Option<std::thread::JoinHandle<()>>| {
        if let Some(h) = b {
            let _ = h.join();
        }
    };
    // After a Page Up cut, the rest of this turn stays quiet: the user is about to talk
    if text.trim().is_empty() || speech_was_cut() {
        wait_before(before);
        return Ok(());
    }
    // Counts as speaking from synthesis on, so a tap while the voice is still being made also cuts it
    let _speaking = SpeakingGuard::start();
    ear::talk_starts();
    let _done = SpeechDone;
    crate::overlay::speech_started(text);
    *FIRST_AUDIO.lock().unwrap() = None;
    let spoken = format_for_speech(text);
    let chunks = split_tts_chunks(&spoken);
    let shown: Vec<String> = chunks.iter().map(|c| caption(c)).collect();
    let (tx, rx) = mpsc::sync_channel::<(usize, Option<(Vec<f32>, u32)>)>(4);
    let to_make = chunks.clone();
    let pace = crate::feel::pace(text);
    std::thread::spawn(move || {
        for (i, ch) in to_make.iter().enumerate() {
            if speech_was_cut() {
                break;
            }
            let pcm = fetch_tts_pcm(voice_port, ch, pace);
            let failed_first = i == 0 && pcm.is_none();
            if tx.send((i, pcm)).is_err() || failed_first {
                break;
            }
        }
    });
    wait_before(before);

    // Short waits instead of a blocking recv, so a cut while the next sentence is still being made counts
    while !speech_was_cut() {
        ear::poll();
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok((i, Some((pcm, sr)))) => {
                {
                    let mut first = FIRST_AUDIO.lock().unwrap();
                    if first.is_none() {
                        *first = Some(Instant::now());
                    }
                }
                crate::overlay::speaking(&shown, i, &pcm, sr);
                play_speech(&pcm, sr, says_mimir(&chunks[i]))?;
            }
            // The voice server failed on the first sentence: Piper says the whole reply
            Ok((0, None)) => {
                crate::overlay::speaking(&[text.to_string()], 0, &[], 0);
                return speak_piper_ryan(piper_exe, model_onnx, text);
            }
            // A later sentence failed: skip it, as before
            Ok((_, None)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

pub fn speak_piper_ryan(piper_exe: &str, model_onnx: &str, text: &str) -> Result<(), String> {
    if text.trim().is_empty() || speech_was_cut() {
        return Ok(());
    }
    let spoken = format_for_speech(text);
    let text = spoken.as_str();
    let mut child = Command::new(piper_exe)
        .args(["--model", model_onnx, "--length_scale", "0.94", "--output-raw"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed spawning piper.exe: {}", e))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
        let _ = stdin.write_all(b"\n");
    }

    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() || out.stdout.len() < 100 {
        return Err(format!("Piper failed status={} bytes={}", out.status, out.stdout.len()));
    }

    let mono: Vec<f32> = out
        .stdout
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect();
    play_speech(&mono, 22050, says_mimir(text))
}

const MIMIR_MIC_BOOST: f32 = 2.0;
const HPF_ALPHA_16K: f32 = 0.961; // ~100 Hz high-pass at 16 kHz to strip fan/desk rumble

/// Strip sub-100Hz rumble, apply 2x clean software boost (only inside Mimir), and produce crisp AGC audio for KWS.
pub struct SoftMicAgc {
    hpf_init: bool,
    hpf_prev_in: f32,
    hpf_prev_out: f32,
    peak_env: f32,
    smooth_gain: f32,
    pub baseline_raw_rms: f32,
}

thread_local! {
    /// How loud the room is while nobody talks, as this thread heard it last
    static ROOM_LEVEL: Cell<f32> = const { Cell::new(0.0006) };
}

pub fn room_level() -> f32 {
    ROOM_LEVEL.with(Cell::get)
}

impl SoftMicAgc {
    pub fn new() -> Self {
        Self {
            hpf_init: false,
            hpf_prev_in: 0.0,
            hpf_prev_out: 0.0,
            peak_env: 0.012,
            smooth_gain: 18.0,
            baseline_raw_rms: 0.0006,
        }
    }

    /// Filters <100Hz noise and applies 2x Mimir-only boost in-place on `raw_clean`, returning `(boosted_rms, agc_for_kws)`.
    pub fn process_for_kws(&mut self, raw_clean: &mut [f32]) -> (f32, Vec<f32>) {
        if raw_clean.is_empty() {
            return (0.0, Vec::new());
        }
        if !self.hpf_init {
            self.hpf_prev_in = raw_clean[0];
            self.hpf_prev_out = 0.0;
            self.hpf_init = true;
        }

        let mut chunk_peak = 0.0f32;
        let mut sum_sq = 0.0f32;
        for x in raw_clean.iter_mut() {
            let hp = HPF_ALPHA_16K * (self.hpf_prev_out + *x - self.hpf_prev_in);
            self.hpf_prev_in = *x;
            self.hpf_prev_out = hp;

            let clean_2x = (hp * MIMIR_MIC_BOOST).clamp(-0.98, 0.98);
            *x = clean_2x;

            let a = clean_2x.abs();
            if a > chunk_peak {
                chunk_peak = a;
            }
            sum_sq += clean_2x * clean_2x;
        }
        let raw_rms = (sum_sq / raw_clean.len() as f32).sqrt();

        // Track ambient baseline ONLY on quiet background chunks
        if raw_rms < (self.baseline_raw_rms * 1.75).max(0.0028) {
            self.baseline_raw_rms =
                (0.985 * self.baseline_raw_rms + 0.015 * raw_rms).clamp(0.00025, 0.0085);
            ROOM_LEVEL.with(|r| r.set(self.baseline_raw_rms));
        }

        let eff_env = chunk_peak.min((raw_rms * 2.8).max(self.baseline_raw_rms * 2.5));
        if eff_env > self.peak_env {
            self.peak_env = 0.45 * self.peak_env + 0.55 * eff_env;
        } else {
            self.peak_env = (0.78 * self.peak_env)
                .max(self.baseline_raw_rms * 2.5)
                .max(0.0025);
        }

        let target_gain = (0.58 / self.peak_env).clamp(1.0, 68.0);
        let alpha_g = if target_gain > self.smooth_gain { 0.55 } else { 0.45 };
        self.smooth_gain = (1.0 - alpha_g) * self.smooth_gain + alpha_g * target_gain;

        let g = self.smooth_gain;
        let boosted = raw_clean.iter().map(|&x| (x * g).clamp(-0.95, 0.95)).collect();
        (raw_rms, boosted)
    }
}

/// Standby gate: a wake hit is dropped when nothing in the last ~2.4 s rose above the room's noise floor.
/// A confident hit (peak >= 0.94) only has to clear the floor by 10%: with a fan or heater running, "Hey Mimir"
/// said from across the room peaks at just 1.1-1.3x the floor, and the old 1.4x rule threw those wakes away.
pub fn wake_too_quiet(max_rms: f32, baseline_raw_rms: f32, peak_prob: f32) -> bool {
    let ratio = if peak_prob >= 0.94 { 1.10 } else { 1.40 };
    max_rms < (baseline_raw_rms * ratio).max(0.00075)
}

/// The level under which `wake_too_quiet` drops every hit: the wake scorer rests while the room stays below it.
pub fn audible_level(baseline_raw_rms: f32) -> f32 {
    (baseline_raw_rms * 1.10).max(0.00075)
}

/// Speech-onset and speech-continue RMS thresholds for the command recorder.
///
/// `wake_rms` is how loud the "Hey Mimir" that opened this listen was (None for Page Up / tray listens). After a
/// soft wake (see `is_soft_wake`) the thresholds drop to 1.3x the room floor: "Hey Mimir" said softly or from bed over
/// a fan sat at 1.5-2.3x the floor in the 12-08/12-15/12-21 logs, the wake fired, and then the command never crossed
/// the normal 2.15x onset, so Mimir declined it as "nothing said". Louder wakes keep the normal thresholds.
pub fn command_thresholds(
    noise_est: f32,
    speech_chunks: usize,
    speech_peak_rms: f32,
    wake_rms: Option<f32>,
) -> (f32, f32) {
    if wake_rms.map_or(false, |w| is_soft_wake(w, noise_est)) {
        let floor = if speech_chunks >= 3 { (speech_peak_rms * 0.14).clamp(0.0009, 0.0045) } else { 0.0009 };
        let onset = (noise_est * 1.3).max(0.0009);
        return (onset, onset.max(floor));
    }
    let onset = (noise_est * 2.15).max(0.00125);
    let voice_floor = if speech_chunks >= 3 {
        (speech_peak_rms * 0.14).clamp(0.00125, 0.0045)
    } else {
        0.00125
    };
    (onset, (noise_est * 2.05).max(voice_floor).max(0.00125))
}

/// True when the wake word was soft for the room: under 2x the normal command onset (about 4.3x the floor).
/// Captures after such a wake use lowered thresholds, so they are capped at 10 s of speech.
pub fn is_soft_wake(wake_rms: f32, noise_est: f32) -> bool {
    wake_rms < (noise_est * 2.15).max(0.00125) * 2.0
}

pub struct MicStream {
    _stream: cpal::Stream,
    pub device_name: String,
    /// Shared with `ear`, which takes the sound while Mimir talks
    pub rx: Rc<mpsc::Receiver<Vec<f32>>>,
}

pub fn open_wasapi_16k() -> Result<MicStream, String> {
    let host = cpal::default_host();
    let mut chosen = None;
    if let Ok(devs) = host.input_devices() {
        for d in devs {
            if let Ok(name) = d.name() {
                if name.to_ascii_lowercase().contains("usb") {
                    chosen = Some(d);
                    break;
                }
            }
        }
    }
    let device = chosen
        .or_else(|| host.default_input_device())
        .ok_or("No audio input device found")?;
    let device_name = device.name().unwrap_or_else(|_| "Default Mic".into());

    let cfg = device.default_input_config().map_err(|e| e.to_string())?;
    let in_sr = cfg.sample_rate().0;
    let channels = cfg.channels() as usize;
    let stream_cfg: cpal::StreamConfig = cfg.clone().into();

    let (tx, rx): (SyncSender<Vec<f32>>, _) = mpsc::sync_channel(96);

    let mut acc_src: Vec<f32> = Vec::with_capacity(4096);
    let mut out_16k: Vec<f32> = Vec::with_capacity(1280);
    let mut phase = 0.0f64;
    let step = in_sr as f64 / 16000.0;

    let mut push_mono = move |mono: &[f32]| {
        if in_sr == 16000 {
            out_16k.extend_from_slice(mono);
        } else if in_sr == 48000 {
            acc_src.extend_from_slice(mono);
            let n = acc_src.len() / 3;
            for i in 0..n {
                let b = i * 3;
                out_16k.push((acc_src[b] + acc_src[b + 1] + acc_src[b + 2]) * (1.0 / 3.0));
            }
            acc_src.drain(0..n * 3);
        } else {
            acc_src.extend_from_slice(mono);
            while (phase as usize) + 1 < acc_src.len() {
                let idx = phase as usize;
                let frac = (phase - idx as f64) as f32;
                out_16k.push(acc_src[idx] * (1.0 - frac) + acc_src[idx + 1] * frac);
                phase += step;
            }
            let drop_n = phase as usize;
            if drop_n > 0 && drop_n < acc_src.len() {
                acc_src.drain(0..drop_n);
                phase -= drop_n as f64;
            }
        }
        while out_16k.len() >= 1280 {
            let chunk: Vec<f32> = out_16k.drain(0..1280).collect();
            let _ = tx.try_send(chunk);
        }
    };

    let err_fn = |err| eprintln!("WASAPI input error: {}", err);
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &stream_cfg,
            move |data: &[f32], _| {
                let mut mono = Vec::with_capacity(data.len() / channels.max(1));
                for frame in data.chunks(channels.max(1)) {
                    mono.push(frame[0]);
                }
                push_mono(&mono);
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            &stream_cfg,
            move |data: &[i16], _| {
                let mut mono = Vec::with_capacity(data.len() / channels.max(1));
                for frame in data.chunks(channels.max(1)) {
                    mono.push(frame[0] as f32 / 32768.0);
                }
                push_mono(&mono);
            },
            err_fn,
            None,
        ),
        other => return Err(format!("Unsupported input format: {:?}", other)),
    }
    .map_err(|e| e.to_string())?;

    stream.play().map_err(|e| e.to_string())?;
    Ok(MicStream {
        _stream: stream,
        device_name,
        rx: Rc::new(rx),
    })
}

/// Throws away what the microphone heard while Mimir was talking. With the ear on, it is listened to instead.
pub fn drain_mic(rx: &mpsc::Receiver<Vec<f32>>, dur: Duration) {
    if ear::goes_on() {
        return;
    }
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if rx.recv_timeout(Duration::from_millis(20)).is_err() {
            break;
        }
    }
    while rx.try_recv().is_ok() {}
}

/// Filters out accidental residual self-echo from speakers right after Mimir speaks.
pub fn is_self_echo(stt_text: &str, last_reply: &str) -> bool {
    let norm = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| w.to_ascii_lowercase())
            .collect()
    };
    let stt_words = norm(stt_text);
    let reply_words = norm(last_reply);
    if stt_words.len() < 3 || reply_words.is_empty() {
        return false;
    }
    let stt_lower = stt_text.to_ascii_lowercase();
    for ctrl in ["mimir", "turn off", "exit advanced", "stop listening", "good night"] {
        if stt_lower.contains(ctrl) {
            return false;
        }
    }
    let matched = stt_words.iter().filter(|w| reply_words.contains(w)).count();
    matched >= 3 && matched * 4 >= stt_words.len() * 3
}

/// Capture command using RAW RMS against real room baseline, then peak-normalize once at the end.
/// Waits up to 2.0s for speech to begin and requires 2.0s (25 x 80ms chunks) of trailing silence before processing.
#[cfg(test)]
pub fn record_command_raw(rx: &mpsc::Receiver<Vec<f32>>, agc: &mut SoftMicAgc) -> Option<Vec<f32>> {
    record_command_raw_opts(rx, agc, 2, 3, None)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn record_command_raw_opts(
    rx: &mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    wait_secs: u64,
    min_speech_chunks: usize,
    keep_active: Option<&AtomicBool>,
) -> Option<Vec<f32>> {
    record_command_raw_guarded(rx, agc, wait_secs, min_speech_chunks, keep_active, 0)
}

/// Captures user speech while guarding the initial `echo_guard_chunks` against speaker-chime acoustic bleed
/// (preroll keeps early voice intact, while onset waits until past chime echo or strong near-field voice).
#[cfg_attr(not(test), allow(dead_code))]
pub fn record_command_raw_guarded(
    rx: &mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    wait_secs: u64,
    min_speech_chunks: usize,
    keep_active: Option<&AtomicBool>,
    echo_guard_chunks: usize,
) -> Option<Vec<f32>> {
    record_command_core(rx, agc, wait_secs, min_speech_chunks, keep_active, echo_guard_chunks, None, None, &PcSound::start())
        .map(|r| r.samples)
}

/// `record_command_raw_guarded` that writes the words down during pauses (see `EarlyEnd`).
pub fn record_command_raw_guarded_early(
    rx: &mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    wait_secs: u64,
    min_speech_chunks: usize,
    keep_active: Option<&AtomicBool>,
    echo_guard_chunks: usize,
    early: Option<&EarlyEnd>,
) -> Option<Recording> {
    record_command_core(rx, agc, wait_secs, min_speech_chunks, keep_active, echo_guard_chunks, None, early, &PcSound::start())
}

/// The listen that follows a "Hey Mimir": waits 4 s for the command (see `AfterWake`).
pub fn record_after_wake(
    rx: &mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    wake: &AfterWake,
    early: Option<&EarlyEnd>,
) -> Option<Recording> {
    record_after_wake_over(rx, agc, wake, early, &PcSound::start())
}

/// `record_after_wake` with a given picture of what the PC plays (the replay test makes its own).
pub fn record_after_wake_over(
    rx: &mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    wake: &AfterWake,
    early: Option<&EarlyEnd>,
    pc: &PcSound,
) -> Option<Recording> {
    record_command_core(rx, agc, 4, 3, None, CHIME_CHUNKS, Some(wake), early, pc)
}

/// The listening tune (0.66 s) can be heard by the microphone for this many 80 ms chunks.
pub const CHIME_CHUNKS: usize = 8;
/// This many chunks as loud as the wake word after it fired: more than the end of the word, so the command
/// follows in the same breath.
const ONE_BREATH_CHUNKS: usize = 6;

/// What the listen after "Hey Mimir" knows about the wake word. The wake mostly fires while the word is still
/// ending (0.17 s before its end on average), and the command may follow in the same breath. So the tune waits
/// until the word is over; when the voice just goes on there is no tune over the command, and the recording
/// starts with the wake word itself, so no syllable is lost.
pub struct AfterWake<'a> {
    /// Loudness (raw RMS) of the word, and of the room or the music before it
    pub word: f32,
    pub before: f32,
    /// The last 1.6 s before the wake fired
    pub pre: Vec<f32>,
    /// `pre` and the 2.9 s after it, for a look back when nothing more is said: the command may have been in the
    /// same breath, with the tune or a song over it
    pub around: std::cell::RefCell<Vec<f32>>,
    /// The wake fired after a pause already (the "alone" rule)
    pub over: bool,
    /// Starts the listening tune (true) or cuts it short (false)
    pub tune: &'a dyn Fn(bool),
}

impl<'a> AfterWake<'a> {
    /// From the standby loop's last 30 chunks (audio and raw RMS, newest last).
    pub fn new(chunks: &VecDeque<(Vec<f32>, f32)>, over: bool, tune: &'a dyn Fn(bool)) -> Self {
        let n = chunks.len();
        let word = chunks.iter().skip(n.saturating_sub(10)).map(|(_, r)| *r).fold(0.0f32, f32::max);
        // the middle one of the 1.3 s before the word: the level of a song, not of its loudest beat
        let mut earlier: Vec<f32> = chunks.iter().take(n.saturating_sub(14)).map(|(_, r)| *r).collect();
        earlier.sort_by(f32::total_cmp);
        let before = earlier.get(earlier.len() / 2).copied().unwrap_or(0.0);
        let pre: Vec<f32> = chunks.iter().skip(n.saturating_sub(20)).flat_map(|(c, _)| c.iter().copied()).collect();
        AfterWake { word, before, around: std::cell::RefCell::new(pre.clone()), pre, over, tune }
    }

    fn keep(&self, chunk: &[f32]) {
        let mut a = self.around.borrow_mut();
        if a.len() < self.pre.len() + 36 * 1280 {
            a.extend_from_slice(chunk);
        }
    }

    /// Below this the wake word is over: 12 dB under it, or back at the sound before it.
    fn end_level(&self, noise: f32) -> f32 {
        (self.word * 0.25).max(self.before * 1.8).max(noise * 1.3)
    }

    /// With a song, a film or other people in the room, the command has to stand out the way the wake word did,
    /// or the song itself would start the recording and keep it going. 0 when there is no such sound.
    fn backdrop(&self, noise: f32) -> f32 {
        let rise = self.word / self.before.max(1e-5);
        if self.before > noise * 2.0 && rise >= 2.0 {
            self.before * rise.powf(BACKDROP_SHARE)
        } else {
            0.0
        }
    }
}

/// Where between the song (0) and the wake word (1) the command starts to count, in dB.
const BACKDROP_SHARE: f32 = 0.45;

/// Writing the words down during a pause, so they are ready when the recording ends, and ending a short
/// whole command ("scroll down", "yes") at a 0.8 s pause instead of waiting out the full 2 s.
pub struct EarlyEnd {
    /// Writes down a copy of the recording so far (as recorded, not yet normalised); "" when there are no words
    /// in it, None when it could not be written down. Runs on its own thread.
    pub transcribe: std::sync::Arc<dyn Fn(Vec<f32>) -> Option<String> + Send + Sync>,
    /// Whether the words are a whole command, so the recording can stop at this pause. The flag: the recording
    /// starts with the wake word. None: never early.
    pub is_complete: Option<fn(&str, bool) -> bool>,
    /// Whether the words switch a light or a fan: whole, but "after five minutes" may still follow, so the recording
    /// waits a little longer (SWITCH_PAUSE_CHUNKS)
    pub is_switch: fn(&str, bool) -> bool,
    /// Whether the words are just the wake word, so the command is still to come
    pub only_wake: fn(&str) -> bool,
    /// Whether there is no request in the words ("So ...", a cough): the wait for one goes on
    pub nothing: fn(&str) -> bool,
    /// Whether the words around a wake word hold a request, when nothing more was said after the tune
    pub holds_request: fn(&str) -> bool,
    /// A quick look with the speech-to-text on this PC, for "Hey Mimir, stop" (None: not running)
    pub quick: fn(Vec<f32>) -> Option<String>,
}

pub struct Recording {
    pub samples: Vec<f32>,
    /// The words, when a transcription made during the last pause covers everything that was said
    pub transcript: Option<String>,
    /// Stopped at a short pause because the words were a whole command
    pub ended_early: bool,
    /// "Hey Mimir, ..." in one breath: the recording starts with the wake word
    pub one_breath: bool,
    /// Nothing was said after the tune, and the request was found around the wake word
    pub looked_back: bool,
    /// No pause until the time limit: a long story, or a song or film that kept the recording going
    pub ran_out: bool,
    /// How well the recording follows what this PC was playing, 0 to 1, and how many 80 ms chunks were louder
    /// than that, so the user's voice (see `pcsound`)
    pub fits_pc: f32,
    pub voice_chunks: usize,
    /// How long the recording ran on after the last speech
    pub tail: Duration,
}

impl Recording {
    /// Nothing was said after the wake word: a request in the seconds around it, if there is one.
    pub fn around_wake(clip: &[f32], words_in: fn(Vec<f32>) -> Option<String>, holds_request: fn(&str) -> bool) -> Option<Self> {
        let words = words_in(clip.to_vec()).filter(|w| holds_request(w))?;
        let mut samples = clip.to_vec();
        normalize_recording(&mut samples);
        Some(Recording {
            samples,
            transcript: Some(words),
            ended_early: false,
            one_breath: true,
            looked_back: true,
            ran_out: false,
            fits_pc: 0.0,
            voice_chunks: 0,
            tail: Duration::ZERO,
        })
    }

    /// The microphone heard the PC's own song or video, not the user.
    pub fn is_pc_sound(&self) -> bool {
        self.fits_pc >= 0.86 || (self.fits_pc >= 0.75 && self.voice_chunks <= 5)
    }
}

/// Silence (80 ms chunks) after which the words so far are written down: 0.8 s.
const EARLY_PAUSE_CHUNKS: usize = 10;
/// Silence after "Turn on the tube light" that ends the recording: 1.2 s.
const SWITCH_PAUSE_CHUNKS: usize = 15;
/// Silence that ends a recording: 2.0 s (the user's choice).
const END_PAUSE_CHUNKS: usize = 25;
/// Quiet after the wake word before the tune plays: 0.24 s, longer than the gap in "Hey Mimir, stop".
const TUNE_AFTER_CHUNKS: usize = 3;
/// This much voice after the wake fired may be a short command ("stop"), so its words are looked at first.
const SHORT_COMMAND_CHUNKS: usize = 3;
/// The tune waits for that look until the pause is 0.64 s long.
const QUICK_LOOK_CHUNKS: usize = 8;
/// A recording may take a minute while the end of it can be heard: two long questions were cut off after 16 s on 23 Dec.
/// 16 s stay the most when the room was loud before the wake word (a film may never pause), and when there was not even a
/// pause for breath.
const LONG_RECORDING_MS: u64 = 60_000;
const BREATH_CHUNKS: usize = 3;
/// After "So ..." or a cough the wait for the request goes on for at least this long, twice at the most.
const GO_ON_MS: u64 = 3000;

/// The peak normalisation every recording gets before it is transcribed (quiet USB mic speech made loud).
pub fn normalize_recording(samples: &mut [f32]) {
    let max_peak = samples.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    if max_peak > 0.0003 {
        let scale = (0.70 / max_peak).clamp(1.0, 80.0);
        for s in samples.iter_mut() {
            *s = (*s * scale).clamp(-0.98, 0.98);
        }
    }
}

/// Runs `f` on its own thread; the answer arrives in the channel.
fn in_background<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}

#[allow(clippy::too_many_arguments)]
fn record_command_core(
    rx: &mpsc::Receiver<Vec<f32>>,
    agc: &mut SoftMicAgc,
    wait_secs: u64,
    min_speech_chunks: usize,
    keep_active: Option<&AtomicBool>,
    echo_guard_chunks: usize,
    wake: Option<&AfterWake>,
    early: Option<&EarlyEnd>,
    pc: &PcSound,
) -> Option<Recording> {
    let mut recorded: Vec<f32> = Vec::with_capacity(16000 * 6);
    // writing the words down during pauses: the one in flight, the newest result, and the last speech each
    // covers (`mark`; more speech since then makes them stale)
    let mut pending: Option<(mpsc::Receiver<Option<String>>, usize)> = None;
    let mut ready: Option<(String, usize)> = None;
    let mut snap_at: Option<usize> = None;
    let mut attempts = 0usize;
    let mut ended_early = false;
    let mut speech_started = false;
    let mut speech_chunks = 0usize;
    let mut silence_chunks = 0usize;
    let mut resume_streak = 0usize;
    let mut chunk_idx = 0usize;
    let mut noise_est = agc.baseline_raw_rms.clamp(0.00025, 0.0085);
    let mut speech_peak_rms = 0.0f32;
    // time is counted in audio, not on the clock, so a backlog in the microphone queue changes nothing
    let mut now_ms = 0u64;
    let mut wait_until = wait_secs * 1000;
    let short_limit = (wait_secs + 12) * 1000;
    let (mut hard_limit, mut long_limit) = (short_limit, LONG_RECORDING_MS);
    let calm = wake.map_or(true, |w| w.before <= noise_est * 2.5);
    let mut longest_pause = 0usize;
    let max_preroll_samples = ((echo_guard_chunks + 3) * 1280).max(3840);
    let trim_preroll_samples = ((echo_guard_chunks + 2) * 1280).max(2560);
    RECORD_CANCEL.store(false, Ordering::SeqCst);
    RECORD_WAS_CANCELLED.store(false, Ordering::SeqCst);
    RECORD_AFRESH.store(false, Ordering::SeqCst);
    TAP_KEEPS.store(wake.is_some(), Ordering::SeqCst);
    RECORDING.store(true, Ordering::SeqCst);
    let _recording = RecordingGuard;
    let wake_rms = wake.map(|w| w.word);
    let soft_wake = wake_rms.map_or(false, |w| is_soft_wake(w, noise_est));
    let backdrop = wake.map_or(0.0, |w| w.backdrop(noise_est));
    let mut onset_len = 0usize;
    // The tune can be heard until this chunk, and when it began
    let mut guard_until = echo_guard_chunks;
    let mut tune_at: Option<usize> = None;
    // While the wake word is still ending: chunks as loud as the word, and quiet ones in a row
    let mut in_word = wake.is_some();
    let (mut word_loud, mut word_quiet) = (0usize, if wake.map_or(false, |w| w.over) { TUNE_AFTER_CHUNKS } else { 0 });
    let mut quick: Option<mpsc::Receiver<Option<String>>> = None;
    let mut one_breath = false;
    let mut over_tune = 0usize;
    // The PC's own sound: the microphone's levels so far, and whether the voice is told apart from it now
    let mut mic20: Vec<f32> = Vec::with_capacity(1200);
    let (mut fits_pc, mut voice_chunks, mut over_pc) = (0.0f32, 0usize, false);
    // The voice counts from here: the wake word before the tune is not the command
    let mut voice_from = 0usize;
    let (mut looked_back, mut found_around) = (false, false);
    // The wait for the request goes on, for at least so many more ms
    let mut go_on: Option<u64> = None;
    let (mut went_on, mut tapped) = (0usize, false);

    while now_ms < hard_limit {
        if RECORD_CANCEL.swap(false, Ordering::SeqCst) {
            RECORD_WAS_CANCELLED.store(true, Ordering::SeqCst);
            return None;
        }
        let tap = RECORD_AFRESH.swap(false, Ordering::SeqCst);
        if tap {
            // Page Up right after "Hey Mimir": the tune and the wait for the request begin anew
            (go_on, tapped) = (Some(wait_secs * 1000), true);
        }
        if let Some(more) = go_on.take() {
            if std::mem::take(&mut in_word) {
                quick = None;
            }
            (one_breath, speech_started, speech_peak_rms) = (false, false, 0.0);
            (speech_chunks, silence_chunks, resume_streak, attempts, onset_len) = (0, 0, 0, 0, 0);
            (pending, ready, snap_at) = (None, None, None);
            recorded.drain(0..recorded.len().saturating_sub(1280));
            voice_from = mic20.len() / 4;
            (wait_until, hard_limit, long_limit) = (wait_until.max(now_ms + more), now_ms + short_limit, now_ms + LONG_RECORDING_MS);
            TAP_KEEPS.store(wake.is_some() && !tapped, Ordering::SeqCst);
            if let Some(w) = wake.filter(|_| tap && tune_at.map_or(true, |at| chunk_idx > at + echo_guard_chunks)) {
                (w.tune)(true);
                tune_at = Some(chunk_idx);
                guard_until = chunk_idx + echo_guard_chunks;
            }
        }
        if !speech_started && keep_active.map_or(false, |b| !b.load(Ordering::Relaxed)) {
            return None;
        }
        if let Some(w) = wake.filter(|_| in_word && word_quiet >= TUNE_AFTER_CHUNKS) {
            // The word is over and a pause follows. "Hey Mimir, stop" is done already; else the tune, then the
            // command
            let look = quick.as_ref().map(|q| q.try_recv());
            let still_looking = matches!(look, Some(Err(mpsc::TryRecvError::Empty))) && word_quiet < QUICK_LOOK_CHUNKS;
            let words = look.and_then(|l| l.ok()).flatten();
            if let Some(words) = words.filter(|t| early.and_then(|e| e.is_complete).is_some_and(|f| f(t, true))) {
                recorded.splice(0..0, w.pre.iter().copied());
                (one_breath, ended_early) = (true, true);
                speech_chunks = word_loud.max(min_speech_chunks);
                silence_chunks = word_quiet;
                ready = Some((words, usize::MAX));
                break;
            }
            if !still_looking {
                in_word = false;
                quick = None;
                (w.tune)(true);
                tune_at = Some(chunk_idx);
                guard_until = chunk_idx + echo_guard_chunks;
                wait_until = now_ms + wait_secs * 1000;
                voice_from = mic20.len() / 4;
                let keep = recorded.len().saturating_sub(1280);
                recorded.drain(0..keep);
            }
        }
        let mut raw_chunk = match ear::next_chunk(rx, Duration::from_millis(200)) {
            Ok(c) => c,
            Err(_) => {
                now_ms += 200;
                if !speech_started && now_ms >= wait_until {
                    return None;
                }
                continue;
            }
        };
        now_ms += 80;

        let (raw_rms, _) = agc.process_for_kws(&mut raw_chunk);
        crate::overlay::mic_chunk(&raw_chunk, noise_est);
        mic20.extend(pcsound::mic_levels(&raw_chunk));
        if let Some(w) = wake {
            w.keep(&raw_chunk);
        }
        if let Some(w) = wake.filter(|_| in_word) {
            chunk_idx += 1;
            recorded.extend_from_slice(&raw_chunk);
            if raw_rms < w.end_level(noise_est) {
                word_quiet += 1;
            } else {
                word_quiet = 0;
                word_loud += 1;
                quick = None;
                speech_peak_rms = speech_peak_rms.max(raw_rms);
            }
            if word_quiet == 1 && word_loud >= SHORT_COMMAND_CHUNKS {
                if let Some(e) = early.filter(|e| e.is_complete.is_some()) {
                    let clip: Vec<f32> = w.pre.iter().chain(recorded.iter()).copied().collect();
                    let f = e.quick;
                    quick = Some(in_background(move || f(clip)));
                }
            }
            if word_loud >= ONE_BREATH_CHUNKS {
                in_word = false;
                one_breath = true;
                speech_started = true;
                speech_chunks = word_loud;
                recorded.splice(0..0, w.pre.iter().copied());
            }
            continue;
        }

        // Nothing for a second after the tune, or only a syllable: was the request in the same breath as the wake word?
        let said_little = !one_breath && (!speech_started || (speech_chunks <= 5 && silence_chunks >= EARLY_PAUSE_CHUNKS));
        if let (Some(w), Some(e)) = (wake.filter(|_| said_little), early.filter(|e| e.is_complete.is_some())) {
            if !looked_back && chunk_idx >= guard_until + 5 {
                looked_back = true;
                let (clip, f) = (w.around.borrow().clone(), e.quick);
                quick = Some(in_background(move || f(clip)));
            }
            if let Some(Ok(Some(words))) = quick.as_ref().map(|q| q.try_recv()) {
                if (e.holds_request)(&words) {
                    recorded = w.around.borrow().clone();
                    (one_breath, ended_early, found_around) = (true, true, true);
                    (speech_chunks, over_pc) = (min_speech_chunks, false);
                    ready = Some((words, usize::MAX));
                    break;
                }
            }
        }

        // Over a song or a video from this PC, only what is louder than that sound explains counts as speech
        let judged = pc.judge(&mic20);
        fits_pc = judged.as_ref().map_or(0.0, |j| j.fits);
        let judged = judged.filter(|j| j.fits >= pcsound::HEARS_PC);
        if over_pc != judged.is_some() {
            over_pc = judged.is_some();
            (pending, ready, snap_at) = (None, None, None);
        }
        let mut quiet_for = 0usize;
        if let Some(j) = &judged {
            voice_chunks = j.voice_chunks(voice_from);
            quiet_for = j.quiet_for(voice_from);
            if speech_started && voice_chunks < min_speech_chunks {
                // so far it was only the song: still waiting for the command
                speech_started = false;
                one_breath = false;
                silence_chunks = 0;
            }
        }

        let (onset_std, continue_std) = command_thresholds(noise_est, speech_chunks, speech_peak_rms, wake_rms);
        let (onset_thresh, continue_thresh) = (onset_std.max(backdrop), continue_std.max(backdrop));
        let thresh = if speech_started { continue_thresh } else { onset_thresh };

        if !speech_started && raw_rms < onset_std * 1.35 && chunk_idx >= guard_until {
            noise_est = (0.88 * noise_est + 0.12 * raw_rms).clamp(0.00025, 0.0085);
        }

        let is_speech = match &judged {
            Some(_) => quiet_for == 0 && raw_rms > onset_std.min(thresh),
            None => raw_rms > thresh,
        };
        let strong = raw_rms >= (noise_est * 8.0).max(0.0115);
        let allow_onset = chunk_idx >= guard_until || strong;
        if let Some(w) = wake.filter(|_| chunk_idx < guard_until) {
            // the command starts while the tune still plays: the tune stops
            over_tune = if strong && raw_rms >= w.word * 0.5 { over_tune + 1 } else { 0 };
            if over_tune == 2 {
                (w.tune)(false);
            }
        }
        chunk_idx = chunk_idx.saturating_add(1);

        if !speech_started && (!is_speech || !allow_onset) {
            // over a song the voice is recognised a little late: keep more of what came before
            let (most, trimmed) = if over_pc { (16000, 14720) } else { (max_preroll_samples, trim_preroll_samples) };
            if recorded.len() >= most {
                let keep_from = recorded.len().saturating_sub(trimmed);
                recorded.drain(0..keep_from);
            }
            recorded.extend_from_slice(&raw_chunk);
            if now_ms >= wait_until {
                return None;
            }
            continue;
        }

        recorded.extend_from_slice(&raw_chunk);
        if is_speech {
            speech_peak_rms = speech_peak_rms.max(raw_rms);
            if !speech_started {
                speech_started = true;
                onset_len = recorded.len();
                speech_chunks += 1;
                silence_chunks = 0;
                resume_streak = 0;
            } else if silence_chunks == 0 {
                speech_chunks += 1;
            } else {
                // Ignore isolated 80ms clicks/breaths during the 2.00s silence tail;
                // only sustained resumed speech (>=160ms) or a clear strong syllable resets silence.
                resume_streak += 1;
                if resume_streak >= 2 || raw_rms >= continue_thresh * 1.90 {
                    speech_chunks += resume_streak;
                    silence_chunks = 0;
                    resume_streak = 0;
                }
            }
        } else if speech_started {
            resume_streak = 0;
            if raw_rms < continue_std * 0.90 {
                noise_est = (0.94 * noise_est + 0.06 * raw_rms).clamp(0.00025, 0.0085);
            }
            silence_chunks += 1;
            // User-required 2.00s (25 x 80ms chunks) of trailing silence before processing
            if silence_chunks >= END_PAUSE_CHUNKS {
                if speech_chunks < min_speech_chunks && now_ms < wait_until {
                    // only a click or a breath: the request is still to come
                    go_on = Some(0);
                    continue;
                }
                break;
            }
        }
        if judged.is_some() && speech_started {
            // the song goes on after the command: the pause counts from the user's last word
            silence_chunks = quiet_for;
            if quiet_for >= END_PAUSE_CHUNKS {
                break;
            }
        }
        // the request has begun (more than the end of a slow "Hey Mimir"): from here on a tap means "never mind"
        if speech_started && speech_chunks >= min_speech_chunks && !(one_breath && speech_chunks <= ONE_BREATH_CHUNKS + 2) {
            TAP_KEEPS.store(false, Ordering::SeqCst);
        }
        longest_pause = longest_pause.max(silence_chunks);
        // the same noise again and again is no long question
        let only_noise = || early.is_some_and(|e| ready.as_ref().is_some_and(|(w, _)| (e.nothing)(w)));
        if now_ms >= hard_limit && hard_limit < long_limit && calm && speech_started && longest_pause >= BREATH_CHUNKS && !only_noise() {
            hard_limit = long_limit;
        }
        if soft_wake && speech_started && recorded.len() >= onset_len + 16000 * 10 {
            break;
        }

        // The last speech, as a number that only grows while the user goes on talking
        let mark = if judged.is_some() { mic20.len() / 4 - quiet_for } else { speech_chunks };
        if let Some(e) = early {
            if let Some((rx_t, at)) = &pending {
                match rx_t.try_recv() {
                    Ok(words) => {
                        if let Some(w) = words {
                            ready = Some((w, *at));
                        }
                        pending = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => pending = None,
                }
            }
            if speech_started && silence_chunks >= EARLY_PAUSE_CHUNKS && resume_streak == 0 {
                let fresh = ready.as_ref().map_or(false, |(_, at)| *at >= mark);
                if !fresh
                    && pending.is_none()
                    && snap_at.map_or(true, |at| at < mark)
                    && attempts < 3
                    && (3..=150).contains(&speech_chunks)
                {
                    attempts += 1;
                    snap_at = Some(mark);
                    let copy = without_song_tail(&recorded, over_pc, silence_chunks).to_vec();
                    let f = e.transcribe.clone();
                    pending = Some((in_background(move || f(copy)), mark));
                }
                if let Some((words, _)) = ready.as_ref().filter(|(_, at)| *at >= mark) {
                    let whole = e.is_complete.is_some_and(|complete| {
                        complete(words, one_breath) || (silence_chunks >= SWITCH_PAUSE_CHUNKS && (e.is_switch)(words, one_breath))
                    });
                    if whole {
                        ended_early = true;
                        break;
                    }
                    if !one_breath && went_on < 2 && (e.nothing)(words) {
                        crate::log(&format!("No request yet ('{}'), still listening", words.trim()));
                        went_on += 1;
                        go_on = Some(GO_ON_MS);
                        continue;
                    }
                    // the wake word just ended slowly and nothing followed it: the tune, then the command
                    if one_breath && speech_chunks <= ONE_BREATH_CHUNKS + 2 && (e.only_wake)(words) {
                        one_breath = false;
                        in_word = true;
                        word_quiet = TUNE_AFTER_CHUNKS;
                        speech_started = false;
                        (speech_chunks, silence_chunks, attempts) = (0, 0, 0);
                        speech_peak_rms = 0.0;
                        (ready, snap_at) = (None, None);
                        recorded.clear();
                    }
                }
            }
        }
    }

    if speech_chunks < min_speech_chunks || (over_pc && voice_chunks < min_speech_chunks) {
        return None;
    }

    // The words written down during the last pause, if nothing was said after it
    let mark = if over_pc { mic20.len() / 4 - silence_chunks.min(mic20.len() / 4) } else { speech_chunks };
    let mut transcript = match ready.take() {
        Some((w, at)) if at >= mark => Some(w),
        _ => None,
    };
    if transcript.is_none() && !ended_early {
        if let Some((rx_t, at)) = pending.take() {
            if at >= mark {
                if let Ok(Some(w)) = rx_t.recv_timeout(Duration::from_millis(600)) {
                    transcript = Some(w);
                }
            }
        }
    }

    let keep = without_song_tail(&recorded, over_pc, silence_chunks).len();
    recorded.truncate(keep);
    // Whole-clip peak normalization so quiet USB mic speech sounds loud & crystal clear to Whisper
    normalize_recording(&mut recorded);
    Some(Recording {
        samples: recorded,
        transcript,
        ended_early,
        one_breath,
        looked_back: found_around,
        ran_out: now_ms >= hard_limit,
        fits_pc,
        voice_chunks,
        tail: Duration::from_millis(silence_chunks as u64 * 80),
    })
}

/// A recording made over a song, without the song that went on after the user's last word (0.3 s stay).
fn without_song_tail(recorded: &[f32], over_pc: bool, quiet_chunks: usize) -> &[f32] {
    let cut = if over_pc { quiet_chunks.saturating_sub(4) * 1280 } else { 0 };
    &recorded[..recorded.len().saturating_sub(cut).max(recorded.len().min(12800))]
}

/// After waiting the full 2.00s end-of-speech window, trim trailing silent chunks down to ~240ms
/// so STT uploads less audio, transcribes faster, and avoids trailing-silence hallucinations.
pub fn trim_trailing_silence_for_stt(samples: &[f32]) -> &[f32] {
    if samples.len() <= 16000 {
        return samples;
    }
    let peak = samples.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    let speech_gate = (peak * 0.052).clamp(0.012, 0.045);
    let strong_gate = (peak * 0.10).max(speech_gate);
    let chunk_sz = 1280usize; // 80ms @ 16kHz
    let chunk_rms = |start: usize| -> f32 {
        let end = (start + chunk_sz).min(samples.len());
        let slice = &samples[start..end];
        (slice.iter().map(|&x| x * x).sum::<f32>() / slice.len() as f32).sqrt()
    };
    let n_chunks = (samples.len() + chunk_sz - 1) / chunk_sz;
    for ci in (0..n_chunks).rev() {
        let rms = chunk_rms(ci * chunk_sz);
        if rms <= speech_gate {
            continue;
        }
        // Ignore a lone weak 80ms bump in the silent tail; real speech tails either stay
        // above speech_gate for 2+ adjacent chunks or exceed strong_gate.
        let adj_active = (ci > 0 && chunk_rms((ci - 1) * chunk_sz) > speech_gate)
            || (ci + 1 < n_chunks && chunk_rms((ci + 1) * chunk_sz) > speech_gate);
        if rms > strong_gate || adj_active {
            let end = ((ci + 1) * chunk_sz).min(samples.len());
            let trimmed_end = (end + 4 * chunk_sz).min(samples.len());
            if trimmed_end >= 4800 {
                return &samples[..trimmed_end];
            }
            break;
        }
    }
    samples
}

#[cfg(test)]
mod tests {
    use super::PcSound;
    use super::{
        cut_speech_if_speaking, play_f32_wasapi, play_speech, record_command_raw, record_command_raw_guarded_early,
        speech_was_cut, split_tts_chunks, take_speech_cut, trim_trailing_silence_for_stt, EarlyEnd, SoftMicAgc,
        SpeakingGuard,
    };
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn test_page_up_cut_stops_speech_and_holds_until_next_listen() {
        let _turn = super::ONE_TALKS.lock();
        assert!(!cut_speech_if_speaking(), "nothing is being spoken, so a tap only asks to listen");
        let speaking = SpeakingGuard::start();
        take_speech_cut();
        // 3 s of silence played as speech (inaudible); a tap 150 ms in must end it well before 3 s
        let pcm = vec![0.0f32; 16000 * 3];
        let t0 = Instant::now();
        let player = std::thread::spawn(move || play_speech(&pcm, 16000, false));
        std::thread::sleep(Duration::from_millis(150));
        assert!(cut_speech_if_speaking());
        let _ = player.join().unwrap(); // Err only when the machine has no output device
        assert!(t0.elapsed() < Duration::from_millis(1200), "cut took {:?}", t0.elapsed());
        drop(speaking);
        // The cut stays until a listen takes it: later speech in the same turn is skipped at once
        assert!(speech_was_cut());
        let t1 = Instant::now();
        assert!(play_speech(&vec![0.0f32; 16000 * 2], 16000, false).is_ok());
        assert!(t1.elapsed() < Duration::from_millis(100));
        assert!(take_speech_cut());
        assert!(!speech_was_cut());
        // Chimes never look at the cut: with a cut pending, back-to-back chimes still play to the end
        let speaking = SpeakingGuard::start();
        assert!(cut_speech_if_speaking());
        drop(speaking);
        for n in [800usize, 4410, 1200] {
            let t = Instant::now();
            assert!(play_f32_wasapi(&vec![0.0f32; n], 22050).is_ok());
            assert!(t.elapsed() >= Duration::from_millis((n as u64 * 1000) / 22050 / 2), "chime cut short");
        }
        assert!(take_speech_cut());
    }

    #[test]
    fn test_soft_mic_2x_boost_and_hpf() {
        let mut agc = SoftMicAgc::new();
        // Low-frequency DC + 30Hz rumble should be heavily attenuated
        let mut rumble: Vec<f32> = (0..1280)
            .map(|i| 0.02 + 0.01 * (2.0 * std::f32::consts::PI * 30.0 * i as f32 / 16000.0).sin())
            .collect();
        let (r_rumble, _) = agc.process_for_kws(&mut rumble);

        // Clean 1000Hz voice-band tone should be ~2x boosted
        let mut agc2 = SoftMicAgc::new();
        let mut tone: Vec<f32> = (0..1280)
            .map(|i| 0.01 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 16000.0).sin())
            .collect();
        let in_rms = (tone.iter().map(|x| x * x).sum::<f32>() / tone.len() as f32).sqrt();
        let (r_tone, boosted) = agc2.process_for_kws(&mut tone);
        assert!(r_tone > in_rms * 1.80, "Expected ~2x clean boost: in={}, out={}", in_rms, r_tone);
        assert!(r_tone > r_rumble * 1.2, "Expected HPF attenuation on rumble vs 1kHz tone");
        let b_peak = boosted.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(b_peak > 0.25 && b_peak <= 0.95);
    }

    #[test]
    fn a_helpline_is_read_out_digit_by_digit() {
        let written = "Please call 14416 now, that's Tele-MANAS. If you might hurt yourself, call 112.";
        let spoken = super::format_for_speech(written);
        assert_eq!(spoken, "Please call 1 4 4 1 6 now, that's Telly Maanas. If you might hurt yourself, call 1 1 2.");
        assert_eq!(super::caption(&spoken), written);
        assert_eq!(super::format_for_speech("It costs 112 rupees."), "It costs 112 rupees.");
    }

    #[test]
    fn test_split_tts_chunks_pipelines_long_replies() {
        assert_eq!(split_tts_chunks("Your phone is connected."), vec!["Your phone is connected."]);
        let hindi = split_tts_chunks("बिल्ली शिकार के लिए ताकत बचाती है। इसलिए वह दिन भर सोती है, भाई।");
        assert_eq!(hindi, vec!["बिल्ली शिकार के लिए ताकत बचाती है।", "इसलिए वह दिन भर सोती है, भाई।"]);
        let two = split_tts_chunks(
            "Coming up on Wednesday, December 23, you have Hazarat Ali's Birthday. Next is Christmas Eve on December 24."
        );
        assert_eq!(two.len(), 2);
        assert!(two[0].starts_with("Coming up"));
        assert!(two[1].starts_with("Next is"));

        // Long single sentence without periods splits opening clause early for low-latency first audio
        let long_clause = split_tts_chunks(
            "Right now on your desktop PC in Springfield, everything is running smoothly and ready whenever you want to launch something"
        );
        assert_eq!(long_clause.len(), 2);
        assert!(long_clause[0].ends_with(','));
        assert!(long_clause[0].len() < 75);
    }

    fn feed(chunks: Vec<(Vec<f32>, usize)>) -> mpsc::Receiver<Vec<f32>> {
        let (tx, rx) = mpsc::sync_channel(512);
        std::thread::spawn(move || {
            for (chunk, n) in chunks {
                for _ in 0..n {
                    if tx.send(chunk.clone()).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
        });
        rx
    }

    fn tone(amp: f32, hz: f32) -> Vec<f32> {
        (0..1280).map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / 16000.0).sin()).collect()
    }

    /// The listen after a wake word, over these chunks: what it recorded, what each tap (before chunk n) did, how often
    /// the tune played, and whether it was cancelled. `words` is what the n-th look at the recording finds.
    fn after_wake(
        chunks: Vec<(Vec<f32>, usize)>,
        taps: Vec<usize>,
        before: f32,
        words: fn(usize) -> &'static str,
    ) -> (Option<super::Recording>, Vec<super::Tap>, usize, bool) {
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0006;
        let tunes = std::cell::Cell::new(0);
        let tune = |on: bool| tunes.set(tunes.get() + on as usize);
        let wake = super::AfterWake { word: 0.05, before, pre: Vec::new(), around: Default::default(), over: true, tune: &tune };
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let early = EarlyEnd {
            transcribe: std::sync::Arc::new(move |_| Some(words(looks.fetch_add(1, Ordering::SeqCst)).to_string())),
            is_complete: Some(|_, _| false),
            is_switch: |_, _| false,
            only_wake: |t| t.is_empty(),
            nothing: |t| t == "So",
            quick: |_| None,
            holds_request: |_| false,
        };
        // a tap comes between two chunks; the queue is empty then, so it is where it is meant to be
        let (tx, rx) = mpsc::sync_channel(0);
        let feeder = std::thread::spawn(move || {
            let mut did = Vec::new();
            let all = chunks.into_iter().flat_map(|(c, n)| std::iter::repeat(c).take(n));
            for (i, c) in all.enumerate() {
                if taps.contains(&i) {
                    std::thread::sleep(Duration::from_millis(30));
                    did.push(super::tap_while_recording());
                }
                std::thread::sleep(Duration::from_micros(800));
                if tx.send(c).is_err() {
                    break;
                }
            }
            did
        });
        let rec = super::record_after_wake_over(&rx, &mut agc, &wake, Some(&early), &PcSound::start());
        drop(rx);
        (rec, feeder.join().unwrap(), tunes.get(), super::take_record_cancelled())
    }

    /// A click, a breath or "So ..." after "Hey Mimir" ended the listening 2 seconds later, before the request came.
    #[test]
    fn a_noise_after_the_wake_word_does_not_end_the_listening() {
        let _turn = super::ONE_RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        let (voice, quiet) = (tone(0.035, 900.0), tone(0.0004, 450.0));
        let part = |v: &Vec<f32>, n: usize| (v.clone(), n);
        // a click 1 s in, the request 3.4 s in
        let (rec, ..) = after_wake(vec![part(&quiet, 12), part(&voice, 1), part(&quiet, 30), part(&voice, 12), part(&quiet, 40)], vec![], 0.0006, |_| "Turn on the light.");
        let rec = rec.expect("the request after the click");
        assert_eq!(rec.transcript.as_deref(), Some("Turn on the light."));
        assert!(rec.samples.len() < 45 * 1280, "without the click");
        // only the click: over after the usual 4 s
        let (rec, ..) = after_wake(vec![part(&quiet, 12), part(&voice, 1), part(&quiet, 400)], vec![], 0.0006, |_| "Turn on the light.");
        assert!(rec.is_none());
        // "So ...", 3 s of thinking, then the request
        let so_then = |n| if n == 0 { "So" } else { "Turn on the light." };
        let (rec, _, tunes, _) = after_wake(vec![part(&quiet, 12), part(&voice, 5), part(&quiet, 38), part(&voice, 12), part(&quiet, 40)], vec![], 0.0006, so_then);
        assert_eq!((rec.expect("the request after the pause").transcript.as_deref(), tunes), (Some("Turn on the light."), 1));
        // he may still tap Page Up while thinking
        let (rec, did, tunes, _) = after_wake(vec![part(&quiet, 12), part(&voice, 5), part(&quiet, 60), part(&voice, 12), part(&quiet, 40)], vec![50], 0.0006, so_then);
        assert_eq!((rec.is_some(), did, tunes), (true, vec![super::Tap::KeptOpen], 2));
        // it does not go on for ever: a noise every 2 seconds
        let mut noisy = vec![part(&quiet, 12)];
        for _ in 0..30 {
            noisy.extend([part(&voice, 5), part(&quiet, 24)]);
        }
        let (rec, ..) = after_wake(noisy, vec![], 0.0006, |_| "So");
        let rec = rec.unwrap();
        assert!(rec.ran_out && rec.samples.len() < 17 * 16000, "{} s", rec.samples.len() / 16000);
    }

    /// "Hey Mimir", then Page Up at once: he goes on listening, with the tune and the whole wait again. A second tap, or
    /// one after the request has begun, still throws the recording away.
    #[test]
    fn a_tap_after_the_wake_word_keeps_listening() {
        let _turn = super::ONE_RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        let run = |chunks, taps, before| after_wake(chunks, taps, before, |_| "Turn on the light.");
        let (voice, quiet) = (tone(0.035, 900.0), tone(0.0004, 450.0));
        // 3.2 s of nothing, a tap, 3.2 s of nothing (4 s would have been over), then the request
        let (rec, did, tunes, cancelled) = run(vec![(quiet.clone(), 80), (voice.clone(), 12), (quiet.clone(), 40)], vec![40], 0.0006);
        assert_eq!((did, tunes, cancelled), (vec![super::Tap::KeptOpen], 2, false));
        assert!(rec.expect("the request after the tap").samples.len() >= 12 * 1280);
        // the second tap
        let (rec, did, _, cancelled) = run(vec![(quiet.clone(), 80)], vec![20, 30], 0.0006);
        assert_eq!((did, cancelled, rec.is_none()), (vec![super::Tap::KeptOpen, super::Tap::Cancelled], true, true));
        // after the request has begun
        let (rec, did, _, cancelled) = run(vec![(quiet.clone(), 14), (voice.clone(), 12), (quiet.clone(), 40)], vec![22], 0.0006);
        assert_eq!((did, cancelled, rec.is_none()), (vec![super::Tap::Cancelled], true, true));
        assert_eq!(super::tap_while_recording(), super::Tap::Idle);

        // a long question with breaths in it, 26 s: heard to its end, and cut at 16 s when a film ran before
        let mut long = vec![(quiet.clone(), 10)];
        for _ in 0..8 {
            long.extend([(voice.clone(), 36), (quiet.clone(), 5)]);
        }
        long.push((quiet.clone(), 40));
        let (rec, ..) = run(long.clone(), vec![], 0.0006);
        let rec = rec.unwrap();
        assert!(!rec.ran_out && rec.samples.len() > 25 * 16000, "{} s", rec.samples.len() / 16000);
        let (rec, ..) = run(long, vec![], 0.004);
        assert!(rec.unwrap().ran_out);
        // no pause for breath at all: 16 s
        let (rec, ..) = run(vec![(quiet, 10), (voice, 400)], vec![], 0.0006);
        let rec = rec.unwrap();
        assert!(rec.ran_out && rec.samples.len() < 17 * 16000);
    }

    #[test]
    fn test_early_end_stops_a_whole_command_at_a_short_pause() {
        let _turn = super::ONE_RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0006;
        let rx = feed(vec![(tone(0.035, 900.0), 8), (tone(0.001, 450.0), 60)]);
        let early = EarlyEnd {
            transcribe: std::sync::Arc::new(|_| Some("Scroll down.".to_string())),
            is_complete: Some(|t, _| t.starts_with("Scroll")),
            is_switch: |_, _| false,
            only_wake: |t| t.is_empty(),
            nothing: |_| false,
            quick: |_| None,
            holds_request: |_| false,
        };
        let rec = record_command_raw_guarded_early(&rx, &mut agc, 2, 3, None, 0, Some(&early)).expect("speech");
        assert!(rec.ended_early);
        assert_eq!(rec.transcript.as_deref(), Some("Scroll down."));
        assert!(rec.tail >= Duration::from_millis(800) && rec.tail < Duration::from_millis(1400), "{:?}", rec.tail);
    }

    #[test]
    fn test_words_are_ready_after_the_full_pause_and_stale_ones_are_dropped() {
        let _turn = super::ONE_RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        // not a whole command: the full 2 s pause, and the words written down during it are reused
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0006;
        let rx = feed(vec![(tone(0.035, 900.0), 8), (tone(0.001, 450.0), 60)]);
        let early = EarlyEnd {
            transcribe: std::sync::Arc::new(|_| Some("What's the weather like?".to_string())),
            is_complete: Some(|_, _| false),
            is_switch: |_, _| false,
            only_wake: |t| t.is_empty(),
            nothing: |_| false,
            quick: |_| None,
            holds_request: |_| false,
        };
        let rec = record_command_raw_guarded_early(&rx, &mut agc, 2, 3, None, 0, Some(&early)).expect("speech");
        assert!(!rec.ended_early);
        assert_eq!(rec.transcript.as_deref(), Some("What's the weather like?"));
        assert!(rec.tail >= Duration::from_millis(2000), "{:?}", rec.tail);

        // speech goes on after the first pause: the first words are stale, the second writing covers all
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0006;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = calls.clone();
        let rx = feed(vec![
            (tone(0.035, 900.0), 8),
            (tone(0.001, 450.0), 14),
            (tone(0.035, 900.0), 6),
            (tone(0.001, 450.0), 60),
        ]);
        let early = EarlyEnd {
            transcribe: std::sync::Arc::new(move |_| {
                let n = c2.fetch_add(1, Ordering::SeqCst);
                Some(if n == 0 { "Turn on the".to_string() } else { "Turn on the light.".to_string() })
            }),
            is_complete: Some(|t, _| t.ends_with("light.")),
            is_switch: |_, _| false,
            only_wake: |t| t.is_empty(),
            nothing: |_| false,
            quick: |_| None,
            holds_request: |_| false,
        };
        let rec = record_command_raw_guarded_early(&rx, &mut agc, 2, 3, None, 0, Some(&early)).expect("speech");
        assert_eq!(rec.transcript.as_deref(), Some("Turn on the light."));
        assert!(rec.ended_early);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_noise_resilient_2s_endpointing_and_stt_trim() {
        let _turn = super::ONE_RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = mpsc::sync_channel(128);
        let mut agc = SoftMicAgc::new();
        agc.baseline_raw_rms = 0.0006;

        // 8 voiced 1kHz speech chunks (~0.025 raw = ~0.05 boosted RMS)
        let speech_chunk: Vec<f32> = (0..1280)
            .map(|i| 0.035 * (2.0 * std::f32::consts::PI * 900.0 * i as f32 / 16000.0).sin())
            .collect();
        // Realistic room/fan/bump noise chunks (~0.0016 boosted RMS — previously reset silence_chunks!)
        let room_noise_chunk: Vec<f32> = (0..1280)
            .map(|i| 0.0010 * (2.0 * std::f32::consts::PI * 450.0 * i as f32 / 16000.0).sin())
            .collect();
        // Isolated 80ms bump
        let single_blip: Vec<f32> = (0..1280)
            .map(|i| 0.0024 * (2.0 * std::f32::consts::PI * 600.0 * i as f32 / 16000.0).sin())
            .collect();

        for _ in 0..8 {
            tx.send(speech_chunk.clone()).unwrap();
        }
        // 25 trailing room-noise chunks with isolated 80ms bumps at idx 5 and 18 must STILL finish right at ~2s
        for i in 0..28 {
            if i == 5 || i == 18 {
                tx.send(single_blip.clone()).unwrap();
            } else {
                tx.send(room_noise_chunk.clone()).unwrap();
            }
        }
        // Extra chunks that must NEVER be consumed (no 14s stall!)
        for _ in 0..40 {
            tx.send(room_noise_chunk.clone()).unwrap();
        }

        let rec = record_command_raw(&rx, &mut agc).expect("should finish cleanly after ~2s silence");
        assert!(
            rec.len() <= 38 * 1280,
            "Room noise delayed end-of-speech beyond 2s window: len={}",
            rec.len()
        );

        let trimmed = trim_trailing_silence_for_stt(&rec);
        assert!(
            trimmed.len() <= 14 * 1280,
            "STT trim should cut >1.5s of dead tail: trimmed={} full={}",
            trimmed.len(),
            rec.len()
        );
        assert!(trimmed.len() >= 8 * 1280);
    }
}
