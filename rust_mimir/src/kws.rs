//! Pure-Rust OpenWakeWord-style Google Speech-Embedding wake spotter for "Hey Mimir".
//!
//! Architecture (matching official `hey_jarvis_v0.1.onnx` pipeline, zero external ONNX DLLs):
//!   16 kHz PCM -> [1, 1760] (480 overlap + 1280 hop) -> `melspectrogram.onnx` -> (x / 10 + 2) [8, 32]
//!   -> 76-frame Mel ring -> `embedding_model.onnx` -> 96-dim frozen Google speech embedding
//!   -> 16-frame embedding ring -> LayerNorm MLP (`hey_mimir_oww_head.bin`) -> wake probability.

use std::collections::VecDeque;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use tract_onnx::prelude::*;

#[allow(dead_code)]
pub const KWS_SR: usize = 16_000;
pub const KWS_HOP_SAMPLES: usize = 1280; // 80ms
pub const KWS_OVERLAP_SAMPLES: usize = 480; // 30ms overlap -> 1760 total = exact 8 mel frames
pub const KWS_MEL_WIN_LEN: usize = KWS_OVERLAP_SAMPLES + KWS_HOP_SAMPLES; // 1760
pub const KWS_MEL_STEP_FRAMES: usize = 8;
pub const KWS_N_MELS: usize = 32;
pub const KWS_EMB_MEL_FRAMES: usize = 76;
pub const KWS_EMB_DIM: usize = 96;
pub const KWS_WIN_EMBS: usize = 16;

type OwwPlan = std::sync::Arc<tract_onnx::tract_hir::internal::SimplePlan<TypedFact, Box<dyn TypedOp>>>;

/// One-frame peak confirm: fire when a frame reaches KWS_SHARP_PEAK (or the head's threshold, if higher) right after
/// a frame >= KWS_SHARP_PRIOR.
/// 2026-12-21 evening: 0.94 after 0.60 -> 0.90 after 0.75, plus the two-frame confirm below. Live first tries that
/// peaked at 0.87-0.93 never fired (the user had to say it twice). On the 10.7 h benchmark with head F449CF30:
/// false wakes 3.55 -> 3.65/h; clean takes 19/19, 28/28, 6/6 unchanged; takes under the held-out song at
/// gain 1 / 0.25 / 0.12: 24/14/8 -> 25/15/9 of 28; the song alone and non-wake phrases still fire 0.
const KWS_SHARP_PEAK: f32 = 0.90;
const KWS_SHARP_PRIOR: f32 = 0.75;
/// Two-frame confirm: two frames in a row >= KWS_TWO_FLOOR whose peak reaches KWS_TWO_PEAK.
const KWS_TWO_FLOOR: f32 = 0.80;
const KWS_TWO_PEAK: f32 = 0.90;

/// Three easier ways in that need context (2026-12-22). Said live, "Hey Mimir" often scores high on one 80 ms frame
/// only, which no rule above accepts; the room tells whether to believe it.
/// - after quiet: the word stands KWS_QUIET_DROP_DB above the half second before it, and one frame reaches KWS_QUIET_SCORE
/// - alone: quiet before and after the word; one frame >= KWS_ALONE_SCORE is enough, decided 0.32 s later
/// - second try: another wake-like moment (>= KWS_RETRY_SCORE) ended 1 to 8 s ago without firing
///
/// Single tries that fire, before -> after (new head too), on takes nobody trained on, played at live levels over room
/// noise: your voice 85 -> 95%, with echo 77 -> 90%, 1.2x faster 81 -> 94%; the second voice 70 -> 83%, 56 -> 88%,
/// 77 -> 94%. In music and TV the standard rules fire less than before (3.65 -> about 2/h on the 10.7 h benchmark).
const KWS_QUIET_DROP_DB: f32 = 12.0;
const KWS_QUIET_SCORE: f32 = 0.70;
/// "Hey Mimir" said softly rises only about 10 dB above the room (22 Dec, 0.96 and no wake): a score this high
/// needs less of a rise
const KWS_SURE_SCORE: f32 = 0.90;
const KWS_SURE_DROP_DB: f32 = 8.0;
const KWS_ALONE_SCORE: f32 = 0.40;
const KWS_ALONE_WAIT: u32 = 4;
const KWS_RETRY_SCORE: f32 = 0.50;
const KWS_RETRY_FRAMES: std::ops::RangeInclusive<u64> = 12..=100;
/// A call that came to nothing (no request after it, or thrown away with Page Up) is a first try as well, for 15 s
/// (23 Dec: the next "Hey Mimir" had 0.81 on two frames and did not wake him)
const KWS_IN_VAIN_FRAMES: u64 = 190;
pub const RULE_ALONE: &str = "alone";
pub const RULE_QUIET: &str = "after quiet";
pub const RULE_RETRY: &str = "second try";
const KWS_COOLDOWN: u32 = 12; // ~0.96 s

