//! Reads the words in a window with Windows' own text recognition: on this PC, no limit, a fraction of a second.
//! It finds what can be clicked in programs that do not tell Windows what is on them (Steam, Discord ...), and it
//! knows where every word is. The vision model does not: on 22 Dec its places were often hundreds of pixels off.

use crate::uia::{normalize_name, Control};
use std::time::Duration;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

type Rect = (i32, i32, i32, i32);

const LIMIT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
}

/// The words of a line, left to right.
pub type Line = Vec<Word>;

/// The lines of text in window `hwnd`, as far as it is on the monitor in front.
pub fn read_window(hwnd: isize) -> Result<Vec<Line>, String> {
    let _px = crate::screen::PhysicalPixels::new();
    let mon = crate::screen::front_monitor_rect()?;
    let r = crate::uia::window_rect(hwnd);
    read((r.0.max(mon.0), r.1.max(mon.1), r.2.min(mon.2), r.3.min(mon.3)))
}

/// What can be clicked in window `hwnd`: what the program tells Windows, and when that is next to nothing, the words
/// that stand in it.
pub fn controls_or_words(hwnd: isize) -> Result<Vec<Control>, String> {
    let mut all = crate::uia::list_controls(hwnd)?;
    if all.len() < 8 && !crate::pc::foreground_is_game() {
        all.extend(as_controls(&read_window(hwnd).unwrap_or_default()));
    }
    Ok(all)
}

/// The lines of text in `area` (real screen pixels). Runs on its own thread with a time limit.
pub fn read(area: Rect) -> Result<Vec<Line>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_now(area));
    });
    rx.recv_timeout(LIMIT).map_err(|_| "reading the screen took too long".to_string())?
}

fn read_now(area: Rect) -> Result<Vec<Line>, String> {
    let _px = crate::screen::PhysicalPixels::new();
    let (w, h) = ((area.2 - area.0) as u32, (area.3 - area.1) as u32);
    if w < 20 || h < 20 {
        return Err("the window is too small to read".into());
    }
    let bgra = {
        let _not_mine = crate::overlay::OutOfCapture::new();
        crate::screen::grab_plain(area.0, area.1, w, h)?
    };
    let lines = recognize(&bgra, w, h).map_err(|e| format!("Windows could not read the screen: {}", e.message()))?;
    let shift = |r: Rect| (r.0 + area.0, r.1 + area.1, r.2 + area.0, r.3 + area.1);
    Ok(lines.into_iter().map(|l| l.into_iter().map(|w| Word { rect: shift(w.rect), ..w }).collect()).collect())
}

/// Text on a screen is small for the recognition, so it gets the picture at twice the size, in grey.
fn recognize(bgra: &[u8], w: u32, h: u32) -> windows::core::Result<Vec<Line>> {
    let (gw, gh, grey) = grey_double(bgra, w, h);
    let data = DataWriter::new()?;
    data.WriteBytes(&grey)?;
    let picture = SoftwareBitmap::CreateCopyFromBuffer(&data.DetachBuffer()?, BitmapPixelFormat::Gray8, gw as i32, gh as i32)?;
    let found = OcrEngine::TryCreateFromUserProfileLanguages()?.RecognizeAsync(&picture)?.get()?;
    let mut lines = Vec::new();
    for line in found.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            let half = |v: f32| (v / 2.0).round() as i32;
            words.push(Word { text: word.Text()?.to_string(), rect: (half(r.X), half(r.Y), half(r.X + r.Width), half(r.Y + r.Height)) });
        }
        lines.push(words);
    }
    Ok(lines)
}

fn grey_double(bgra: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = (w as usize, h as usize);
    let small: Vec<u8> =
        bgra.chunks_exact(4).map(|p| ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8).collect();
    let mut big = vec![0u8; w * h * 4];
    for y in 0..h {
        let (row, next) = (&small[y * w..(y + 1) * w], &small[(y + 1).min(h - 1) * w..][..w]);
        let (top, bottom) = big[y * 4 * w..(y + 1) * 4 * w].split_at_mut(2 * w);
        for x in 0..w {
            let (a, b) = (row[x] as u16, row[(x + 1).min(w - 1)] as u16);
            let (c, d) = (next[x] as u16, next[(x + 1).min(w - 1)] as u16);
            top[2 * x] = a as u8;
            top[2 * x + 1] = ((a + b) / 2) as u8;
            bottom[2 * x] = ((a + c) / 2) as u8;
            bottom[2 * x + 1] = ((a + b + c + d) / 4) as u8;
        }
    }
    (2 * w as u32, 2 * h as u32, big)
}

fn around(words: &[Word]) -> Rect {
    words.iter().skip(1).fold(words[0].rect, |r, w| (r.0.min(w.rect.0), r.1.min(w.rect.1), r.2.max(w.rect.2), r.3.max(w.rect.3)))
}

