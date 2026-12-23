//! Hears "Hey Mimir" while Mimir himself is talking, and in the moment after he stops.
//!
//! The microphone hears Mimir's voice from the speakers, often louder than the user. But Mimir knows every sample he
//! plays, so his voice can be taken out: each sentence is lined up with the microphone (`find_shift`), a filter learns
//! what the speakers and the room do to it (`Canceller`), and what the filter expects is subtracted. What is left is
//! the user and the room, and that goes to the usual wake word detector.
//!
//! Only the user counts. A hit is dropped when nothing in it is louder than the remains of his own voice
//! (`Ear::is_user`), so "just say Hey Mimir" in one of his answers does not wake him.
//!
//! Simulated in 321 rooms with the user's recordings (23 Dec): over his voice the detector alone heard 0 to 25 of 100
//! tries. This hears all of them when the user is much louder than he is at the microphone, 80 to 90 when he is a
//! little louder than the user, 75 to 87 when he is much louder, and 95 right after he stopped. His own voice set it
//! off in none. It runs on the thread that talks, in the waits of the playback loop, from his first word to 1.5 s
//! after his last one, and costs 2 to 3 % of one processor core during that time.

use crate::audio::{self, SoftMicAgc};
use crate::kws::{NeuralWakeHit, NeuralWakeSpotter, RULE_ALONE};
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

type C32 = Complex<f32>;

const RATE: usize = 16_000;
/// A microphone chunk, 80 ms
const CHUNK: usize = 1280;
/// The filter works in steps of 16 ms and covers 12 of them: 192 ms of speakers and room
const BLOCK: usize = 256;
const PARTS: usize = 12;
const BINS: usize = BLOCK + 1;
/// Every chunk the filter goes over the last 0.5 s once more, so it learns a room within his first sentence
const AGAIN: usize = 32;
/// Spectra kept: enough for the parts and the second look
const RING: usize = 64;
/// How much the room may change from step to step, and how much sound that is not his slows the learning
const STEADY: f32 = 0.995 * 0.995;
const CAUTION: f32 = 2.0;
/// How far off a filter that knows nothing yet may be
const UNSURE: f32 = 3e-3;
/// The echo begins this far into the filter
const MARGIN: usize = 96;
/// His voice arrives at the microphone at most this late
const LATEST: usize = RATE;
/// A match this many times above the others is the right place (without any echo it stays below 7.7)
const CLEAR: f32 = 9.0;
/// Sound needed to look for the place, and after how much his voice counts as not audible (headphones)
const LOOK_FROM: usize = 4000;
const LOOK_UNTIL: usize = 20_000;
/// The ear stays open this long after his last word: the detector looks back that far
const AFTERWARDS: usize = RATE * 3 / 2;
/// A chunk this many times louder than the remains of his voice belongs to the user, at least and at most
const LOUDER: std::ops::RangeInclusive<f32> = 0.4..=1.2;
/// Chunks of the user's voice a "Hey Mimir" needs
const USER_CHUNKS: usize = 3;
/// Chunks of his voice (80 ms each) after which the filter knows a room well enough
const LEARNS_FOR: usize = 5;

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// Sound on the microphone's clock, without the part nobody needs any more.
#[derive(Default)]
struct Track {
    from: usize,
    data: Vec<f32>,
}

impl Track {
    fn end(&self) -> usize {
        self.from + self.data.len()
    }

    /// Copies the sound from `at` on into `out`; silence where there is none.
    fn read(&self, at: usize, out: &mut [f32]) {
        for (i, o) in out.iter_mut().enumerate() {
            *o = (at + i).checked_sub(self.from).and_then(|k| self.data.get(k)).copied().unwrap_or(0.0);
        }
    }

    fn part(&self, from: usize, to: usize) -> &[f32] {
        let n = self.data.len();
        &self.data[from.saturating_sub(self.from).min(n)..to.saturating_sub(self.from).min(n)]
    }

    fn add(&mut self, at: usize, sound: &[f32]) {
        let skip = self.from.saturating_sub(at);
        let at = at.max(self.from) - self.from;
        let sound = &sound[skip.min(sound.len())..];
        if self.data.len() < at + sound.len() {
            self.data.resize(at + sound.len(), 0.0);
        }
        for (d, s) in self.data[at..].iter_mut().zip(sound) {
            *d += s;
        }
    }

    fn cut_from(&mut self, at: usize) {
        self.data.truncate(at.saturating_sub(self.from));
    }

    fn forget_before(&mut self, at: usize) {
        let n = at.saturating_sub(self.from).min(self.data.len());
        // now and then, not at every chunk
        if n > RATE * 2 {
            self.data.drain(..n);
            self.from += n;
        }
    }
}

/// Learns what the speakers and the room do to Mimir's voice, and takes it out of the microphone's sound: a Kalman
/// filter in the frequency domain, which slows down by itself while somebody else is talking.
struct Canceller {
    forward: Arc<dyn Fft<f32>>,
    back: Arc<dyn Fft<f32>>,
    work: Vec<C32>,
    scratch: Vec<C32>,
    /// The echo's path, `PARTS` steps of `BINS` frequencies, and how unsure each value still is
    path: Vec<C32>,
    unsure: Vec<f32>,
    /// Loudness of what is not his voice, per frequency
    rest: Vec<f32>,
    learnt: bool,
    tidy: usize,
    /// Spectra of his voice by block number
    spectra: Vec<(usize, Vec<C32>)>,
}

impl Canceller {
    fn new(planner: &mut FftPlanner<f32>) -> Self {
        let (forward, back) = (planner.plan_fft_forward(2 * BLOCK), planner.plan_fft_inverse(2 * BLOCK));
        let need = forward.get_inplace_scratch_len().max(back.get_inplace_scratch_len());
        Canceller {
            forward,
            back,
            work: vec![C32::default(); 2 * BLOCK],
            scratch: vec![C32::default(); need],
            path: vec![C32::default(); PARTS * BINS],
            unsure: vec![UNSURE; PARTS * BINS],
            rest: vec![0.0; BINS],
            learnt: false,
            tidy: 0,
            spectra: vec![(usize::MAX, vec![C32::default(); BINS]); RING],
        }
    }

    /// Forgets the room: what it learnt makes things worse (the volume was turned down, headphones).
    fn forget(&mut self) {
        self.path.fill(C32::default());
        self.unsure.fill(UNSURE);
        self.learnt = false;
    }

    /// Learns as quickly as at first, from where it is (the volume was turned up).
    fn doubt(&mut self) {
        self.unsure.iter_mut().for_each(|u| *u = u.max(UNSURE));
    }

    /// Before a new answer: the room is probably the same, but not surely.
    fn new_talk(&mut self) {
        for (u, h) in self.unsure.iter_mut().zip(&self.path) {
            *u = if self.learnt { (0.3 * h.norm_sqr()).max(1e-6) } else { UNSURE };
        }
        self.redo_from(0);
    }

    /// His voice changed from this block on (a sentence was put in its place).
    fn redo_from(&mut self, block: usize) {
        for (b, _) in &mut self.spectra {
            if *b != usize::MAX && *b >= block {
                *b = usize::MAX;
            }
        }
    }