/// Resting while the room is silent (see `NeuralWakeSpotter::feed`): the chunks of silence before it rests, and the
/// chunks kept to catch up on. A score looks at 16 embeddings of 76 mel frames = 24.5 chunks.
const KWS_REST_AFTER: u32 = 30;
const KWS_REST_KEEP: usize = 27;

#[derive(Debug, Clone)]
pub struct NeuralWakeHit {
    pub tag: String,
    /// Which confirm fired: "3 frames", "2 high frames", "sharp peak", "2 frames", "after quiet", "alone" or "second try"
    pub rule: &'static str,
    pub prob: f32,
    pub peak_prob: f32,
    /// How far the word stood above the sound just before it
    pub rise_db: f32,
}

/// Decides from the scores and the loudness of the last frames whether the wake word was said.
/// The training tools use the same rule in Python; `confirm_matches_the_python_rule` compares the two.
#[derive(Default)]
pub struct Confirm {
    consec_hits: u32,
    /// Frames in a row >= KWS_TWO_FLOOR
    two_streak: u32,
    peak_prob: f32,
    prev_prob: f32,
    cooldown: u32,
    /// Loudness (dB) of the last 21 chunks, newest last
    levels: VecDeque<f32>,
    frame: u64,
    /// The "alone" rule waits for silence: loudness of the word, frames waited, its score
    waiting: Option<(f32, u32, f32)>,
    /// A wake-like moment is going on / the frame the last one ended
    in_moment: bool,
    moment_end: Option<u64>,
    /// The next wake-like moment is a second try up to this frame (see `KWS_IN_VAIN_FRAMES`)
    in_vain_until: u64,
    /// Off: only the rules that need no context, for comparisons
    pub standard_only: bool,
}

impl Confirm {
    fn push_level(&mut self, db: f32) {
        if self.levels.len() >= 21 {
            self.levels.pop_front();
        }
        self.levels.push_back(db);
        self.frame += 1;
    }

    /// The loudest chunk from `a` to `b` chunks ago (0 = now); None when there is not that much audio yet.
    fn loudest(&self, a: usize, b: usize) -> Option<f32> {
        let n = self.levels.len();
        if n <= b {
            return None;
        }
        Some((a..=b).map(|k| self.levels[n - 1 - k]).fold(f32::MIN, f32::max))
    }

    fn word_level(&self) -> f32 {
        self.loudest(0, 9.min(self.levels.len().saturating_sub(1))).unwrap_or(-100.0)
    }

    /// How far the last 0.8 s stand above the 0.56 s before the word (dB)
    pub fn rise(&self) -> f32 {
        self.loudest(14, 20).map_or(0.0, |before| self.word_level() - before)
    }

    /// One 80 ms score. Returns the rule that fired and the peak score.
    fn step(&mut self, prob: f32, eff_thresh: f32) -> Option<(&'static str, f32)> {
        if self.cooldown > 0 {
            self.cooldown -= 1;
            self.prev_prob = 0.0;
            self.peak_prob = 0.0;
            self.consec_hits = 0;
            self.two_streak = 0;
            self.waiting = None;
            return None;
        }
        let prior = std::mem::replace(&mut self.prev_prob, prob);
        self.peak_prob = self.peak_prob.max(prob);
        self.two_streak = if prob >= KWS_TWO_FLOOR { self.two_streak + 1 } else { 0 };
        if prob >= eff_thresh * 0.90 {
            self.consec_hits += 1;
        } else {
            self.consec_hits = 0;
            if prob < eff_thresh * 0.55 {
                self.peak_prob = 0.0;
            }
        }
        let mut peak = self.peak_prob.max(prob);

        // Three frames >= ~0.774 with a peak >= the threshold; two high frames; one sharp peak after a rising frame;
        // or two frames >= 0.80 peaking at >= 0.90 (a wake whose peak falls between two frames)
        let mut rule = if self.consec_hits >= 3 && self.peak_prob >= eff_thresh {
            Some("3 frames")
        } else if self.consec_hits >= 2 && ((prob >= 0.950 && self.peak_prob >= 0.950) || (prior >= 0.915 && prob >= 0.915)) {
            Some("2 high frames")
        } else if prob >= KWS_SHARP_PEAK.max(eff_thresh) && prior >= KWS_SHARP_PRIOR {
            Some("sharp peak")
        } else if self.two_streak >= 2 && prob.max(prior) >= KWS_TWO_PEAK.max(eff_thresh) {
            Some("2 frames")
        } else {
            None
        };

        if !self.standard_only {
            if rule.is_none() && prob >= KWS_ALONE_SCORE {
                let word = self.word_level();
                let above = |db: f32| self.loudest(14, 20).is_some_and(|b| b < word - db);
                let quiet_before = above(KWS_QUIET_DROP_DB);
                if (quiet_before && prob >= KWS_QUIET_SCORE) || (prob >= KWS_SURE_SCORE && above(KWS_SURE_DROP_DB)) {
                    rule = Some(RULE_QUIET);
                } else if quiet_before && self.waiting.is_none() {
                    self.waiting = Some((word, 0, prob));
                }
            }
            if rule.is_none() {
                if let Some((word, waited, score)) = &mut self.waiting {
                    *waited += 1;
                    *score = score.max(prob);
                    if *waited > KWS_ALONE_WAIT {
                        let (word, score) = (*word, *score);
                        self.waiting = None;
                        if self.loudest(0, 1).is_some_and(|now| now < word - KWS_QUIET_DROP_DB) {
                            rule = Some(RULE_ALONE);
                            peak = peak.max(score);
                        }
                    }
                }
            }
            if rule.is_none()
                && prob >= KWS_RETRY_SCORE
                && (self.frame <= self.in_vain_until || self.moment_end.is_some_and(|end| KWS_RETRY_FRAMES.contains(&(self.frame - end))))
            {
                rule = Some(RULE_RETRY);
            }
            if prob >= KWS_RETRY_SCORE {
                self.in_moment = true;
            } else if self.in_moment {
                self.in_moment = false;
                self.moment_end = Some(self.frame);
            }
        }

        let rule = rule?;
        self.cooldown = KWS_COOLDOWN;
        self.consec_hits = 0;
        self.two_streak = 0;
        self.peak_prob = 0.0;
        self.waiting = None;
        self.in_moment = false;
        self.moment_end = None;
        self.in_vain_until = 0;
        Some((rule, peak))
    }
}

