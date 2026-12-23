//! What this PC itself plays while Mimir records: a song or a video is not the user talking.
//!
//! Windows keeps a level meter for the speakers (the green bars in the volume mixer). Mimir reads it 50 times a
//! second while it records and at no other time; no sound is captured. When the microphone's loudness goes up and
//! down with that meter, it hears the PC's own sound, and only the parts that are louder than the meter explains
//! are the user's voice. With nothing playing, or with headphones on, none of this has any effect.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Levels per 80 ms microphone chunk (one every 20 ms)
const PER_CHUNK: usize = 4;
/// Before 1.5 s there is too little to compare
const MIN_LEVELS: usize = 75;
/// From this match on (0 to 1) the microphone hears the PC's sound. Measured on songs and talk through a simulated
/// room: the PC alone 0.79 and up, the user over it 0.3 to 0.8, the PC on headphones below 0.55 (95 of 100).
pub const HEARS_PC: f32 = 0.60;
/// A part this much louder (natural log, 6 dB) than the PC's sound explains is the user
const LOUDER: f32 = 0.70;

/// The PC's levels since `start`, filled in by a thread that ends with this value.
pub struct PcSound {
    levels: Arc<Mutex<Vec<f32>>>,
    stop: Arc<AtomicBool>,
}

impl PcSound {
    pub fn start() -> Self {
        let p = PcSound { levels: Arc::default(), stop: Arc::default() };
        if !cfg!(test) {
            let (levels, stop) = (p.levels.clone(), p.stop.clone());
            std::thread::spawn(move || read_meter(&levels, &stop));
        }
        p
    }

    #[cfg(test)]
    pub fn feed(&self, peaks: &[f32]) {
        self.levels.lock().unwrap().extend_from_slice(peaks);
    }

    /// Compares the microphone's levels (`mic_levels`) with the PC's. None when the PC is not playing.
    pub fn judge(&self, mic: &[f32]) -> Option<Judged> {
        if mic.len() < MIN_LEVELS {
            return None;
        }
        judge(mic, &self.levels.lock().unwrap())
    }
}

impl Drop for PcSound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct Judged {
    /// How well the microphone follows the PC's sound, 0 to 1
    pub fits: f32,
    /// For each 80 ms chunk: louder than the PC's sound explains, so the user is talking
    pub voice: Vec<bool>,
}

impl Judged {
    /// Chunks with the user's voice, counted from chunk `from` on
    pub fn voice_chunks(&self, from: usize) -> usize {
        self.voice.iter().skip(from).filter(|v| **v).count()
    }

    /// Chunks since the user's voice was last heard, or since chunk `from`
    pub fn quiet_for(&self, from: usize) -> usize {
        self.voice.iter().skip(from).rev().take_while(|v| !**v).count()
    }
}

/// The loudness of a chunk in steps of 20 ms.
pub fn mic_levels(chunk: &[f32]) -> impl Iterator<Item = f32> + '_ {
    let step = (chunk.len() / PER_CHUNK).max(1);
    chunk.chunks_exact(step).take(PER_CHUNK).map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt())
}

/// Leaves only the quick ups and downs: each level minus the average of the second around it.
fn flatten(v: &[f32]) -> Vec<f32> {
    let mut sums = Vec::with_capacity(v.len() + 1);
    sums.push(0.0f64);
    for x in v {
        sums.push(sums[sums.len() - 1] + *x as f64);
    }
    (0..v.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(25), (i + 25).min(v.len()));
            v[i] - ((sums[b] - sums[a]) / (b - a) as f64) as f32
        })
        .collect()
}