    fn spectrum(&mut self, block: usize, his: &Track) {
        let slot = block % RING;
        if self.spectra[slot].0 == block {
            return;
        }
        let mut sound = [0.0f32; 2 * BLOCK];
        if block == 0 {
            his.read(0, &mut sound[BLOCK..]);
        } else {
            his.read((block - 1) * BLOCK, &mut sound);
        }
        for (w, s) in self.work.iter_mut().zip(sound) {
            *w = C32::new(s, 0.0);
        }
        self.forward.process_with_scratch(&mut self.work, &mut self.scratch);
        self.spectra[slot].0 = block;
        self.spectra[slot].1.copy_from_slice(&self.work[..BINS]);
    }

    /// Fills the mirrored half and goes back to sound (in the real part of `work`).
    fn to_sound(&mut self) {
        for k in 1..BLOCK {
            self.work[2 * BLOCK - k] = self.work[k].conj();
        }
        self.back.process_with_scratch(&mut self.work, &mut self.scratch);
        let scale = 1.0 / (2 * BLOCK) as f32;
        self.work.iter_mut().for_each(|v| *v = C32::new(v.re * scale, 0.0));
    }

    /// One step: what is left of the microphone's sound without his voice, and the echo that was taken out.
    fn step(&mut self, block: usize, his: &Track, mic: &Track, learn: bool) -> ([f32; BLOCK], [f32; BLOCK]) {
        for p in 0..PARTS.min(block + 1) {
            self.spectrum(block - p, his);
        }
        let mut sum = [C32::default(); BINS];
        let mut any = false;
        for p in 0..PARTS.min(block + 1) {
            let x = &self.spectra[(block - p) % RING].1;
            any |= x.iter().any(|v| v.re.abs() + v.im.abs() > 1e-6);
            for ((s, h), x) in sum.iter_mut().zip(&self.path[p * BINS..(p + 1) * BINS]).zip(x) {
                *s += h * x;
            }
        }
        let (mut left, mut echo) = ([0.0f32; BLOCK], [0.0f32; BLOCK]);
        mic.read(block * BLOCK, &mut left);
        if !any {
            return (left, echo);
        }
        self.work[..BINS].copy_from_slice(&sum);
        self.to_sound();
        for k in 0..BLOCK {
            echo[k] = self.work[BLOCK + k].re;
            left[k] -= echo[k];
        }
        if learn {
            self.learn(block, &left);
        }
        (left, echo)
    }

    fn learn(&mut self, block: usize, left: &[f32; BLOCK]) {
        self.work[..BLOCK].fill(C32::default());
        for (w, e) in self.work[BLOCK..].iter_mut().zip(left) {
            *w = C32::new(*e, 0.0);
        }
        self.forward.process_with_scratch(&mut self.work, &mut self.scratch);
        let mut e = [C32::default(); BINS];
        e.copy_from_slice(&self.work[..BINS]);
        // what the filter could not explain so far, in all
        let mut total = [0.0f32; BINS];
        for k in 0..BINS {
            let now = e[k].norm_sqr();
            self.rest[k] = if self.learnt { 0.8 * self.rest[k] + 0.2 * now } else { now };
            total[k] = CAUTION * self.rest[k].max(0.5 * now) + 1e-12;
        }
        self.learnt = true;
        let parts = PARTS.min(block + 1);
        for p in 0..parts {
            let x = &self.spectra[(block - p) % RING].1;
            for ((t, u), x) in total.iter_mut().zip(&self.unsure[p * BINS..(p + 1) * BINS]).zip(x) {
                *t += u * x.norm_sqr();
            }
        }
        for p in 0..parts {
            let x = &self.spectra[(block - p) % RING].1;
            let (path, unsure) = (&mut self.path[p * BINS..(p + 1) * BINS], &mut self.unsure[p * BINS..(p + 1) * BINS]);
            for k in 0..BINS {
                let step = unsure[k] / total[k];
                let h2 = path[k].norm_sqr();
                unsure[k] = STEADY * (1.0 - 0.5 * step * x[k].norm_sqr()) * unsure[k] + (1.0 - STEADY) * h2 + 1e-12;
                path[k] += x[k].conj() * e[k] * step;
            }
        }
        // Each part may only reach over its own 16 ms: one part is put right per step
        let p = self.tidy % PARTS;
        self.tidy += 1;
        self.work[..BINS].copy_from_slice(&self.path[p * BINS..(p + 1) * BINS]);
        self.to_sound();
        self.work[BLOCK..].fill(C32::default());
        self.forward.process_with_scratch(&mut self.work, &mut self.scratch);
        self.path[p * BINS..(p + 1) * BINS].copy_from_slice(&self.work[..BINS]);
    }
}

/// How much later than `his` the same sound is in `mic` (samples), and how clearly this place stands out.
fn find_shift(planner: &mut FftPlanner<f32>, mic: &[f32], his: &[f32]) -> (usize, f32) {
    let n = (mic.len() + his.len()).next_power_of_two();
    let forward = planner.plan_fft_forward(n);
    let spectrum = |x: &[f32]| {
        let mut b: Vec<C32> = x.iter().map(|v| C32::new(*v, 0.0)).collect();
        b.resize(n, C32::default());
        forward.process(&mut b);
        b
    };
    let (m, z) = (spectrum(mic), spectrum(his));
    // Every frequency of speech (200 Hz to 5 kHz) counts nearly the same, so the match is one sharp peak
    let band = 200 * n / RATE + 1..5000 * n / RATE;
    let mut c = vec![C32::default(); n];
    let mut mean = 0.0f32;
    for k in band.clone() {
        c[k] = m[k] * z[k].conj();
        mean += c[k].norm().powf(0.9) / band.len() as f32;
    }
    for k in band {
        c[k] = c[k] / (c[k].norm().powf(0.9) + 0.02 * mean + 1e-30);
        c[n - k] = c[k].conj();
    }
    planner.plan_fft_inverse(n).process(&mut c);
    let v: Vec<f32> = c[..LATEST.min(mic.len())].iter().map(|v| v.re).collect();
    let best = (0..v.len()).max_by(|a, b| v[*a].total_cmp(&v[*b])).unwrap_or(0);
    let far: Vec<f32> = v.iter().enumerate().filter(|(i, _)| i.abs_diff(best) > 24).map(|(_, x)| *x).collect();
    (best, v.get(best).copied().unwrap_or(0.0) / (rms(&far) + 1e-12))
}

