//! Which of Spotify's search results to play. Pressing Enter on the first hit opened an album or an artist, and what
//! came first there played: "Lost in Time by Talha Anjum" played the opening song of its album (22 Dec). So the rows of
//! the search page are read (UI Automation: title, "Song • Talha Anjum, Umair", a Play button each) and the right one is
//! pressed.

use crate::uia::{normalize_name, Control};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub title: String,
    /// "Song", "Artist", "Album", "Single", "EP", "Playlist", ...
    pub kind: String,
    pub by: Vec<String>,
    /// Its button says Pause: it is what plays now.
    pub playing: bool,
    /// Where its Play button is.
    pub button: (i32, i32, i32, i32),
}

/// The rows of the search page from its elements in reading order.
fn rows(all: &[Control]) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    // a row is a wide "cell" with a "group" in the same place, both named as the title; what follows belongs to it
    // (the "Now playing bar" is a group too, with a song and a Play button, and comes first)
    let mut bottom = i32::MIN / 2;
    let mut row = Row::default();
    let finish = |row: &mut Row, out: &mut Vec<Row>| {
        let row = std::mem::take(row);
        if !row.kind.is_empty() && row.button.2 > row.button.0 {
            out.push(row);
        }
    };
    for (i, c) in all.iter().enumerate() {
        let twin = i > 0 && all[i - 1].kind == "cell" && all[i - 1].rect == c.rect && all[i - 1].name == c.name;
        let (left, top, right, low) = c.rect;
        if c.kind == "group" && twin && right - left > 300 {
            finish(&mut row, &mut out);
            bottom = low;
            row.title = c.name.clone();
        } else if row.title.is_empty() || top >= bottom {
            continue;
        } else if c.kind == "button" && row.button == (0, 0, 0, 0) {
            let word = c.name.split_whitespace().next().unwrap_or("");
            if word == "Play" || word == "Pause" {
                row.playing = word == "Pause";
                row.button = c.rect;
            }
        } else if c.kind == "cell" && row.kind.is_empty() {
            // "Explicit Song • Talha Anjum, Umair"; an artist has only "Artist"
            let (kind, by) = c.name.split_once(" • ").unwrap_or((&c.name, ""));
            let kind = kind.trim().rsplit(' ').next().unwrap_or("");
            const KINDS: [&str; 9] = ["Song", "Artist", "Album", "Single", "EP", "Playlist", "Compilation", "Podcast", "Episode"];
            if KINDS.contains(&kind) && c.name != row.title && (kind == "Artist" || !by.is_empty()) && !c.name.contains("More options") {
                row.kind = kind.to_string();
                row.by = by.split(", ").filter(|a| !a.is_empty()).map(str::to_string).collect();
            }
        }
    }
    finish(&mut row, &mut out);
    out
}

/// How alike two names are, 0 to 1. A name heard by ear counts by its sound ("Tala" for "Talha").
fn like(asked: &str, name: &str) -> f32 {
    let (a, n) = (normalize_name(asked), normalize_name(name));
    if a.is_empty() || n.is_empty() {
        return 0.0;
    }
    if a == n || a.replace(' ', "") == n.replace(' ', "") {
        return 1.0;
    }
    let (few, many) = if a.len() < n.len() { (&a, &n) } else { (&n, &a) };
    let within = format!(" {} ", many).contains(&format!(" {} ", few));
    let share = few.len() as f32 / many.len() as f32;
    let words = if within { 0.6 + 0.35 * share } else { 0.0 };
    words.max(0.92 * crate::songs::alike(&a, &n))
}

/// The title without "(feat. ...)", "(From ...)" and "- Remastered 2011".
fn plain(title: &str) -> &str {
    let end = [" (", " [", " - "].iter().filter_map(|p| title.find(p)).filter(|i| *i > 0).min().unwrap_or(title.len());
    &title[..end]
}