fn judge(mic: &[f32], pc: &[f32]) -> Option<Judged> {
    let playing = pc.iter().filter(|p| **p > 0.004).count();
    if pc.len() < MIN_LEVELS || playing * 2 < pc.len() {
        return None;
    }
    let mic_ln: Vec<f32> = mic.iter().map(|v| (v + 2e-4).ln()).collect();
    let pc_ln: Vec<f32> = pc.iter().map(|v| (v + 1e-3).ln()).collect();
    // The microphone's chunks arrive late (up to a second right after the wake word): find the shift that fits best
    let (a, b) = (flatten(&mic_ln), flatten(&pc_ln));
    let (mut fits, mut shift) = (0.0f32, 0i32);
    for s in -50i32..=12 {
        let from = (-s).max(0) as usize;
        let to = (a.len() as i32).min(b.len() as i32 - s).max(0) as usize;
        if to < from + 50 {
            continue;
        }
        let n = (to - from) as f32;
        let (mut x, mut y, mut xx, mut yy, mut xy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for i in from..to {
            let (p, q) = (a[i], b[(i as i32 + s) as usize]);
            x += p;
            y += q;
            xx += p * p;
            yy += q * q;
            xy += p * q;
        }
        let c = (xy - x * y / n) / (((xx - x * x / n) * (yy - y * y / n)).max(1e-9)).sqrt();
        if c > fits {
            (fits, shift) = (c, s);
        }
    }
    // How loud the PC's sound arrives at the microphone, going by the loudest of the last 0.1 s (echo of the room).
    // The user's voice only ever adds to it, so the lower third of the differences is the PC alone.
    let above: Vec<Option<f32>> = (0..mic_ln.len())
        .map(|i| {
            let at = i as i32 + shift;
            let near = (at - 5).max(0)..(at + 2).clamp(0, pc_ln.len() as i32);
            let top = near.map(|k| pc_ln[k as usize]).fold(f32::MIN, f32::max);
            (top > -5.5).then(|| mic_ln[i] - top)
        })
        .collect();
    let mut known: Vec<f32> = above.iter().flatten().copied().collect();
    if known.len() < 40 {
        return None;
    }
    known.sort_by(f32::total_cmp);
    let usual = known[known.len() * 35 / 100];
    let voice = (0..mic_ln.len() / PER_CHUNK)
        .map(|c| {
            let k = c * PER_CHUNK..(c + 1) * PER_CHUNK;
            let up = k.filter(|&i| mic[i] > 0.0018 && above[i].map_or(true, |d| d - usual > LOUDER)).count();
            up >= 3
        })
        .collect();
    Some(Judged { fits, voice })
}

/// Reads the default speakers' level meter every 20 ms until `stop`.
fn read_meter(levels: &Mutex<Vec<f32>>, stop: &AtomicBool) {
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let meter = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole))
            .and_then(|d| d.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None));
        let Ok(meter) = meter else { return };
        let t0 = Instant::now();
        let mut n = 0u32;
        // a recording lasts about a minute at most, two when a tap of Page Up begins it anew
        while !stop.load(Ordering::Relaxed) && n < 50 * 130 {
            let peak = meter.GetPeakValue().unwrap_or(0.0);
            let due = (t0.elapsed().as_millis() / 20) as u32 + 1;
            if let Ok(mut l) = levels.lock() {
                // a late wake-up of this thread leaves no hole in the time line
                while n < due {
                    l.push(peak);
                    n += 1;
                }
            }
            std::thread::sleep((t0 + Duration::from_millis(20) * n).saturating_duration_since(Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up song or voice: a level per 20 ms that jumps about like syllables or beats do.
    fn ups_and_downs(n: usize, seed: u32) -> Vec<f32> {
        let mut x = seed;
        let mut level = 0.2f32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                if i % 7 == 0 {
                    level = 0.03 + 0.6 * ((x >> 16) as f32 / 65535.0).powi(2);
                }
                level
            })
            .collect()
    }

    #[test]
    fn the_pcs_own_song_is_not_the_user() {
        let song = ups_and_downs(400, 7);
        // the microphone hears it quieter and 0.3 s later
        let mic: Vec<f32> = (0..350).map(|i| if i < 15 { 0.0006 } else { song[i - 15] * 0.03 + 0.0006 }).collect();
        let late: Vec<f32> = song.clone();
        let j = judge(&mic, &late).expect("the PC is playing");
        assert!(j.fits > HEARS_PC, "{}", j.fits);
        assert!(j.voice_chunks(0) <= 2, "{} chunks taken for a voice", j.voice_chunks(0));

        // the user talks over it from 2.0 s to 3.2 s
        let voice = ups_and_downs(60, 99);
        let mut both = mic.clone();
        for (k, v) in voice.iter().enumerate() {
            both[100 + k] += 0.02 + v * 0.08;
        }
        let j = judge(&both, &late).expect("the PC is playing");
        let heard = j.voice[25..40].iter().filter(|v| **v).count();
        assert!(heard >= 12, "only {} of 15 chunks of the voice found", heard);
        assert!(j.quiet_for(0) >= 45, "{}", j.quiet_for(0));
        assert_eq!(j.quiet_for(70), j.voice.len() - 70);
    }

    /// The real meter, with a tone nobody hears (30 Hz, very quiet): on for 0.8 s, off for 0.6 s, on for 0.8 s.
    #[test]
    #[ignore]
    fn the_real_meter_follows_the_speakers() {
        let (levels, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let (l, s) = (levels.clone(), stop.clone());
        let reader = std::thread::spawn(move || read_meter(&l, &s));
        std::thread::sleep(Duration::from_millis(500));
        let tone: Vec<f32> = (0..(2.2 * 24000.0) as usize)
            .map(|i| {
                let t = i as f32 / 24000.0;
                let on = !(0.8..1.4).contains(&t);
                if on { 0.012 * (t * 30.0 * std::f32::consts::TAU).sin() } else { 0.0 }
            })
            .collect();
        crate::audio::play_f32_wasapi(&tone, 24000).expect("play");
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::Relaxed);
        reader.join().unwrap();
        let v = levels.lock().unwrap();
        println!("{} levels in 0.1 s steps:", v.len());
        println!("{}", v.chunks(5).map(|c| format!("{:.3}", c.iter().fold(0.0f32, |a, b| a.max(*b)))).collect::<Vec<_>>().join(" "));
        let on = v.iter().filter(|p| **p > 0.004).count();
        assert!((60..=150).contains(&on), "{} of {} levels showed the tone", on, v.len());
    }

    #[test]
    fn nothing_playing_changes_nothing() {
        assert!(judge(&ups_and_downs(300, 3), &vec![0.0; 320]).is_none());
        // headphones: the PC plays, but the microphone hears only the user
        let j = judge(&ups_and_downs(300, 3).iter().map(|v| v * 0.05).collect::<Vec<_>>(), &ups_and_downs(320, 1234));
        assert!(j.map_or(true, |j| j.fits < HEARS_PC));
    }
}