/// To 16 kHz: a windowed sinc, eight zero crossings to each side.
fn to_16k(pcm: &[f32], sr: u32) -> Vec<f32> {
    use std::f64::consts::{FRAC_PI_2, PI};
    let sr = sr.max(8000) as usize;
    if sr == RATE {
        return pcm.to_vec();
    }
    let cut = (RATE as f64 / sr as f64).min(1.0) * 0.96;
    let reach = (8.0 / cut).ceil() as usize;
    // Output sample i lies at i * sr / RATE: only a few different places between two input samples (one at 32 kHz)
    let (mut a, mut b) = (sr, RATE);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    let places = RATE / a;
    let table: Vec<Vec<f32>> = (0..places)
        .map(|i| {
            let between = (i * sr % RATE) as f64 / RATE as f64;
            (0..2 * reach)
                .map(|k| {
                    let t = (k as f64 + 1.0 - reach as f64 - between) * cut;
                    let sinc = if t.abs() < 1e-9 { 1.0 } else { (PI * t).sin() / (PI * t) };
                    let window = (FRAC_PI_2 * (t / 8.0).clamp(-1.0, 1.0)).cos().powi(2);
                    (sinc * window * cut) as f32
                })
                .collect()
        })
        .collect();
    (0..pcm.len() * RATE / sr)
        .map(|i| {
            let mid = i * sr / RATE + 1;
            let skip = reach.saturating_sub(mid);
            let from = (mid + skip - reach).min(pcm.len());
            table[i % places][skip..].iter().zip(&pcm[from..]).map(|(t, s)| t * s).sum()
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Place {
    /// Not looked for yet, or too little sound so far
    Open,
    /// Arrives this many samples after it was sent to the speakers
    Late(usize),
    /// The microphone does not hear it: headphones, or the volume is at zero
    Silent,
}

struct Sentence {
    /// The microphone's clock when it was sent to the speakers
    at: usize,
    sound: Vec<f32>,
    /// The first sample that can be heard
    loud_from: usize,
    place: Place,
    /// He says his own name in it
    named: bool,
}

/// Loudness of one chunk: without his voice, and his voice as the microphone hears it.
#[derive(Clone, Copy, Default)]
struct Level {
    left: f32,
    echo: f32,
    /// The filter does not know the room yet, so what is left is still mostly him
    learning: bool,
    /// He may be saying his name in it, although his voice could not be found
    unsure_name: bool,
}

/// "Hey Mimir", heard while he was talking or right after.
pub struct Call {
    pub hit: NeuralWakeHit,
    /// The last chunks with their loudness, without his voice, as the standby loop keeps them
    pub heard: VecDeque<(Vec<f32>, f32)>,
    /// His voice was in it, and it was checked that the user's was too
    pub over_him: bool,
}

pub struct Ear {
    planner: FftPlanner<f32>,
    canceller: Canceller,
    agc: SoftMicAgc,
    mic: Track,
    /// His voice where the microphone hears it
    his: Track,
    sentences: Vec<Sentence>,
    /// How late his voice was last time
    late: Option<usize>,
    /// The microphone's sound up to here went through the filter / to the detector
    done: usize,
    levels: VecDeque<Level>,
    heard: VecDeque<(Vec<f32>, f32)>,
    /// Chunks in a row the filter made louder instead of quieter
    worse: usize,
    /// Energy with him in it, before and after, over the first chunks of an answer (then none)
    unexplained: Option<(f32, f32, usize)>,
    /// Chunks with his voice the filter has learnt from since it knew nothing
    learnt: usize,
    call: Option<Call>,
    /// For the log: energy of his voice before and after, over the chunks where only he can be heard
    energy: (f64, f64, usize),
    /// Also for the log: hits that were his own voice, and the best score that was no hit
    own: usize,
    near: f32,
    /// ... and "Hey Mimir" while he was thinking, answered with the answer
    waited: usize,
}

impl Ear {
    pub fn new() -> Self {
        let mut planner = FftPlanner::new();
        Ear {
            canceller: Canceller::new(&mut planner),
            planner,
            agc: SoftMicAgc::new(),
            mic: Track::default(),
            his: Track::default(),
            sentences: Vec::new(),
            late: None,
            done: 0,
            levels: VecDeque::new(),
            heard: VecDeque::new(),
            worse: 0,
            unexplained: None,
            learnt: 0,
            call: None,
            energy: (0.0, 0.0, 0),
            own: 0,
            near: 0.0,
            waited: 0,
        }
    }

    /// He starts to talk. The room and the delay he learnt before stay.
    pub fn begin(&mut self, room_level: f32) {
        self.agc = SoftMicAgc::new();
        self.agc.baseline_raw_rms = room_level;
        self.mic = Track::default();
        self.his = Track::default();
        self.sentences.clear();
        self.done = 0;
        self.levels.clear();
        self.heard.clear();
        self.worse = 0;
        self.unexplained = Some((0.0, 0.0, 0));
        self.call = None;
        self.energy = (0.0, 0.0, 0);
        self.own = 0;
        self.near = 0.0;
        self.waited = 0;
        self.canceller.new_talk();
    }

    /// A sentence goes to the speakers now, `since` samples after the last microphone chunk came in.
    pub fn plays(&mut self, pcm: &[f32], sr: u32, since: usize, named: bool) {
        let sound = to_16k(pcm, sr);
        let Some(loud_from) = sound.iter().position(|v| v.abs() > 0.02) else { return };
        self.sentences.push(Sentence { at: self.mic.end() + since, sound, loud_from, place: Place::Open, named });
    }

    /// He was cut short, `since` samples after the last chunk: the rest of the sentence was never played.
    pub fn stops(&mut self, since: usize) {
        let now = self.mic.end() + since;
        // what the sound card still had in hand comes out after all
        let last = now + self.late.unwrap_or(0) + RATE / 50;
        self.his.cut_from(last.saturating_sub(MARGIN));
        self.canceller.redo_from(last.saturating_sub(MARGIN) / BLOCK);
        for s in &mut self.sentences {
            s.sound.truncate(now.saturating_sub(s.at));
        }
        self.sentences.retain(|s| s.place != Place::Open || s.sound.len() > s.loud_from);
    }

    /// The microphone's clock up to which his voice can be heard.
    fn his_end(&self) -> usize {
        let late = self.late.unwrap_or(RATE / 5);
        self.sentences.iter().map(|s| s.at + s.sound.len() + late).max().unwrap_or(0)
    }

    /// His last word is so long ago that it is out of the detector too.
    pub fn is_over(&self) -> bool {
        self.done >= self.his_end() + AFTERWARDS
    }

    /// Takes in a chunk as the microphone delivers it.
    pub fn take_in(&mut self, mut chunk: Vec<f32>) {
        // a short chunk would shift the clock
        chunk.resize(CHUNK, 0.0);
        self.agc.process_for_kws(&mut chunk);
        self.mic.data.extend_from_slice(&chunk);
    }

    /// Looks for the place of every sentence that may be in the next chunk. False: more sound is needed first.
    /// `now`: the chunk cannot wait for that.
    fn line_up(&mut self, now: bool) -> bool {
        let end = self.done + CHUNK;
        // his voice starts at least this late, going by the last time
        let soonest = self.late.map_or(0, |l| l.saturating_sub(RATE * 3 / 20));
        let Some(i) = self.sentences.iter().position(|s| s.place == Place::Open && end > s.at + s.loud_from + soonest) else {
            return true;
        };
        let from = self.sentences[i].at + self.sentences[i].loud_from;
        let have = self.mic.end().saturating_sub(from).min(LOOK_UNTIL + LATEST);
        let quiet = rms(self.mic.part(self.done, end)) < self.agc.baseline_raw_rms * 2.0;
        if have < LOOK_FROM {
            // nothing to be heard in this chunk, so nothing to take out of it
            return quiet || now;
        }
        let s = &self.sentences[i];
        let his = &s.sound[s.loud_from..(s.loud_from + have).min(s.sound.len())];
        let (shift, clear) = find_shift(&mut self.planner, self.mic.part(from, from + have), his);
        if clear >= CLEAR {
            self.sentences[i].place = Place::Late(shift);
            self.late = Some(shift);
            let at = (self.sentences[i].at + shift).saturating_sub(MARGIN);
            self.his.add(at, &self.sentences[i].sound);
            self.canceller.redo_from(at / BLOCK);
        } else if have >= LOOK_UNTIL {
            self.sentences[i].place = Place::Silent;
        } else {
            return quiet || now;
        }
        // there may be another sentence in this chunk
        self.line_up(now)
    }

    /// Takes his voice out of the next chunk, if there is a whole one and his sentences are in their places.
    fn clean_next(&mut self, now: bool) -> Option<Vec<f32>> {
        if self.done + CHUNK > self.mic.end() || !self.line_up(now) {
            return None;
        }
        let (from, to) = (self.done, self.done + CHUNK);
        self.done = to;
        let mut left = self.mic.part(from, to).to_vec();
        let before = rms(&left);
        let mut echo_level = 0.0;
        if self.his.part(from.saturating_sub((PARTS + 1) * BLOCK), to).iter().any(|v| v.abs() > 1e-4) {
            let (first, last) = (from / BLOCK, to / BLOCK);
            for b in first..last {
                self.canceller.step(b, &self.his, &self.mic, true);
            }
            for b in first.saturating_sub(AGAIN).max(self.mic.from.div_ceil(BLOCK))..last {
                self.canceller.step(b, &self.his, &self.mic, true);
            }
            let mut echo = vec![0.0f32; CHUNK];
            let mut cleaned = vec![0.0f32; CHUNK];
            for (i, b) in (first..last).enumerate() {
                let (l, e) = self.canceller.step(b, &self.his, &self.mic, false);
                cleaned[i * BLOCK..(i + 1) * BLOCK].copy_from_slice(&l);
                echo[i * BLOCK..(i + 1) * BLOCK].copy_from_slice(&e);
            }
            echo_level = rms(&echo);
            let after = rms(&cleaned);
            if after <= before {
                left = cleaned;
            }
            if rms(self.his.part(from, to)) > 0.01 {
                // the room is not what it was?
                self.worse = if after > before * 1.1 { self.worse + 1 } else { 0 };
                if self.worse >= 3 {
                    self.canceller.forget();
                    (self.worse, self.learnt) = (0, 0);
                }
                self.learnt += 1;
                if let Some((b, a, n)) = &mut self.unexplained {
                    (*b, *a, *n) = (*b + before * before, *a + after * after, *n + 1);
                    if *n >= LEARNS_FOR {
                        let doubt = *a > *b * 0.4;
                        self.unexplained = None;
                        if doubt {
                            self.canceller.doubt();
                            self.levels.iter_mut().rev().take(LEARNS_FOR).for_each(|l| l.learning = true);
                        }
                    }
                }
            }
        }
        let level = Level {
            left: rms(&left),
            echo: echo_level,
            learning: echo_level > 0.0 && self.learnt <= LEARNS_FOR,
            unsure_name: self.sentences.iter().any(|s| {
                s.named && s.place == Place::Silent && to > s.at + s.loud_from && from < s.at + s.sound.len() + LATEST / 2
            }),
        };
        if level.echo > self.agc.baseline_raw_rms * 4.0 {
            self.energy.0 += (before * before) as f64;
            self.energy.1 += (level.left * level.left) as f64;
            self.energy.2 += 1;
        }
        self.levels.push_back(level);
        if self.levels.len() > 100 {
            self.levels.pop_front();
        }
        let keep = self.sentences.iter().filter(|s| s.place == Place::Open).map(|s| s.at).min().unwrap_or(usize::MAX);
        let old = self.done.saturating_sub((AGAIN + PARTS + 4) * BLOCK).min(keep);
        self.mic.forget_before(old);
        self.his.forget_before(old);
        Some(left)
    }

    /// Whether the last second holds more than the remains of his own voice: chunks that are clearly louder than
    /// what the filter usually leaves of him.
    fn is_user(&self, rule: &str) -> bool {
        let room = self.agc.baseline_raw_rms;
        // the "alone" rule fires a third of a second after the word
        let word = if rule == RULE_ALONE { 16 } else { 11 };
        let l = &self.levels;
        let n = l.len();
        let echo_near = |i: usize| l[i].echo.max(if i > 0 { l[i - 1].echo } else { 0.0 });
        let mut usual: Vec<f32> = (0..n.saturating_sub(word))
            .filter(|&i| !l[i].learning && echo_near(i) > room * 4.0)
            .map(|i| l[i].left / echo_near(i))
            .collect();
        usual.sort_by(f32::total_cmp);
        let remains = if usual.len() >= 8 { usual[usual.len() * 35 / 100] } else { 0.25 };
        let limit = (2.0 * remains).clamp(*LOUDER.start(), *LOUDER.end());
        let last = n.saturating_sub(word)..n;
        if last.clone().any(|i| l[i].unsure_name) {
            return false;
        }
        last.filter(|&i| !l[i].learning && l[i].left > room * 2.5 && l[i].left > limit * echo_near(i)).count() >= USER_CHUNKS
    }

    /// "Hey Mimir" while he was still thinking, and then nothing for 0.7 s or more: the user wonders where the answer
    /// is, and it is about to come. With words after it, it is a new request.
    fn is_impatience(&self) -> bool {
        if self.sentences.first().is_some_and(|s| self.done > s.at) {
            return false;
        }
        let until = self.sentences.first().map_or(self.mic.end(), |s| s.at.min(self.mic.end()));
        let after = self.mic.part(self.done, until);
        // the first two chunks may still be the word
        let loud = after.chunks(CHUNK).skip(2).filter(|c| rms(c) > self.agc.baseline_raw_rms * 2.5).count();
        after.len() >= 9 * CHUNK && loud < USER_CHUNKS
    }

    /// His voice was in the sound the detector just looked at.
    fn over_him(&self) -> bool {
        self.levels.iter().rev().take(24).any(|l| l.echo > self.agc.baseline_raw_rms * 2.0 || l.unsure_name)
    }

    /// Works off up to `most` chunks: takes his voice out and listens for the wake word. True once it was heard.
    pub fn listen(&mut self, kws: &mut NeuralWakeSpotter, most: usize) -> bool {
        for _ in 0..most {
            if self.call.is_some() {
                break;
            }
            let Some(left) = self.clean_next(false) else { break };
            let level = rms(&left);
            let hit = kws.feed(&left, level >= audio::audible_level(self.agc.baseline_raw_rms));
            if let Some((peak, _)) = kws.take_near_miss() {
                self.near = self.near.max(peak);
            }
            if self.heard.len() >= 30 {
                self.heard.pop_front();
            }
            self.heard.push_back((left, level));
            let Some(hit) = hit else { continue };
            let over_him = self.over_him();
            if over_him && !self.is_user(hit.rule) {
                self.own += 1;
                continue;
            }
            if self.is_impatience() {
                self.waited += 1;
                continue;
            }
            self.call = Some(Call { hit, heard: std::mem::take(&mut self.heard), over_him });
        }
        self.call.is_some()
    }

    /// The chunks nobody has listened to yet, without his voice, as the microphone would have delivered them.
    fn rest(&mut self) -> Vec<Vec<f32>> {
        let mut out = Vec::new();
        while let Some(left) = self.clean_next(true) {
            // the recorder doubles the level of what it gets
            out.push(left.into_iter().map(|v| v * 0.5).collect());
        }
        out
    }

    /// For the log: how loud his voice is at the microphone, how late, and how much of it is gone.
    pub fn summary(&self) -> Option<String> {
        let (before, after, n) = self.energy;
        let mut out = if n >= 5 {
            let db = 10.0 * (before / after.max(1e-12)).log10();
            let level = (before / n as f64).sqrt();
            format!("his voice at the microphone {:.4}, {} ms late, {:.0} dB taken out", level, self.late.unwrap_or(0) * 1000 / RATE, db)
        } else if self.sentences.iter().any(|s| s.place == Place::Silent) {
            "the microphone does not hear his voice".to_string()
        } else {
            return None;
        };
        if self.near > 0.0 {
            out.push_str(&format!(", closest to a \"Hey Mimir\" {:.2}", self.near));
        }
        if self.own > 0 {
            out.push_str(&format!(", his own voice ignored {} time(s)", self.own));
        }
        if self.waited > 0 {
            out.push_str(", \"Hey Mimir\" with nothing after it while he was thinking");
        }
        Some(out)
    }
}

/// The ear of the thread that talks and listens.
struct Live {
    ear: Ear,
    mic: Rc<Receiver<Vec<f32>>>,
    kws: Rc<RefCell<NeuralWakeSpotter>>,
    /// The microphone is switched off (Page Up hold)
    is_off: Box<dyn Fn() -> bool>,
    /// He is talking or stopped a moment ago, and every chunk since then went to the detector
    on: bool,
    /// His voice may still be in the chunks a recording gets
    tail: bool,
    /// When the last chunk came in
    last_in: Instant,
    /// Sound that was taken from the microphone but belongs to the recording after a call
    left_over: VecDeque<Vec<f32>>,
}

thread_local! {
    static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) };
}

impl Live {
    fn take(&mut self, chunk: Vec<f32>) {
        self.ear.take_in(chunk);
        self.last_in = Instant::now();
    }

    /// Takes everything the microphone has so far. False: nobody is to listen now.
    fn pull(&mut self) -> bool {
        if self.on && (self.is_off)() {
            self.on = false;
            self.tail = false;
        }
        while self.on {
            let Ok(c) = self.mic.try_recv() else { break };
            self.take(c);
        }
        self.on
    }

    /// Samples since the last chunk came in (a chunk is 80 ms).
    fn since(&self) -> usize {
        (self.last_in.elapsed().as_millis() as usize * RATE / 1000).min(CHUNK)
    }

    /// Listens to what came in, at most this many chunks. When the user said "Hey Mimir", he stops talking, and the
    /// sound after the word goes to the recording.
    fn listen(&mut self, most: usize) {
        if !self.pull() || !self.ear.listen(&mut self.kws.borrow_mut(), most) {
            return;
        }
        self.ear.stops(self.since());
        self.left_over = self.ear.rest().into();
        self.ends();
        audio::cut_pending_speech();
    }

    fn ends(&mut self) {
        if std::mem::take(&mut self.on) {
            if let Some(how) = self.ear.summary() {
                crate::log(&format!("Ear while he talked: {}", how));
            }
        }
    }
}

fn with<T>(f: impl FnOnce(&mut Live) -> T) -> Option<T> {
    LIVE.with(|l| l.borrow_mut().as_mut().map(f))
}

/// The microphone was opened (again). From now on this thread hears "Hey Mimir" while it talks.
pub fn open(mic: Rc<Receiver<Vec<f32>>>, kws: Rc<RefCell<NeuralWakeSpotter>>, is_off: impl Fn() -> bool + 'static) {
    LIVE.with(|l| {
        // the room he learnt is still the same one
        let mut ear = l.borrow_mut().take().map_or_else(Ear::new, |old| old.ear);
        ear.call = None;
        *l.borrow_mut() = Some(Live {
            ear,
            mic,
            kws,
            is_off: Box::new(is_off),
            on: false,
            tail: false,
            last_in: Instant::now(),
            left_over: VecDeque::new(),
        });
    });
}

/// He is about to talk. What was said while he was thinking is still in the microphone's queue and counts too.
pub fn talk_starts() {
    with(|l| {
        if (l.is_off)() {
            return;
        }
        if !l.on {
            l.ear.begin(audio::room_level());
            l.kws.borrow_mut().reset();
            l.left_over.clear();
            l.on = true;
        }
        l.tail = true;
    });
}

/// This sentence goes to the speakers right now.
pub fn plays(pcm: &[f32], sr: u32, named: bool) {
    with(|l| {
        if l.pull() {
            let since = l.since();
            l.ear.plays(pcm, sr, since, named);
        }
    });
}

/// The sentence was cut short.
pub fn stops() {
    with(|l| {
        if l.pull() {
            let since = l.since();
            l.ear.stops(since);
        }
    });
}

/// Called again and again while he talks: listens to what the microphone has. "Hey Mimir" cuts him short.
pub fn poll() {
    // a few chunks at a time, so his next sentence never waits for this
    with(|l| l.listen(3));
}

/// He has stopped. What the microphone heard so far is listened to instead of thrown away. False: nobody is
/// listening (another thread, the microphone is off, or he said nothing).
pub fn goes_on() -> bool {
    with(|l| {
        l.listen(usize::MAX);
        // whoever empties the microphone now takes sound the ear will never know of
        l.tail &= l.on || l.ear.call.is_some();
        l.on || l.ear.call.is_some()
    })
    .unwrap_or(false)
}

/// Whether the ear is still listening: he stopped less than 1.5 s ago, and nobody else took sound since.
pub fn is_on() -> bool {
    with(|l| l.on).unwrap_or(false)
}

/// The standby loop's turn while the ear is on: waits for a little sound and listens to it. Returns the last chunks
/// once his voice is out of the detector, for the loop to go on from there.
pub fn standby(wait: Duration) -> Option<VecDeque<(Vec<f32>, f32)>> {
    let mic = with(|l| l.mic.clone())?;
    let came = mic.recv_timeout(wait);
    with(|l| {
        match came {
            Ok(c) => l.take(c),
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => l.ends(),
        }
        l.listen(6);
        if l.ear.call.is_some() || (l.on && !l.ear.is_over()) {
            return None;
        }
        l.ends();
        l.tail = false;
        Some(std::mem::take(&mut l.ear.heard))
    })
    .flatten()
}

/// The user said "Hey Mimir", and nobody has asked for it yet.
pub fn has_call() -> bool {
    with(|l| l.ear.call.is_some()).unwrap_or(false)
}

pub fn take_call() -> Option<Call> {
    with(|l| l.ear.call.take()).flatten()
}

/// Nothing from before counts any more.
pub fn forget() {
    with(|l| {
        l.ends();
        l.tail = false;
        l.left_over.clear();
        l.ear.call = None;
    });
}

/// The next chunk for a recording: first what the ear has left over, then the microphone's, both without the end of
/// his own voice.
pub fn next_chunk(mic: &Receiver<Vec<f32>>, wait: Duration) -> Result<Vec<f32>, RecvTimeoutError> {
    let left_over = with(|l| {
        if l.on {
            l.left_over = l.ear.rest().into();
            l.ends();
        }
        l.left_over.pop_front()
    });
    if let Some(c) = left_over.flatten() {
        return Ok(c);
    }
    let chunk = mic.recv_timeout(wait)?;
    let cleaned = with(|l| {
        if !l.tail {
            return None;
        }
        l.take(chunk.clone());
        let cleaned = l.ear.rest().pop();
        l.tail = l.ear.done < l.ear.his_end() + RATE / 2;
        cleaned
    });
    Ok(cleaned.flatten().unwrap_or(chunk))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise with the ups and downs of speech; the same seed gives the same sound.
    fn talk(n: usize, seed: u64) -> Vec<f32> {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let (mut level, mut low) = (0.0f32, 0.0f32);
        (0..n)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let r = (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
                if i % 1600 == 0 {
                    level = 0.05 + 0.3 * ((x >> 20) & 0xff) as f32 / 255.0;
                }
                low = 0.7 * low + 0.3 * r;
                low * level * 2.0
            })
            .collect()
    }

    /// A speaker 90 ms late with two reflections, at a tenth of the level.
    fn through_room(his: &[f32], late: usize, n: usize) -> Vec<f32> {
        let at = |i: usize, d: usize| i.checked_sub(d).and_then(|k| his.get(k)).copied().unwrap_or(0.0);
        (0..n).map(|i| 0.1 * at(i, late) - 0.04 * at(i, late + 37) + 0.02 * at(i, late + 410)).collect()
    }

    #[test]
    fn a_sentence_is_found_in_the_microphone() {
        let his = talk(16_000, 5);
        let mut mic = through_room(&his, 1440, 12_000);
        for (m, u) in mic.iter_mut().zip(talk(12_000, 77)) {
            *m += u * 0.05;
        }
        let (shift, clear) = find_shift(&mut FftPlanner::new(), &mic, &his[..12_000]);
        assert!(shift.abs_diff(1440) <= 1, "{}", shift);
        assert!(clear > CLEAR, "{}", clear);
        // on headphones there is nothing to find
        let (_, clear) = find_shift(&mut FftPlanner::new(), &talk(12_000, 99), &his[..12_000]);
        assert!(clear < CLEAR, "{}", clear);
    }

    /// Plays two sentences into a made-up room and returns the ear with the chunks it got out of it.
    fn run(ear: &mut Ear, user: Option<(usize, f32)>, headphones: bool, named: bool) -> Vec<Vec<f32>> {
        let (a, b) = (talk(40_000, 11), talk(36_000, 12));
        let (at_a, at_b) = (4000usize, 48_000usize);
        let n = 80 * CHUNK;
        let mut mic = vec![0.0f32; n];
        if !headphones {
            for (at, s, late) in [(at_a, &a, 1440), (at_b, &b, 1525)] {
                for (m, e) in mic[at..].iter_mut().zip(through_room(s, late, n)) {
                    *m += e;
                }
            }
        }
        if let Some((from, level)) = user {
            for (m, u) in mic[from..from + 16_000].iter_mut().zip(talk(16_000, 21)) {
                *m += u * level;
            }
        }
        for (m, r) in mic.iter_mut().zip(talk(n, 31)) {
            *m += r * 0.0008;
        }
        ear.begin(0.0004);
        let mut out = Vec::new();
        for (i, c) in mic.chunks_exact(CHUNK).enumerate() {
            for (at, s) in [(at_a, &a), (at_b, &b)] {
                if (i * CHUNK..(i + 1) * CHUNK).contains(&at) {
                    ear.plays(s, 16_000, at - i * CHUNK, named);
                }
            }
            ear.take_in(c.to_vec());
            while let Some(c) = ear.clean_next(false) {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn his_voice_is_taken_out_and_the_users_stays() {
        let mut ear = Ear::new();
        let out = run(&mut ear, None, false, false);
        assert_eq!(ear.late, Some(1525));
        assert!(out.len() >= 79, "{} chunks came through", out.len());
        let gone = 10.0 * (ear.energy.0 / ear.energy.1).log10();
        assert!(gone > 12.0, "only {:.1} dB of his voice are gone", gone);
        assert!(!ear.is_user("2 frames"));
        assert!(ear.summary().unwrap().contains("95 ms late"), "{:?}", ear.summary());

        // the same room again: his voice is gone from the first word on, and the user talks over him
        let out = run(&mut ear, Some((56_000, 0.15)), false, false);
        let first: f32 = out[5..12].iter().map(|c| rms(c)).fold(0.0, f32::max);
        assert!(first < 0.006, "{}", first);
        let user = talk(16_000, 21);
        let heard: Vec<f32> = out[45..56].iter().flatten().copied().collect();
        let (mut xy, mut xx, mut yy) = (0.0f32, 0.0f32, 0.0f32);
        for (h, u) in heard.iter().zip(&user[45 * CHUNK - 56_000..]) {
            xy += h * u;
            xx += h * h;
            yy += u * u;
        }
        assert!(xy / (xx * yy).sqrt() > 0.9, "the user's voice came through as {:.2}", xy / (xx * yy).sqrt());
    }

    #[test]
    fn only_the_user_counts() {
        let mut ear = Ear::new();
        run(&mut ear, None, false, false);
        let quiet = Level { left: 0.0005, ..Level::default() };
        let him = Level { left: 0.002, echo: 0.012, ..quiet };
        let user = Level { left: 0.01, ..him };
        let set = |ear: &mut Ear, l: &[(Level, usize)]| {
            ear.levels = l.iter().flat_map(|(l, n)| std::iter::repeat(*l).take(*n)).collect();
        };
        set(&mut ear, &[(him, 40)]);
        assert!(!ear.is_user("2 frames"));
        // his last words, then silence
        set(&mut ear, &[(him, 30), (quiet, 8)]);
        assert!(!ear.is_user("after quiet"));
        set(&mut ear, &[(him, 30), (user, 5), (him, 3)]);
        assert!(ear.is_user("2 frames"));
        set(&mut ear, &[(him, 30), (quiet, 3), (Level { echo: 0.0, ..user }, 6)]);
        assert!(ear.is_user("after quiet"));
        // a room where the filter leaves half of him: he is not the user there either
        let half = Level { left: 0.006, ..him };
        set(&mut ear, &[(half, 40)]);
        assert!(!ear.is_user("2 frames"));
        // his first words ever, before the filter knows the room
        set(&mut ear, &[(quiet, 8), (Level { learning: true, ..user }, 5), (him, 5)]);
        assert!(!ear.is_user("2 frames"));
        // his voice could not be found, and he says his own name
        set(&mut ear, &[(Level { unsure_name: true, echo: 0.0, ..user }, 20)]);
        assert!(!ear.is_user("2 frames"));
    }

    /// The whole way with a made-up microphone: he talks, the user says "Hey Mimir" over it (a real recording, if there
    /// is one in tools/wake_retrain), and the recording that follows gets every chunk after the word, without him.
    #[test]
    fn what_comes_after_the_word_goes_to_the_recording() {
        let _turn = audio::ONE_TALKS.lock();
        let kws = Rc::new(RefCell::new(NeuralWakeSpotter::load_default(std::path::Path::new("..")).unwrap()));
        let (tx, rx) = std::sync::mpsc::channel();
        let mic = Rc::new(rx);
        let off = Rc::new(std::cell::Cell::new(false));
        let is_off = off.clone();
        open(mic.clone(), kws, move || is_off.get());
        // without a word from him nobody listens, and the chunks go to the recording as they are
        assert!(!goes_on() && !is_on());
        tx.send(vec![0.25; CHUNK]).unwrap();
        assert_eq!(next_chunk(&mic, Duration::ZERO).unwrap(), vec![0.25; CHUNK]);

        let his = talk(64_000, 5);
        let heard = through_room(&his, 1440, 64_000);
        let chunk = |i: usize| heard[i * CHUNK..(i + 1) * CHUNK].to_vec();
        talk_starts();
        plays(&his, 16_000, false);
        for i in 0..30 {
            tx.send(chunk(i)).unwrap();
            poll();
        }
        assert!(is_on() && !has_call());
        // the detector fires: the hit is made up, the rest is real
        with(|l| {
            let hit = NeuralWakeHit { tag: "HeyMimir".into(), rule: "2 frames", prob: 0.9, peak_prob: 0.9, rise_db: 9.0 };
            l.ear.call = Some(Call { hit, heard: std::mem::take(&mut l.ear.heard), over_him: true });
        });
        tx.send(chunk(30)).unwrap();
        tx.send(chunk(31)).unwrap();
        poll();
        assert!(audio::take_speech_cut(), "he goes on talking");
        assert!(has_call() && !is_on());
        assert!(goes_on(), "nothing may be thrown away now");
        assert_eq!(take_call().unwrap().heard.len(), 30);
        // the two chunks that were there already, then what comes in: his last words are taken out of all of them
        let mut levels = Vec::new();
        for i in 32..36 {
            tx.send(chunk(i)).unwrap();
        }
        while let Ok(c) = next_chunk(&mic, Duration::ZERO) {
            levels.push(rms(&c));
        }
        assert_eq!(levels.len(), 6);
        assert!(levels[..2].iter().all(|l| *l < rms(&chunk(30)) * 0.4), "{:?}", levels);

        // switched off with Page Up: he may still talk, but nobody listens
        off.set(true);
        talk_starts();
        plays(&his, 16_000, false);
        assert!(!is_on() && !goes_on());
        // and switched off while he talks
        off.set(false);
        talk_starts();
        assert!(is_on());
        off.set(true);
        poll();
        assert!(!is_on());
    }

    #[test]
    fn a_word_while_he_thinks_is_a_request_only_with_more_after_it() {
        let quiet = vec![0.0002f32; CHUNK];
        let voice = talk(CHUNK, 8);
        let ear_with = |after: &[&Vec<f32>]| {
            let mut ear = Ear::new();
            ear.begin(0.0004);
            for c in after {
                ear.take_in(c.to_vec());
            }
            ear
        };
        assert!(ear_with(&[&voice, &quiet, &quiet, &quiet, &quiet, &quiet, &quiet, &quiet, &quiet, &quiet]).is_impatience());
        // "Hey Mimir, turn it off"
        assert!(!ear_with(&[&voice, &quiet, &quiet, &voice, &voice, &voice, &voice, &quiet, &quiet, &quiet]).is_impatience());
        // said just now: the rest may still come
        assert!(!ear_with(&[&voice, &quiet, &quiet, &quiet]).is_impatience());
        // he talks already
        let mut ear = ear_with(&[]);
        ear.plays(&talk(16_000, 5), 16_000, 0, false);
        for _ in 0..12 {
            ear.take_in(quiet.clone());
        }
        ear.done = CHUNK;
        assert!(!ear.is_impatience());
    }

    #[test]
    fn headphones_change_nothing() {
        let mut ear = Ear::new();
        let out = run(&mut ear, Some((20_000, 0.15)), true, false);
        assert!(out.len() >= 79, "{} chunks came through", out.len());
        assert_eq!(ear.late, None);
        assert_eq!(ear.sentences[0].place, Place::Silent);
        let word: f32 = out[17..25].iter().map(|c| rms(c)).fold(0.0, f32::max);
        assert!(word > 0.01, "{}", word);
    }

    #[test]
    fn what_he_never_said_is_not_expected() {
        let mut ear = Ear::new();
        run(&mut ear, None, false, false);
        ear.begin(0.0004);
        let his = talk(48_000, 14);
        ear.plays(&his, 16_000, 0, false);
        let mic = through_room(&his, 1500, 16_000);
        for c in mic.chunks_exact(CHUNK) {
            ear.take_in(c.to_vec());
            while ear.clean_next(false).is_some() {}
        }
        assert!(ear.his.end() > 40_000);
        ear.stops(0);
        assert!(ear.his.end() < 18_500, "{}", ear.his.end());
        assert!(!ear.is_over());
        for _ in 0..24 {
            ear.take_in(vec![0.0; CHUNK]);
        }
        let rest = ear.rest();
        assert_eq!(rest.len(), 24);
        assert!(rest[6..].iter().all(|c| rms(c) < 0.001));
        assert!(ear.is_over());
    }

    fn next_due<'a>(todo: &mut VecDeque<(usize, &'a str)>, before: usize) -> Option<(usize, &'a str)> {
        if todo.front()?.0 >= before {
            return None;
        }
        todo.pop_front()
    }

    /// Simulated talks in simulated rooms, run through the ear chunk by chunk: how often the user is heard over his
    /// voice, and whether he ever wakes himself. EAR_SCENES is a folder with scenes_*.json (name, kind, per talk the
    /// [start, line] of each sentence, the span of the user's "Hey Mimir"), <name>_<talk>.i16 and <line>.f32 (32 kHz).
    #[test]
    #[ignore]
    fn simulated_rooms() {
        let dir = std::path::PathBuf::from(std::env::var("EAR_SCENES").expect("EAR_SCENES"));
        let part: usize = std::env::var("EAR_PART").ok().and_then(|p| p.parse().ok()).unwrap_or(0);
        let text = std::fs::read_to_string(dir.join(format!("scenes_{}.json", part))).unwrap();
        let scenes: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        // one scene in detail: "a092"
        let only = std::env::var("EAR_ONLY").ok();
        let line = |name: &str| -> Vec<f32> {
            let raw = std::fs::read(dir.join(format!("{}.f32", name))).unwrap();
            raw.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect()
        };
        let mut kws = NeuralWakeSpotter::load_default(std::path::Path::new("..")).unwrap();
        let (mut took, mut chunks) = (Duration::ZERO, 0usize);
        for s in &scenes {
            let name = s["name"].as_str().unwrap();
            if only.as_ref().is_some_and(|o| o != name) {
                continue;
            }
            let span = s["span"].as_array().map(|a| (a[0].as_i64().unwrap(), a[1].as_i64().unwrap()));
            let talks = s["talks"].as_array().unwrap();
            let mut known = Ear::new();
            for (tag, t, ear) in [("before", 0, None), ("later", 1, None), ("first", 1, Some(Ear::new()))] {
                let mut fresh = ear;
                let ear = fresh.as_mut().unwrap_or(&mut known);
                let raw = std::fs::read(dir.join(format!("{}_{}.i16", name, t))).unwrap();
                let mic: Vec<f32> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32767.0).collect();
                let mut todo: VecDeque<(usize, &str)> = talks[t]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| (p[0].as_u64().unwrap() as usize, p[1].as_str().unwrap()))
                    .collect();
                ear.begin(0.0003);
                kws.reset();
                let mut called = None;
                for (i, c) in mic.chunks_exact(CHUNK).enumerate() {
                    while let Some((at, l)) = next_due(&mut todo, (i + 1) * CHUNK) {
                        ear.plays(&line(l), 32_000, at - i * CHUNK, l.starts_with('m'));
                    }
                    ear.take_in(c.to_vec());
                    let t0 = Instant::now();
                    let hit = ear.listen(&mut kws, usize::MAX);
                    took += t0.elapsed();
                    chunks += 1;
                    if only.is_some() {
                        let l = ear.levels.back().copied().unwrap_or_default();
                        println!(
                            "{} {:3} mic {:.4} left {:.4} echo {:.4} score {:.2} own {} done {} worse {} late {:?}",
                            tag, i, rms(c) * 2.0, l.left, l.echo, kws.last_prob(), ear.own, ear.done / CHUNK, ear.worse, ear.late
                        );
                    }
                    if hit {
                        called = Some((ear.mic.end() as i64, ear.call.take().unwrap()));
                        break;
                    }
                }
                let what = match (&called, span.filter(|_| t == 1)) {
                    (Some((at, _)), Some((a, b))) if (a + 4000..=b + 14_400).contains(at) => "heard",
                    (Some(_), _) => "FALSE",
                    (None, Some(_)) => "missed",
                    (None, None) => "quiet",
                };
                let late = called.as_ref().zip(span).map_or(0, |((at, _), (_, b))| (at - b) / 16);
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    name,
                    s["kind"].as_str().unwrap(),
                    tag,
                    what,
                    late,
                    called.map_or(0.0, |(_, c)| c.hit.peak_prob),
                    ear.summary().unwrap_or_default()
                );
            }
        }
        println!("per chunk of 80 ms: {:.2} ms", took.as_secs_f64() * 1000.0 / chunks as f64);
    }

    /// A few of the simulated rooms by the clock, the way the playback loop and the standby loop do it: the microphone
    /// delivers a chunk every 80 ms, each scene on its own thread. EAR_SCENES as above, EAR_ONLY "a001,c010".
    #[test]
    #[ignore]
    fn simulated_rooms_by_the_clock() {
        let dir = std::path::PathBuf::from(std::env::var("EAR_SCENES").expect("EAR_SCENES"));
        let mut scenes: Vec<serde_json::Value> = Vec::new();
        for part in 0..6 {
            let text = std::fs::read_to_string(dir.join(format!("scenes_{}.json", part))).unwrap();
            scenes.extend(serde_json::from_str::<Vec<serde_json::Value>>(&text).unwrap());
        }
        let wanted = std::env::var("EAR_ONLY").expect("EAR_ONLY");
        let threads: Vec<_> = wanted
            .split(',')
            .map(|name| {
                let scene = scenes.iter().find(|s| s["name"] == name).unwrap_or_else(|| panic!("no scene {}", name)).clone();
                let dir = dir.clone();
                std::thread::spawn(move || by_the_clock(&dir, &scene))
            })
            .collect();
        for t in threads {
            println!("{}", t.join().unwrap());
        }
    }

    fn by_the_clock(dir: &std::path::Path, scene: &serde_json::Value) -> String {
        let name = scene["name"].as_str().unwrap();
        let raw = std::fs::read(dir.join(format!("{}_1.i16", name))).unwrap();
        let sound: Vec<f32> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32767.0).collect();
        let mut todo: VecDeque<(usize, Vec<f32>, bool)> = scene["talks"][1]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let line = p[1].as_str().unwrap();
                let raw = std::fs::read(dir.join(format!("{}.f32", line))).unwrap();
                let pcm = raw.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
                (p[0].as_u64().unwrap() as usize, pcm, line.starts_with('m'))
            })
            .collect();
        let kws = Rc::new(RefCell::new(NeuralWakeSpotter::load_default(std::path::Path::new("..")).unwrap()));
        let (tx, rx) = std::sync::mpsc::channel();
        let mic = Rc::new(rx);
        open(mic.clone(), kws, || false);
        let start = Instant::now();
        let at = move |samples: usize| start + Duration::from_micros(samples as u64 * 1_000_000 / RATE as u64);
        let length = sound.len();
        std::thread::spawn(move || {
            for (i, c) in sound.chunks_exact(CHUNK).enumerate() {
                std::thread::sleep(at((i + 1) * CHUNK).saturating_duration_since(Instant::now()));
                if tx.send(c.to_vec()).is_err() {
                    break;
                }
            }
        });
        talk_starts();
        // the slowest turn of the playback loop: a sentence must never wait for the ear
        let mut slowest = Duration::ZERO;
        while !has_call() && !todo.is_empty() {
            let (from, pcm, named) = todo.pop_front().unwrap();
            std::thread::sleep(at(from).saturating_duration_since(Instant::now()));
            plays(&pcm, 32_000, named);
            let end = Instant::now() + Duration::from_secs_f32(pcm.len() as f32 / 32_000.0);
            while !has_call() && Instant::now() < end {
                let t = Instant::now();
                poll();
                slowest = slowest.max(t.elapsed());
                std::thread::sleep(Duration::from_millis(4));
            }
        }
        goes_on();
        while !has_call() && is_on() && Instant::now() < at(length) {
            let _ = standby(Duration::from_millis(250));
        }
        let heard_at = start.elapsed().as_millis() as i64;
        let how = with(|l| l.ear.summary()).flatten().unwrap_or_default();
        let end = scene["span"][1].as_i64().map(|s| s / 16);
        let what = match (take_call(), end) {
            (Some(c), Some(end)) => format!("heard {} ms after the word ({:.2}, {})", heard_at - end, c.hit.peak_prob, c.hit.rule),
            (Some(_), None) => "FALSE".to_string(),
            (None, Some(_)) => "missed".to_string(),
            (None, None) => "quiet".to_string(),
        };
        format!("{} {}: {}; slowest turn {} ms; {}", name, scene["kind"].as_str().unwrap(), what, slowest.as_millis(), how)
    }

    #[test]
    fn sound_is_brought_to_16_khz() {
        for sr in [22_050u32, 32_000, 48_000] {
            let tone: Vec<f32> = (0..sr as usize).map(|i| (i as f32 / sr as f32 * 1000.0 * std::f32::consts::TAU).sin()).collect();
            let out = to_16k(&tone, sr);
            assert!(out.len().abs_diff(16_000) <= 1);
            let off = (200..15_800).map(|i| (out[i] - (i as f32 / 16.0 * std::f32::consts::TAU).sin()).abs()).fold(0.0, f32::max);
            assert!(off < 0.02, "{} Hz: {}", sr, off);
        }
    }
}