struct OwwHead {
    hidden: usize,
    fc1_w: Vec<f32>,
    fc1_b: Vec<f32>,
    ln1_w: Vec<f32>,
    ln1_b: Vec<f32>,
    fc2_w: Vec<f32>,
    fc2_b: Vec<f32>,
    ln2_w: Vec<f32>,
    ln2_b: Vec<f32>,
    fc3_w: Vec<f32>,
    fc3_b: f32,
}

struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err("Unexpected EOF in hey_mimir_oww_head.bin".into());
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        let b = self.read_exact(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32_vec(&mut self, n: usize) -> Result<Vec<f32>, String> {
        let raw = self.read_exact(n * 4)?;
        let mut out = Vec::with_capacity(n);
        for ch in raw.chunks_exact(4) {
            out.push(f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
        }
        Ok(out)
    }
}

pub struct NeuralWakeSpotter {
    mel_plan: OwwPlan,
    emb_plan: OwwPlan,
    head: OwwHead,
    pub threshold: f32,
    floor_mel: [f32; KWS_N_MELS],
    floor_emb: [f32; KWS_EMB_DIM],
    pcm_overlap: Vec<f32>,
    pcm_pending: Vec<f32>,
    mel_ring: VecDeque<[f32; KWS_N_MELS]>,
    emb_ring: VecDeque<[f32; KWS_EMB_DIM]>,
    real_chunks: usize,
    pub confirm: Confirm,
    last_scored: f32,
    near_peak: f32,
    near_below: u32,
    near_rise: f32,
    near_miss: Option<(f32, String)>,
    near_frames: Vec<f32>,
    /// Chunks in a row nothing was audible, and the audio kept while resting (see `feed`)
    silent_run: u32,
    rested: VecDeque<Vec<f32>>,
    catching_up: bool,
}

impl NeuralWakeSpotter {
    /// Load ONNX backbones + OWW classifier head from disk if overridden, else embedded assets.
    pub fn load_default(base: &Path) -> Result<Self, String> {
        let read_asset = |rel: &str, embedded: &[u8]| -> Vec<u8> {
            for cand in [
                base.join("models").join(rel),
                base.join("rust_mimir\\assets").join(rel),
                base.join("assets").join(rel),
            ] {
                if cand.exists() {
                    if let Ok(b) = fs::read(&cand) {
                        if !b.is_empty() {
                            return b;
                        }
                    }
                }
            }
            embedded.to_vec()
        };

        let mel_bytes = read_asset("melspectrogram.onnx", include_bytes!("../assets/melspectrogram.onnx"));
        let emb_bytes = read_asset("embedding_model.onnx", include_bytes!("../assets/embedding_model.onnx"));
        let head_bytes = read_asset(
            "hey_mimir_oww_head.bin",
            include_bytes!("../assets/hey_mimir_oww_head.bin"),
        );
        Self::from_bytes(&mel_bytes, &emb_bytes, &head_bytes)
    }

    pub fn from_bytes(mel_bytes: &[u8], emb_bytes: &[u8], head_bytes: &[u8]) -> Result<Self, String> {
        let mel_plan = tract_onnx::onnx()
            .model_for_read(&mut Cursor::new(mel_bytes))
            .map_err(|e| format!("Load melspectrogram.onnx: {}", e))?
            .with_input_fact(0, f32::fact([1, KWS_MEL_WIN_LEN]).into())
            .map_err(|e| format!("Mel input fact: {}", e))?
            .into_optimized()
            .map_err(|e| format!("Mel optimize: {}", e))?
            .into_runnable()
            .map_err(|e| format!("Mel runnable: {}", e))?;

        let emb_plan = tract_onnx::onnx()
            .model_for_read(&mut Cursor::new(emb_bytes))
            .map_err(|e| format!("Load embedding_model.onnx: {}", e))?
            .with_input_fact(0, f32::fact([1, KWS_EMB_MEL_FRAMES, KWS_N_MELS, 1]).into())
            .map_err(|e| format!("Emb input fact: {}", e))?
            .into_optimized()
            .map_err(|e| format!("Emb optimize: {}", e))?
            .into_runnable()
            .map_err(|e| format!("Emb runnable: {}", e))?;

        let mut r = ByteReader {
            data: head_bytes,
            pos: 0,
        };
        if r.read_exact(4)? != b"MOWW" {
            return Err("Invalid MOWW magic header".into());
        }
        let ver = r.read_u32()?;
        let n_frames = r.read_u32()? as usize;
        let emb_dim = r.read_u32()? as usize;
        let hidden = r.read_u32()? as usize;
        let rec_thresh = r.read_f32()?;
        if ver != 1 || n_frames != KWS_WIN_EMBS || emb_dim != KWS_EMB_DIM || hidden == 0 {
            return Err(format!(
                "Incompatible MOWW header v{} frames={} dim={} hid={}",
                ver, n_frames, emb_dim, hidden
            ));
        }

        let in_dim = KWS_WIN_EMBS * KWS_EMB_DIM;
        let head = OwwHead {
            hidden,
            fc1_w: r.read_f32_vec(hidden * in_dim)?,
            fc1_b: r.read_f32_vec(hidden)?,
            ln1_w: r.read_f32_vec(hidden)?,
            ln1_b: r.read_f32_vec(hidden)?,
            fc2_w: r.read_f32_vec(hidden * hidden)?,
            fc2_b: r.read_f32_vec(hidden)?,
            ln2_w: r.read_f32_vec(hidden)?,
            ln2_b: r.read_f32_vec(hidden)?,
            fc3_w: r.read_f32_vec(hidden)?,
            fc3_b: r.read_f32_vec(1)?[0],
        };

        // Compute canonical quiet floor mel frame & embedding once
        let zero_mel = Self::run_mel_window(&mel_plan, &[0.0f32; KWS_MEL_WIN_LEN])?;
        let floor_mel = zero_mel[0];
        let mut flat_mel = vec![0.0f32; KWS_EMB_MEL_FRAMES * KWS_N_MELS];
        for t in 0..KWS_EMB_MEL_FRAMES {
            flat_mel[t * KWS_N_MELS..(t + 1) * KWS_N_MELS].copy_from_slice(&floor_mel);
        }
        let floor_emb = Self::run_emb_window(&emb_plan, &flat_mel)?;

        let mut spotter = Self {
            mel_plan,
            emb_plan,
            head,
            threshold: rec_thresh,
            floor_mel,
            floor_emb,
            pcm_overlap: vec![0.0f32; KWS_OVERLAP_SAMPLES],
            pcm_pending: Vec::with_capacity(KWS_HOP_SAMPLES * 2),
            mel_ring: VecDeque::with_capacity(KWS_EMB_MEL_FRAMES + 4),
            emb_ring: VecDeque::with_capacity(KWS_WIN_EMBS + 2),
            real_chunks: 0,
            confirm: Confirm::default(),
            last_scored: 0.0,
            near_peak: 0.0,
            near_below: 0,
            near_rise: 0.0,
            near_miss: None,
            near_frames: Vec::new(),
            silent_run: 0,
            rested: VecDeque::new(),
            catching_up: false,
        };
        spotter.reset();
        Ok(spotter)
    }

    pub fn reset(&mut self) {
        self.pcm_overlap.fill(0.0);
        self.pcm_pending.clear();
        self.mel_ring.clear();
        // Pre-fill 68 baseline frames so each 8-frame chunk hits exactly 76 frames aligned to stride 8
        for _ in 0..(KWS_EMB_MEL_FRAMES - KWS_MEL_STEP_FRAMES) {
            self.mel_ring.push_back(self.floor_mel);
        }
        self.emb_ring.clear();
        for _ in 0..KWS_WIN_EMBS {
            self.emb_ring.push_back(self.floor_emb);
        }
        self.real_chunks = 0;
        self.confirm = Confirm { standard_only: self.confirm.standard_only, ..Confirm::default() };
        self.last_scored = 0.0;
        self.near_peak = 0.0;
        self.near_below = 0;
        self.near_miss = None;
        self.near_frames.clear();
        self.silent_run = 0;
        self.rested.clear();
    }

    /// He was called and nothing came of it, so he is easier to wake for the next 15 s. Not after a wake by this very
    /// rule, or one false wake in a film would bring on the next.
    pub fn called_in_vain(&mut self, rule: &str) {
        if rule != RULE_RETRY {
            self.confirm.in_vain_until = self.confirm.frame + KWS_IN_VAIN_FRAMES;
        }
    }

    /// Peak score of the last wake-like moment (score >= 0.5) that ended without firing, with its frame scores
    /// and how far it rose above the sound before it ("frames=[0.31 0.88 0.52], rise=+9 dB"), once.
    pub fn take_near_miss(&mut self) -> Option<(f32, String)> {
        self.near_miss.take()
    }

    fn run_mel_window(
        mel_plan: &OwwPlan,
        win_1760_i16: &[f32],
    ) -> Result<[[f32; KWS_N_MELS]; KWS_MEL_STEP_FRAMES], String> {
        let tensor = tract_ndarray::Array2::from_shape_vec((1, KWS_MEL_WIN_LEN), win_1760_i16.to_vec())
            .map_err(|e| e.to_string())?
            .into_tensor();
        let res = mel_plan.run(tvec!(tensor.into())).map_err(|e| e.to_string())?;
        let view = res[0]
            .to_plain_array_view::<f32>()
            .map_err(|e| format!("mel output view: {}", e))?;
        if view.len() < KWS_MEL_STEP_FRAMES * KWS_N_MELS {
            return Err(format!("Unexpected mel output len {}", view.len()));
        }
        let mut out = [[0.0f32; KWS_N_MELS]; KWS_MEL_STEP_FRAMES];
        for (idx, &val) in view.iter().take(KWS_MEL_STEP_FRAMES * KWS_N_MELS).enumerate() {
            out[idx / KWS_N_MELS][idx % KWS_N_MELS] = val / 10.0 + 2.0;
        }
        Ok(out)
    }

    fn run_emb_window(
        emb_plan: &OwwPlan,
        mel_76x32: &[f32],
    ) -> Result<[f32; KWS_EMB_DIM], String> {
        let tensor = tract_ndarray::Array4::from_shape_vec((1, KWS_EMB_MEL_FRAMES, KWS_N_MELS, 1), mel_76x32.to_vec())
            .map_err(|e| e.to_string())?
            .into_tensor();
        let res = emb_plan.run(tvec!(tensor.into())).map_err(|e| e.to_string())?;
        let view = res[0]
            .to_plain_array_view::<f32>()
            .map_err(|e| format!("emb output view: {}", e))?;
        if view.len() < KWS_EMB_DIM {
            return Err(format!("Unexpected emb output len {}", view.len()));
        }
        let mut out = [0.0f32; KWS_EMB_DIM];
        for (i, &v) in view.iter().take(KWS_EMB_DIM).enumerate() {
            out[i] = v;
        }
        Ok(out)
    }

    fn head_prob(&self) -> f32 {
        let mut flat = [0.0f32; KWS_WIN_EMBS * KWS_EMB_DIM];
        for (ti, emb) in self.emb_ring.iter().enumerate() {
            flat[ti * KWS_EMB_DIM..(ti + 1) * KWS_EMB_DIM].copy_from_slice(emb);
        }
        let h = linear_layernorm_relu(
            &flat,
            &self.head.fc1_w,
            &self.head.fc1_b,
            &self.head.ln1_w,
            &self.head.ln1_b,
            KWS_WIN_EMBS * KWS_EMB_DIM,
            self.head.hidden,
        );
        let h2 = linear_layernorm_relu(
            &h,
            &self.head.fc2_w,
            &self.head.fc2_b,
            &self.head.ln2_w,
            &self.head.ln2_b,
            self.head.hidden,
            self.head.hidden,
        );
        let mut logit = self.head.fc3_b;
        for i in 0..self.head.hidden {
            logit += h2[i] * self.head.fc3_w[i];
        }
        sigmoid(logit)
    }

    /// `process_f32_chunk` that rests while the room is silent. After 2.4 s without an audible chunk nothing is
    /// scored: `wake_too_quiet` would throw such a hit away. The first audible chunk catches up on the 2.1 s of audio
    /// the scorer looks at, so the scores are the same as without the rest. This is most of Mimir's standby CPU.
    pub fn feed(&mut self, chunk: &[f32], audible: bool) -> Option<NeuralWakeHit> {
        self.silent_run = if audible { 0 } else { self.silent_run.saturating_add(1) };
        if self.silent_run > KWS_REST_AFTER {
            let mut slot = if self.rested.len() >= KWS_REST_KEEP {
                self.confirm.frame += 1;
                self.rested.pop_front().unwrap_or_default()
            } else {
                Vec::with_capacity(chunk.len())
            };
            slot.clear();
            slot.extend_from_slice(chunk);
            self.rested.push_back(slot);
            return None;
        }
        if !self.rested.is_empty() {
            self.catching_up = true;
            for c in std::mem::take(&mut self.rested) {
                let _ = self.process_f32_chunk(&c);
            }
            self.catching_up = false;
        }
        self.process_f32_chunk(chunk)
    }

    /// Keeps the frames of a wake-like moment (score >= 0.5) that ends without firing, for the log.
    fn note_near_miss(&mut self, prob: f32) {
        let before = std::mem::replace(&mut self.last_scored, prob);
        if self.confirm.cooldown > 0 {
            return;
        }
        if prob >= 0.5 {
            if self.near_peak == 0.0 {
                // the moment starts: keep the frame before it too
                self.near_frames = vec![before];
            }
            if prob > self.near_peak {
                self.near_rise = self.confirm.rise();
            }
            self.near_peak = self.near_peak.max(prob);
            self.near_below = 0;
        } else if self.near_peak > 0.0 {
            self.near_below += 1;
        } else {
            return;
        }
        if self.near_frames.len() < 12 {
            self.near_frames.push(prob);
        }
        // the "alone" rule still decides for 4 frames after the peak
        if self.near_below >= 5 {
            let shape = self.near_frames.iter().map(|p| format!("{:.2}", p)).collect::<Vec<_>>().join(" ");
            self.near_miss = Some((self.near_peak, format!("frames=[{}], rise={:+.0} dB", shape, self.near_rise)));
            self.near_peak = 0.0;
            self.near_below = 0;
            self.near_frames.clear();
        }
    }

    /// Streams boosted [-1, 1] 16kHz audio chunks (typically 1280 samples / 80ms) through the
    /// frozen Google speech-embedding front-end + Hey Mimir classifier.
    pub fn process_f32_chunk(&mut self, clean_chunk: &[f32]) -> Option<NeuralWakeHit> {
        if clean_chunk.is_empty() {
            return None;
        }
        for &s in clean_chunk {
            self.pcm_pending.push((s * 32767.0).clamp(-32768.0, 32767.0));
        }

        let eff_thresh = self.threshold.max(0.84);
        let mut fired: Option<NeuralWakeHit> = None;

        while self.pcm_pending.len() >= KWS_HOP_SAMPLES {
            let hop = &self.pcm_pending[..KWS_HOP_SAMPLES];
            let level_db = 10.0 * (dot(hop, hop) / (KWS_HOP_SAMPLES as f32 * 32767.0 * 32767.0) + 1e-10).log10();
            let mut win = Vec::with_capacity(KWS_MEL_WIN_LEN);
            win.extend_from_slice(&self.pcm_overlap);
            win.extend_from_slice(&self.pcm_pending[..KWS_HOP_SAMPLES]);
            self.pcm_overlap.copy_from_slice(&self.pcm_pending[KWS_HOP_SAMPLES - KWS_OVERLAP_SAMPLES..KWS_HOP_SAMPLES]);
            self.pcm_pending.drain(0..KWS_HOP_SAMPLES);

            let mel_frames = match Self::run_mel_window(&self.mel_plan, &win) {
                Ok(m) => m,
                Err(_) => continue,
            };
            for f in mel_frames {
                self.mel_ring.push_back(f);
            }
            if self.mel_ring.len() < KWS_EMB_MEL_FRAMES {
                continue;
            }

            let mut flat_mel = Vec::with_capacity(KWS_EMB_MEL_FRAMES * KWS_N_MELS);
            for f in self.mel_ring.iter().take(KWS_EMB_MEL_FRAMES) {
                flat_mel.extend_from_slice(f);
            }
            self.mel_ring.drain(0..KWS_MEL_STEP_FRAMES);
            let emb = match Self::run_emb_window(&self.emb_plan, &flat_mel) {
                Ok(e) => e,
                Err(_) => continue,
            };
            if self.emb_ring.len() >= KWS_WIN_EMBS {
                self.emb_ring.pop_front();
            }
            self.emb_ring.push_back(emb);
            self.real_chunks = self.real_chunks.saturating_add(1);
            self.confirm.push_level(level_db);

            if self.real_chunks < 8 {
                continue;
            }
            if self.catching_up {
                continue;
            }

            let prob = self.head_prob();
            self.note_near_miss(prob);
            if let Some((rule, peak)) = self.confirm.step(prob, eff_thresh) {
                if fired.is_none() {
                    fired = Some(NeuralWakeHit {
                        tag: "HeyMimir".to_string(),
                        rule,
                        prob,
                        peak_prob: peak,
                        rise_db: self.confirm.rise(),
                    });
                }
                self.near_peak = 0.0;
                self.near_frames.clear();
            }
        }
        fired
    }

    #[allow(dead_code)]
    pub fn last_prob(&self) -> f32 {
        self.last_scored
    }

    /// Runs the full offline streaming mel->embedding->head pipeline on a `[-1, 1]` clip with
    /// 16,000 zero padding before and after, matching Python `oww_test_vectors.json` exactly.
    #[cfg(test)]
    pub fn score_oww_clip(&mut self, samples_neg1_pos1: &[f32]) -> (f32, Vec<f32>, [f32; 8]) {
        self.reset();
        let mut padded = vec![0.0f32; 16_000];
        padded.extend_from_slice(samples_neg1_pos1);
        padded.extend_from_slice(&vec![0.0f32; 16_000]);

        let mut embs: Vec<[f32; KWS_EMB_DIM]> = Vec::new();
        let mut overlap = vec![0.0f32; KWS_OVERLAP_SAMPLES];
        let mut mel_q: VecDeque<[f32; KWS_N_MELS]> = VecDeque::with_capacity(KWS_EMB_MEL_FRAMES + 4);
        // Note: Python runs melspectrogram on whole padded tensor directly -> first frame skips 480 overlap naturally!
        let mut pos = KWS_OVERLAP_SAMPLES;
        while pos + KWS_HOP_SAMPLES <= padded.len() {
            let mut win = Vec::with_capacity(KWS_MEL_WIN_LEN);
            if pos == KWS_OVERLAP_SAMPLES {
                for &s in &padded[0..KWS_OVERLAP_SAMPLES] {
                    win.push((s * 32767.0).clamp(-32768.0, 32767.0));
                }
            } else {
                win.extend_from_slice(&overlap);
            }
            for &s in &padded[pos..pos + KWS_HOP_SAMPLES] {
                win.push((s * 32767.0).clamp(-32768.0, 32767.0));
            }
            overlap.copy_from_slice(&win[KWS_HOP_SAMPLES..KWS_MEL_WIN_LEN]);
            pos += KWS_HOP_SAMPLES;

            let mels = Self::run_mel_window(&self.mel_plan, &win).expect("mel parity");
            for f in mels {
                mel_q.push_back(f);
            }
            while mel_q.len() >= KWS_EMB_MEL_FRAMES {
                let mut flat_mel = Vec::with_capacity(KWS_EMB_MEL_FRAMES * KWS_N_MELS);
                for f in mel_q.iter().take(KWS_EMB_MEL_FRAMES) {
                    flat_mel.extend_from_slice(f);
                }
                let e = Self::run_emb_window(&self.emb_plan, &flat_mel).expect("emb parity");
                embs.push(e);
                mel_q.drain(0..KWS_MEL_STEP_FRAMES);
            }
        }
        // Account for final < 1280 remainder in padded (all trailing padding is 0.0 anyway)
        if pos < padded.len() {
            let rem = padded.len() - pos;
            let extra_frames = rem / 160;
            if extra_frames > 0 {
                let mut win = Vec::with_capacity(KWS_MEL_WIN_LEN);
                win.extend_from_slice(&overlap);
                for i in 0..KWS_HOP_SAMPLES {
                    let s = padded.get(pos + i).copied().unwrap_or(0.0);
                    win.push((s * 32767.0).clamp(-32768.0, 32767.0));
                }
                let mels = Self::run_mel_window(&self.mel_plan, &win).expect("mel parity tail");
                for f in mels.into_iter().take(extra_frames) {
                    mel_q.push_back(f);
                }
                while mel_q.len() >= KWS_EMB_MEL_FRAMES {
                    let mut flat_mel = Vec::with_capacity(KWS_EMB_MEL_FRAMES * KWS_N_MELS);
                    for f in mel_q.iter().take(KWS_EMB_MEL_FRAMES) {
                        flat_mel.extend_from_slice(f);
                    }
                    let e = Self::run_emb_window(&self.emb_plan, &flat_mel).expect("emb parity tail");
                    embs.push(e);
                    mel_q.drain(0..KWS_MEL_STEP_FRAMES);
                }
            }
        }

        let mut probs = Vec::new();
        let mut best_idx = 0usize;
        let mut best_p = 0.0f32;
        if embs.len() >= KWS_WIN_EMBS {
            for i in 0..=(embs.len() - KWS_WIN_EMBS) {
                self.emb_ring.clear();
                for k in 0..KWS_WIN_EMBS {
                    self.emb_ring.push_back(embs[i + k]);
                }
                let p = self.head_prob();
                if p > best_p {
                    best_p = p;
                    best_idx = i;
                }
                probs.push(p);
            }
        }
        let mut f8 = [0.0f32; 8];
        if best_idx < embs.len() {
            f8.copy_from_slice(&embs[best_idx][..8]);
        }
        self.reset();
        (best_p, probs, f8)
    }
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    if x >= 0.0 {
        let z = (-x).exp();
        1.0 / (1.0 + z)
    } else {
        let z = x.exp();
        z / (1.0 + z)
    }
}

/// Dot product in 16 lanes, so the compiler can use the CPU's vector unit.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (ca, cb) = (a.chunks_exact(16), b.chunks_exact(16));
    let tail: f32 = ca.remainder().iter().zip(cb.remainder()).map(|(x, y)| x * y).sum();
    let mut acc = [0.0f32; 16];
    for (x, y) in ca.zip(cb) {
        for i in 0..16 {
            acc[i] += x[i] * y[i];
        }
    }
    acc.iter().sum::<f32>() + tail
}