fn like_title(asked: &str, title: &str) -> f32 {
    // "slowed", "live" and the like only when he said so
    const OTHER: [&str; 11] =
        ["remix", "slowed", "reverb", "sped", "live", "karaoke", "cover", "instrumental", "lofi", "acoustic", "mashup"];
    let (a, t) = (normalize_name(asked), normalize_name(title));
    let has = |s: &str, w: &str| s.split(' ').any(|x| x == w);
    let other = OTHER.iter().any(|w| has(&t, w)) && !OTHER.iter().any(|w| has(&a, w));
    like(asked, title).max(like(asked, plain(title)) * 0.99) - if other { 0.3 } else { 0.0 }
}

/// Alike enough to be what he said.
const SAME: f32 = 0.6;

/// The row to play for "lost in time by tala anjum"; Spotify's own first row when nothing fits.
fn pick(rows: &[Row], asked: &str) -> Option<usize> {
    let mut asked = format!(" {} ", asked.trim().to_lowercase());
    let mut kinds: &[&str] = &["Song"];
    for (word, k) in [("album", &["Album", "EP", "Single", "Compilation"][..]), ("playlist", &["Playlist"][..])] {
        if asked.contains(&format!(" {} ", word)) {
            kinds = k;
            asked = asked.replace(&format!(" the {} ", word), " ").replace(&format!(" {} ", word), " ");
        }
    }
    let asked = asked.trim();
    let song = kinds == ["Song"];
    let best = |score: &dyn Fn(&Row) -> f32, kinds: &[&str]| -> Option<usize> {
        let mut top: Option<(f32, usize)> = None;
        for (i, r) in rows.iter().enumerate().filter(|(_, r)| kinds.contains(&r.kind.as_str())) {
            // of two that fit as well, the one Spotify lists first
            let s = score(r);
            if s >= SAME && top.map_or(true, |(t, _)| s > t + 0.02) {
                top = Some((s, i));
            }
        }
        top.map(|(_, i)| i)
    };
    let artist_like = |r: &Row, a: &str| r.by.iter().map(|b| like(a, b)).fold(0.0, f32::max);

    if let Some((title, artist)) = asked.rsplit_once(" by ") {
        let any = ["songs", "some songs", "a song", "something", "anything", "music", "some music"].contains(&title.trim());
        if any {
            return best(&|r| like(artist, &r.title), &["Artist"]).or_else(|| best(&|r| artist_like(r, artist), kinds)).or(first(rows));
        }
        let both = |r: &Row| {
            let (t, a) = (like_title(title, &r.title), artist_like(r, artist));
            if t < SAME || a < SAME { 0.0 } else { (t + a) / 2.0 }
        };
        if let Some(i) = best(&both, kinds) {
            return Some(i);
        }
    }
    // a mood, or a kind of music: "sad songs", "punjabi songs", "gym music", "90s hits"
    let mood = song && !asked.contains(" by ") && [" songs", " music", " hits", " vibes", " mix", " beats"].iter().any(|w| asked.ends_with(w));
    // an artist by name: "arijit singh", "arijit singh songs"
    let name = asked.trim_end_matches(" songs").trim_end_matches(" music");
    let exact = rows.iter().position(|r| kinds.contains(&r.kind.as_str()) && like_title(asked, &r.title) >= 0.98);
    let artist = rows.iter().position(|r| r.kind == "Artist" && like(name, &r.title) >= 0.85);
    if let Some(a) = artist.filter(|a| song && exact.map_or(true, |e| *a < e)) {
        return Some(a);
    }
    if let Some(p) = rows.iter().position(|r| r.kind == "Playlist").filter(|_| mood) {
        return best(&|r| like(asked, &r.title), &["Playlist"]).or(Some(p));
    }
    // the title alone, or with the artist but without "by"
    let title = asked.rsplit_once(" by ").map_or(asked, |(t, _)| t);
    let alone = |r: &Row| {
        let with_artist = r.by.iter().map(|b| like(asked, &format!("{} {}", plain(&r.title), b)) * 0.97).fold(0.0, f32::max);
        like_title(asked, &r.title).max(like_title(title, &r.title) * 0.95).max(with_artist)
    };
    // "a heavy sad playlist": no title is like that, but a playlist it has to be
    best(&alone, kinds).or_else(|| rows.iter().position(|r| !song && kinds.contains(&r.kind.as_str()))).or(first(rows))
}