fn joined(words: &[Word]) -> String {
    words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// Every place where `target` stands as whole words: "photos list" is found in "Photos list.txt 22-12".
pub fn find(lines: &[Line], target: &str) -> Vec<Control> {
    let want = normalize_name(target).replace(' ', "");
    if want.len() < 2 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for line in lines {
        // "plan.txt" is two words here, both in the same place
        let parts: Vec<(String, usize)> = line
            .iter()
            .enumerate()
            .flat_map(|(i, w)| normalize_name(&w.text).split_whitespace().map(|p| (p.to_string(), i)).collect::<Vec<_>>())
            .collect();
        let mut from = 0;
        while from < parts.len() {
            let mut have = String::new();
            let end = (from..parts.len()).find_map(|i| {
                have += &parts[i].0;
                (have == want || !want.starts_with(&have)).then_some((i, have == want))
            });
            match end {
                Some((i, true)) => {
                    let words = &line[parts[from].1..=parts[i].1];
                    hits.push(Control { name: joined(words), kind: "text", rect: around(words) });
                    from = i + 1;
                }
                _ => from += 1,
            }
        }
    }
    hits
}

/// The short lines, as things to click: a paragraph is not a button.
pub fn as_controls(lines: &[Line]) -> Vec<Control> {
    lines
        .iter()
        .filter(|l| !l.is_empty() && l.len() <= 6)
        .map(|l| Control { name: joined(l), kind: "text", rect: around(l) })
        .filter(|c| c.name.chars().filter(|ch| ch.is_alphanumeric()).count() >= 2 && c.name.len() <= 50)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, y: i32) -> Line {
        let mut x = 10;
        text.split(' ')
            .map(|t| {
                let w = Word { text: t.into(), rect: (x, y, x + 8 * t.len() as i32, y + 14) };
                x += 8 * t.len() as i32 + 6;
                w
            })
            .collect()
    }

    #[test]
    fn finds_whole_words() {
        let lines = [line("Photos list.txt 22-12-2026", 10), line("Library", 40), line("Open the Library folder", 70), line("Librarys", 90)];
        let hits = find(&lines, "library");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].rect, (10, 40, 66, 54));
        assert_eq!(find(&lines, "photos list.txt")[0].name, "Photos list.txt");
        assert_eq!(find(&lines, "Photos list")[0].name, "Photos list.txt");
        // one word on the screen, two in what was heard, and the other way round
        assert_eq!(find(&[line("Work shop", 5)], "Workshop").len(), 1);
        assert_eq!(find(&[line("Workshop", 5)], "work shop").len(), 1);
        for t in ["photo", "lib", "folder open", "", "a"] {
            assert!(find(&lines, t).is_empty(), "{}", t);
        }
        assert_eq!(as_controls(&[line("Library", 5), line("This is a long sentence with many words in it", 30), line("x", 60)]).len(), 1);
    }

    /// The pill shows the words he said, so "click the arrow buttons" found them there and clicked the pill (22 Dec).
    /// Shows the pill for a second, over the window in front.
    #[test]
    #[ignore]
    fn live_own_pill_is_not_read() {
        crate::overlay::start();
        std::thread::sleep(Duration::from_millis(600));
        crate::overlay::status("thinking");
        crate::overlay::heard("Click the zebra buttons.");
        std::thread::sleep(Duration::from_millis(500));
        let hwnd = crate::screen::foreground().0;
        let t = std::time::Instant::now();
        let hits = find(&read_window(hwnd).unwrap(), "zebra buttons");
        println!("{} ms: {:?}", t.elapsed().as_millis(), hits);
        crate::overlay::hide();
        std::thread::sleep(Duration::from_millis(400));
        assert!(hits.is_empty());
    }

    /// Reads the monitor in front: MIMIR_OCR_FIND names what to look for. Prints what it costs.
    #[test]
    #[ignore]
    fn live_read() {
        let _px = crate::screen::PhysicalPixels::new();
        let area = crate::screen::front_monitor_rect().unwrap();
        let mem = || -> f32 {
            let ask = format!("(Get-Process -Id {}).PrivateMemorySize64 / 1MB", std::process::id());
            let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ask]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().replace(',', ".").parse().unwrap_or(-1.0)
        };
        println!("before: {:.1} MB", mem());
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let lines = read(area).unwrap();
            println!("{} lines in {} ms, {:.1} MB", lines.len(), t.elapsed().as_millis(), mem());
        }
        std::thread::sleep(Duration::from_secs(2));
        println!("2 s later: {:.1} MB", mem());
        let lines = read(area).unwrap();
        for c in as_controls(&lines).iter().take(60) {
            println!("  {:?} {}", c.rect, c.name);
        }
        for t in std::env::var("MIMIR_OCR_FIND").unwrap_or_default().split(',').filter(|t| !t.is_empty()) {
            println!("find {}: {:?}", t, find(&lines, t));
        }
    }
}