fn linear_layernorm_relu(
    x: &[f32],
    w: &[f32],
    b: &[f32],
    ln_w: &[f32],
    ln_b: &[f32],
    in_dim: usize,
    out_dim: usize,
) -> Vec<f32> {
    let mut pre = vec![0.0f32; out_dim];
    for o in 0..out_dim {
        pre[o] = b[o] + dot(&x[..in_dim], &w[o * in_dim..(o + 1) * in_dim]);
    }
    let mean = pre.iter().sum::<f32>() / out_dim as f32;
    let var = pre.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / out_dim as f32;
    let inv_std = 1.0 / (var + 1e-5).sqrt();
    let mut out = vec![0.0f32; out_dim];
    for o in 0..out_dim {
        let norm = (pre[o] - mean) * inv_std * ln_w[o] + ln_b[o];
        out[o] = if norm > 0.0 { norm } else { 0.0 };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Score and loudness sequences of real tries and of music and talk, with the frames the Python rule fired on.
    #[test]
    fn confirm_matches_the_python_rule() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../assets/confirm_vectors.json")).unwrap();
        let list = |x: &serde_json::Value| -> Vec<f32> { x.as_array().unwrap().iter().map(|n| n.as_f64().unwrap() as f32).collect() };
        let mut rules = std::collections::BTreeMap::new();
        for (n, seq) in v["seqs"].as_array().unwrap().iter().enumerate() {
            let (p, db) = (list(&seq["p"]), list(&seq["db"]));
            let mut c = Confirm::default();
            let mut got = Vec::new();
            for (j, &level) in db.iter().enumerate() {
                c.push_level(level);
                // a score needs 16 embeddings, one per chunk
                if j >= 15 && j - 15 < p.len() {
                    if let Some((rule, _)) = c.step(p[j - 15], 0.86) {
                        *rules.entry(rule).or_insert(0) += 1;
                        got.push((j - 15) as f32);
                    }
                }
            }
            assert_eq!(got, list(&seq["fires"]), "sequence {}", n);
        }
        println!("{:?}", rules);
        assert!(rules.contains_key(RULE_ALONE) && rules.contains_key(RULE_QUIET) && rules.contains_key(RULE_RETRY));
    }

    /// 0.81 on two frames, with the room as loud before it: no wake, but one when the call before it came to nothing.
    #[test]
    fn the_call_after_one_that_came_to_nothing() {
        let fires = |in_vain: u64, quiet: usize| {
            let mut c = Confirm { in_vain_until: in_vain, ..Confirm::default() };
            let mut rules = Vec::new();
            for p in std::iter::repeat(0.02).take(quiet).chain([0.3, 0.81, 0.81, 0.2]).chain(std::iter::repeat(0.02).take(30)).chain([0.4, 0.6, 0.2]) {
                c.push_level(-30.0);
                rules.extend(c.step(p, 0.86).map(|(rule, _)| rule));
            }
            rules
        };
        assert_eq!(fires(0, 40), [RULE_RETRY], "only the second of the two moments");
        // once: the frames after the wake are his to listen to, and the next moment is a first try again
        assert_eq!(fires(190, 40), [RULE_RETRY]);
        let first = |in_vain: u64, quiet: usize| {
            let mut c = Confirm { in_vain_until: in_vain, ..Confirm::default() };
            std::iter::repeat(0.02).take(quiet).chain([0.3, 0.81, 0.81, 0.2]).any(|p| {
                c.push_level(-30.0);
                c.step(p, 0.86).is_some()
            })
        };
        assert!(first(190, 40) && !first(0, 40) && !first(190, 200));
    }
}