fn first(rows: &[Row]) -> Option<usize> {
    (!rows.is_empty()).then_some(0)
}

/// A row is what he said, by its title or its artist.
pub fn fits(rows: &[Row], asked: &str) -> bool {
    let title = asked.rsplit_once(" by ").map_or(asked, |(t, _)| t);
    pick(rows, asked).is_some_and(|i| {
        let r = &rows[i];
        like_title(title, &r.title) >= 0.75 || (r.kind == "Artist" && like(asked, &r.title) >= SAME) || r.by.iter().any(|b| like(asked, b) >= 0.85)
    })
}

pub fn same_rows(a: &[Row], b: &[Row]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.title == b.title && a.by == b.by)
}

/// `track` ("Artist - Title", from Windows) is the song of this row.
pub fn is_track(row: &Row, track: &str) -> bool {
    row.kind == "Song" && track.split_once(" - ").is_some_and(|(_, t)| like(plain(&row.title), plain(t)) >= 0.9)
}

/// The rows of the search page in Spotify's window.
pub fn read(hwnd: isize) -> Vec<Row> {
    crate::uia::outline(hwnd).map(|all| rows(&all)).unwrap_or_default()
}

/// Waits for the results of a new search: rows that differ from `before` and have stopped changing. The same search
/// again brings the same rows, so after `same` they count as well.
pub fn wait_for_rows(hwnd: impl Fn() -> Option<isize>, before: &[Row], same: Duration, limit: Duration) -> Vec<Row> {
    let names = |rows: &[Row]| rows.iter().map(|r| (r.title.clone(), r.by.clone())).collect::<Vec<_>>();
    let (t0, before) = (Instant::now(), names(before));
    let mut last: Vec<Row> = Vec::new();
    while t0.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(250));
        let now = hwnd().map(read).unwrap_or_default();
        let steady = !now.is_empty() && names(&now) == names(&last);
        if steady && (names(&now) != before || t0.elapsed() >= same) {
            return now;
        }
        last = now;
    }
    last
}

/// Presses Play on the row that fits `asked`. Returns the row.
pub fn play(hwnd: isize, rows: &[Row], asked: &str) -> Result<Row, String> {
    let row = pick(rows, asked).map(|i| rows[i].clone()).ok_or("no search results")?;
    if !row.playing {
        let (title, by) = (row.title.clone(), row.by.clone());
        crate::uia::press_where(hwnd, move |all| {
            // read anew: the page may have moved since
            let now = self::rows(all);
            let r = now.iter().find(|r| r.title == title && r.by == by)?;
            all.iter().position(|c| c.kind == "button" && c.rect == r.button)
        })?;
    }
    Ok(row)
}

/// The button called `name` in the bar along the bottom of Spotify's window: beside Previous and Next, as the page above has
/// a Play button in every row (and a minimised window says nothing about where its bottom is).
fn bar_button(all: &[Control], name: &str) -> Option<usize> {
    let middle = |c: &Control| (c.rect.1 + c.rect.3) / 2;
    let button = |c: &Control, n: &str| c.kind == "button" && c.name == n;
    let rows: Vec<i32> = all.iter().filter(|c| button(c, "Previous") || button(c, "Next")).map(middle).collect();
    all.iter().position(|c| button(c, name) && rows.iter().any(|y| (middle(c) - y).abs() <= 12))
}

/// Presses Play in that bar: the song goes on where it stopped, also in a Spotify that has only just started and has no
/// player for Windows yet.
pub fn play_on(hwnd: isize) -> Result<(), String> {
    crate::uia::press_where(hwnd, |all| bar_button(all, "Play"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_play_button_of_the_bar() {
        let button = |name: &str, rect| Control { name: name.into(), kind: "button", rect };
        // rows of the page, one of them below the window, and the bar
        let mut all = vec![
            button("Play", (754, 178, 786, 210)),
            button("Play", (1080, 246, 1112, 278)),
            button("Previous", (897, 952, 929, 985)),
            button("Play", (945, 952, 977, 985)),
            button("Play", (754, 1400, 786, 1432)),
        ];
        assert_eq!(bar_button(&all, "Play"), Some(3));
        all[3].name = "Pause".into();
        assert_eq!(bar_button(&all, "Play"), None, "it plays already");
    }

    /// Where the bar's button is in the real window; presses nothing.
    #[test]
    #[ignore]
    fn live_bar_button() {
        for (hwnd, _) in crate::pc::windows_called("spotify") {
            let (all, window) = (crate::uia::outline(hwnd).unwrap(), crate::uia::window_rect(hwnd));
            let at = ["Play", "Pause"].map(|n| bar_button(&all, n).map(|i| all[i].rect));
            println!("{} controls, window {:?}: Play {:?}, Pause {:?}", all.len(), window, at[0], at[1]);
            let low = all.iter().filter(|c| c.kind == "button").map(|c| c.rect.1).max().unwrap_or(0);
            println!("lowest row: {:?}", all.iter().filter(|c| c.kind == "button" && c.rect.1 >= low - 40).map(|c| (&c.name, c.rect.0, c.rect.1)).collect::<Vec<_>>());
        }
    }

    fn row(title: &str, about: &str) -> Row {
        let (kind, by) = about.split_once(" • ").unwrap_or((about, ""));
        let by = by.split(", ").filter(|b| !b.is_empty()).map(String::from).collect();
        Row { title: title.into(), kind: kind.into(), by, playing: false, button: (0, 0, 9, 9) }
    }

    fn picked(rows: &[Row], asked: &str) -> String {
        let r = &rows[pick(rows, asked).unwrap()];
        format!("{} | {}", r.title, r.kind)
    }

    #[test]
    fn the_song_he_named_is_picked() {
        // Spotify's page for it on 22 Dec, with the album put on top
        let page = [
            row("Open Letter", "Album • Talha Anjum, Umair"),
            row("Talha Anjum", "Artist"),
            row("5AM In Lahore", "Song • Talha Anjum, Umair"),
            row("Lost In Time", "Single • Last Known Species"),
            row("Lost In Time", "Song • Last Known Species"),
            row("Lost in Time", "Song • Talha Anjum, Umair"),
            row("Lost in Love", "Song • Talha Anjum"),
        ];
        for asked in ["lost in time by tala anjum", "Lost in Time by Talha Anjum", "lost in time talha anjum"] {
            assert_eq!(pick(&page, asked), Some(5), "{asked}");
        }
        assert_eq!(pick(&page, "lost in time"), Some(4));
        assert_eq!(picked(&page, "talha anjum"), "Talha Anjum | Artist");
        assert_eq!(picked(&page, "songs by tala anjum"), "Talha Anjum | Artist");
        assert_eq!(picked(&page, "the album open letter by talha anjum"), "Open Letter | Album");
        // nothing like it: what Spotify puts first
        assert_eq!(pick(&page, "rainy evening vibes"), Some(0));
        assert_eq!(pick(&[], "starboy"), None);
        // whether the page belongs to the search at all
        assert!(fits(&page, "lost in time by tala anjum") && fits(&page, "talha anjum"));
        assert!(!fits(&page, "sad songs") && !fits(&page, "starboy") && !fits(&[], "starboy"));
        assert!(same_rows(&page, &page) && !same_rows(&page, &page[1..]));
        assert!(is_track(&page[5], "Talha Anjum - Lost in Time (feat. Umair)") && !is_track(&page[5], "Someone - Another One"));
    }

    #[test]
    fn a_mood_plays_a_playlist() {
        let page = [
            row("Sad Song", "Song • Someone"),
            row("Somebody Sad", "Artist"),
            row("Sad Hindi Songs", "Playlist • Someone"),
            row("Sad Songs", "Playlist • Spotify"),
        ];
        assert_eq!(pick(&page, "sad songs"), Some(3));
        assert_eq!(pick(&page, "sad hindi songs"), Some(2));
        assert_eq!(pick(&page, "gym music"), Some(2));
        assert_eq!(pick(&page, "heavy slow playlist"), Some(2));
        assert_eq!(pick(&page, "sad song"), Some(0));
    }

    #[test]
    fn titles_with_extras_and_other_versions() {
        let page = [
            row("Tere Liye (Slowed + Reverb)", "Song • Someone"),
            row("Tere Liye (From \"Prince\")", "Song • Atif Aslam, Shreya Ghoshal"),
            row("Tere Liye", "Playlist • Someone"),
        ];
        assert_eq!(pick(&page, "tere liye"), Some(1));
        assert_eq!(pick(&page, "tere liye slowed"), Some(0));
        assert_eq!(pick(&page, "tere liye playlist"), Some(2));
        let page = [row("Ben E. King", "Artist"), row("Stand by Me", "Song • Ben E. King")];
        assert_eq!(pick(&page, "stand by me"), Some(1));
        let page = [row("Starboy", "Album • The Weeknd"), row("Starboy", "Song • The Weeknd, Daft Punk")];
        assert_eq!(pick(&page, "starboy"), Some(1));
        assert_eq!(pick(&page, "starboy by weekend"), Some(1));
    }

    #[test]
    fn rows_are_read_from_the_page() {
        let c = |kind: &'static str, name: &str, r: (i32, i32, i32, i32)| Control {
            name: name.into(), kind, rect: (r.0, r.1, r.0 + r.2, r.1 + r.3),
        };
        let page = [
            c("group", "Now playing bar", (153, 858, 1600, 90)),
            c("cell", "Song • Talha Anjum", (323, 896, 34, 18)),
            c("button", "Play", (937, 866, 32, 33)),
            c("cell", "Lost in Time", (265, 175, 1028, 104)),
            c("group", "Lost in Time", (265, 175, 1028, 104)),
            c("cell", "Lost in Time", (377, 201, 131, 30)),
            c("cell", "Explicit Song • Talha Anjum, Umair", (377, 232, 184, 21)),
            c("group", "Explicit", (377, 234, 17, 17)),
            c("button", "More options for Lost in Time", (1149, 211, 16, 32)),
            c("button", "Pause", (1229, 203, 48, 48)),
            c("cell", "Talha Anjum", (265, 295, 1028, 80)),
            c("group", "Talha Anjum", (265, 295, 1028, 80)),
            c("button", "Play Talha Anjum", (277, 303, 64, 64)),
            c("cell", "Talha Anjum", (353, 314, 88, 22)),
            c("cell", "Artist", (353, 338, 36, 20)),
        ];
        let r = rows(&page);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].kind.as_str(), r[0].by.len(), r[0].playing), ("Song", 2, true));
        assert_eq!(r[0].button, (1229, 203, 1277, 251));
        assert_eq!((r[1].title.as_str(), r[1].kind.as_str(), r[1].playing), ("Talha Anjum", "Artist", false));
    }

    /// The page Spotify shows now, and what would play for SPOTIFY_ASK. Presses nothing without SPOTIFY_PLAY.
    #[test]
    #[ignore]
    fn live_spotify_rows() {
        let asked = std::env::var("SPOTIFY_ASK").unwrap();
        for asked in asked.split(';') {
            let t = Instant::now();
            if std::env::var("SPOTIFY_PLAY").is_ok() {
                println!("| {} | pressed: {}", asked, crate::pc::spotify_play_from_search(asked));
                continue;
            }
            let (_, rows) = crate::pc::spotify_search(asked);
            let r = pick(&rows, asked).map(|i| (i, &rows[i]));
            if std::env::var("SPOTIFY_ROWS").is_ok() {
                for (i, r) in rows.iter().take(14).enumerate() {
                    println!("|   {i} {} | {} | {:?} | {:?}", r.title, r.kind, r.by, r.button);
                }
            }
            println!("| {} | {} rows, {:.1}s | {:?}", asked, rows.len(), t.elapsed().as_secs_f32(), r.map(|(i, r)| (i, &r.title, &r.kind, &r.by)));
        }
    }
}
