//! Which song he asked for. Speech-to-text takes a request for English, so a Hindi title comes out as odd English words
//! ("Tum Hi Ho" -> "Thoom Hee Haw") or even translated ("Tere Liye" -> "for you", 22 Dec). So a request for a song is
//! heard twice more, with titles of both kinds as the hint and as Hindi. When the Hindi hearing does not sound like the
//! English words, those were a translation. The AI then only spells the title.

use serde_json::{json, Value};

#[derive(Debug, Default)]
pub struct Heard {
    pub hinted: String,
    pub hindi: String,
}

pub fn hear(agent: &ureq::Agent, wav_bytes: &[u8], port: u16) -> Result<Heard, String> {
    let v: Value = agent
        .post(&format!("http://127.0.0.1:{}/stt", port))
        .query("song", "1")
        .set("Content-Type", "audio/wav")
        .send_bytes(wav_bytes)
        .map_err(|e| e.to_string())?
        .into_json()
        .map_err(|e| e.to_string())?;
    let get = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
    Ok(Heard { hinted: crate::speech::strip_wake_words(&get("text")), hindi: get("hindi") })
}

const TRANSLATED: &str = "You get the title of a Hindi or Punjabi song as speech-to-text wrote it, by its sound; a letter or two \
can be off. Answer with one line and nothing else: the title of the song that sounds like it, in Latin letters, spelled as on \
Spotify. No artist, no translation. If you know no such song, answer the same words in the usual Latin spelling.\n\
Examples: कबीरा (kabira) -> Kabira. दिल से रे (dil se re) -> Dil Se Re. जालिमा (jalima) -> Zaalima.";

const WHICH: &str = "Someone asked for a song. You get the title as speech-to-text wrote it in three ways: A and B took it for \
English, C took it for Hindi. It is either\n\
- an English title or artist: then A or B is right, and C is only its sound; or\n\
- a Hindi or Punjabi title: then A and B are its sound in odd English words that are no song, and C is close to it.\n\
Answer with one line and nothing else: the title in Latin letters, spelled as on Spotify. It must sound like A and C. No artist, \
unless A or B says one. If you know no such song, answer A.\n\
Examples:\nA: cab era | B: Kabira | C: कबीरा (kabira) -> Kabira\n\
A: blinding lights | B: Blinding Lights | C: बिंदिंग लाइट (binding lait) -> Blinding Lights\n\
A: hello by Adele | B: Hello by Adele | C: हेलो बाई अडेल (helo bai adel) -> Hello by Adele\n\
A: Dill Say Ray | B: Dil Se Ray | C: दिल से रे (dil se re) -> Dil Se Re";

impl Heard {
    /// The words to search for. `english` is the title as it was heard first, `ask` puts messages to an AI.
    pub fn title(&self, english: &str, ask: impl FnOnce(Vec<Value>) -> Option<String>) -> String {
        let hindi = hindi_title(&self.hindi);
        let whole = latin(&hindi);
        // "tere liye bai atif aslam": the artist sounds the same in both, so only the titles are compared
        let (by_sound, artist_too) = whole.split_once(" bai ").map_or((whole.clone(), false), |(t, _)| (t.to_string(), true));
        let same_sound = |t: &str| alike(bare(t), &by_sound).max(if artist_too { 0.0 } else { alike(t, &by_sound) }) >= SAME;
        let hinted = crate::pc::song_request(&self.hinted).map_or(english.to_string(), |(s, _)| s);
        let clear = !by_sound.is_empty() && !goes_in_circles(&by_sound);
        let (first, second) = (same_sound(english), same_sound(&hinted));
        let translated = clear && !first && !second;
        // only the first hearing translated it: the other two agree
        let english = if clear && !first && second { hinted.as_str() } else { english };
        let (task, words) = if translated {
            (TRANSLATED, format!("{} ({})", hindi, by_sound))
        } else {
            (WHICH, format!("A: {} | B: {} | C: {} ({})", english, hinted, hindi, by_sound))
        };
        let answer = ask(vec![json!({"role": "system", "content": task}), json!({"role": "user", "content": words})]);
        let artist = [english, &hinted].into_iter().find_map(|t| t.split_once(" by ")).map(|(_, a)| a.to_string());
        let sounds_right = |a: &String| {
            let like = |h: &str| alike(bare(a), h) >= SAME;
            same_sound(a) || (!translated && (like(bare(english)) || like(bare(&hinted))))
        };
        match answer.as_deref().and_then(one_line).filter(sounds_right) {
            Some(a) => with_artist(&a, artist.as_deref()),
            None if translated => by_sound,
            None => hinted,
        }
    }
}

/// The artist stays when he said one, and goes when he did not.
fn with_artist(title: &str, said: Option<&str>) -> String {
    match said {
        Some(_) if title.contains(" by ") => title.to_string(),
        Some(artist) => format!("{} by {}", title, artist),
        None => bare(title).to_string(),
    }
}

/// The title without its artist.
fn bare(title: &str) -> &str {
    title.split_once(" by ").map_or(title, |(t, _)| t)
}

/// The title in an AI's answer, if it is one in letters that can be typed into Spotify's search.
fn one_line(answer: &str) -> Option<String> {
    let line = answer.lines().map(str::trim).filter(|l| !l.is_empty()).last()?;
    let line = line.rsplit("->").next()?.trim_matches(|c: char| " \"'*.\u{201c}\u{201d}".contains(c));
    let ok = line.chars().any(char::is_alphabetic) && line.chars().count() <= 80 && line.split_whitespace().count() <= 12;
    (ok && !line.chars().any(is_hindi)).then(|| line.to_string())
}

fn is_hindi(c: char) -> bool {
    ('\u{0900}'..='\u{097f}').contains(&c)
}

/// "प्ले तेरे लिए ऑन स्पॉटिफाई।" -> "तेरे लिए"
fn hindi_title(heard: &str) -> String {
    let heard = heard.trim().trim_start_matches("प्ले").trim_start_matches("play").trim_start_matches("Play");
    let place = |w: &str| {
        let w = latin(w).to_lowercase();
        ["spot", "potif", "fotif", "yutyub", "youtub"].iter().any(|p| w.contains(p))
    };
    let words: Vec<&str> = heard.split(|c: char| c.is_whitespace() || "।.,!?".contains(c)).filter(|w| !w.is_empty()).collect();
    let mut title = &words[..words.iter().position(|w| place(w)).unwrap_or(words.len())];
    // the "on" of "on Spotify"
    if title.len() < words.len() {
        if let [rest @ .., "ऑन" | "ओन" | "उन" | "अन" | "on"] = title {
            title = rest;
        }
    }
    title.join(" ")
}

/// Hindi letters for English words can end in a loop: "play star, play star, play star".
fn goes_in_circles(words: &str) -> bool {
    let words: Vec<&str> = words.split_whitespace().collect();
    let same_end = words.len() > 2 && words[words.len() - 1] == words[words.len() - 2];
    let times = |w: &str| words.iter().filter(|o| **o == w).count();
    // each word that comes twice is counted twice: "kabhi khushi kabhi gham" has one, a loop has more
    let twice = words.iter().filter(|w| times(w) == 2).count() / 2;
    same_end || twice >= 2 || words.iter().any(|w| times(w) >= 3 || (words.len() > 1 && w.starts_with("ple")))
}

/// Hindi letters by their sound, in the usual simple spelling: "तेरे लिए" -> "tere liye".
fn latin(hindi: &str) -> String {
    const CONSONANTS: [(char, &str); 33] = [
        ('क', "k"), ('ख', "kh"), ('ग', "g"), ('घ', "gh"), ('ङ', "n"), ('च', "ch"), ('छ', "chh"), ('ज', "j"), ('झ', "jh"), ('ञ', "n"),
        ('ट', "t"), ('ठ', "th"), ('ड', "d"), ('ढ', "dh"), ('ण', "n"), ('त', "t"), ('थ', "th"), ('द', "d"), ('ध', "dh"), ('न', "n"),
        ('प', "p"), ('फ', "f"), ('ब', "b"), ('भ', "bh"), ('म', "m"), ('य', "y"), ('र', "r"), ('ल', "l"), ('व', "v"), ('श', "sh"),
        ('ष', "sh"), ('स', "s"), ('ह', "h"),
    ];
    const VOWELS: [(char, &str); 25] = [
        ('अ', "a"), ('आ', "a"), ('इ', "i"), ('ई', "i"), ('उ', "u"), ('ऊ', "u"), ('ए', "e"), ('ऐ', "ai"), ('ओ', "o"), ('औ', "au"),
        ('ऋ', "ri"), ('ऑ', "o"), ('ा', "a"), ('ि', "i"), ('ी', "i"), ('ु', "u"), ('ू', "u"), ('े', "e"), ('ै', "ai"), ('ो', "o"),
        ('ौ', "au"), ('ृ', "ri"), ('ॉ', "o"), ('ं', "n"), ('ँ', "n"),
    ];
    let letters: Vec<char> = hindi.chars().filter(|c| *c != '\u{093c}').collect();
    let mut out = String::new();
    for (i, c) in letters.iter().enumerate() {
        if let Some((_, s)) = CONSONANTS.iter().find(|(l, _)| l == c) {
            out += s;
            // the "a" that is not written: there before another consonant, not at the end of a word
            let next = letters.get(i + 1);
            if next.is_some_and(|n| matches!(n, 'ं' | 'ँ') || CONSONANTS.iter().any(|(l, _)| l == n)) {
                out.push('a');
            }
        } else if let Some((_, s)) = VOWELS.iter().find(|(l, _)| l == c) {
            if *c == 'ए' && out.ends_with('i') {
                out.push('y');
            }
            out += s;
        } else if *c != '\u{094d}' {
            out.push(*c);
        }
    }
    out
}

/// At least this alike, two spellings are the same words. Measured on 22 Dec with 72 requests in two Indian voices:
/// the two hearings of one title 0.67 and more, a translation 0.57 at most.
const SAME: f32 = 0.6;

/// How alike two titles sound, 0 to 1: their consonants, with the pairs speech-to-text mixes up taken as one.
pub(crate) fn alike(a: &str, b: &str) -> f32 {
    let (a, b) = (consonants(a), consonants(b));
    if a.is_empty() || b.is_empty() {
        return if a == b { 1.0 } else { 0.0 };
    }
    // the longest row of letters both have in the same order
    let mut row = vec![0usize; b.len() + 1];
    for x in &a {
        let mut before = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y { before + 1 } else { above.max(row[j]) };
            before = above;
        }
    }
    2.0 * row[b.len()] as f32 / (a.len() + b.len()) as f32
}

fn consonants(title: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for word in title.to_lowercase().split_whitespace() {
        let mut w: String = word.chars().filter(|c| c.is_ascii_alphabetic()).collect();
        for (from, to) in [("ph", "f"), ("sh", "s"), ("ch", "k"), ("th", "t"), ("kh", "k"), ("gh", "g"), ("dh", "d"), ("bh", "b"), ("x", "ks")] {
            w = w.replace(from, to);
        }
        let mut last = ' ';
        for c in w.chars() {
            let c = match c {
                'a' | 'e' | 'i' | 'o' | 'u' => {
                    last = ' ';
                    continue;
                }
                'p' => 'f',
                'v' | 'w' => 'b',
                'c' | 'q' | 'g' => 'k',
                'z' | 'j' => 's',
                'd' => 't',
                c => c,
            };
            if c != last {
                out.push(c);
            }
            last = c;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(english: &str, hinted: &str, hindi: &str, ai: Option<&str>) -> String {
        Heard { hinted: format!("Play {} on Spotify.", hinted), hindi: hindi.into() }.title(english, |_| ai.map(String::from))
    }

    #[test]
    fn a_translated_title_goes_back_to_hindi() {
        for (english, hindi, want) in [
            ("for you", "प्ले तेरे लिए ऑन स्पॉटिफाई।", "tere liye"),
            ("for you", "प्ले थेरे लिये ओन स्पॉटिफाई।", "there liye"),
            ("only you", "प्ले तुम ही हो ऑन स्पॉटिफाई।", "tum hi ho"),
            ("i'm yours", "प्ले में टेरा उन स्पॉटिफाई।", "men tera"),
            ("without you", "प्ले मेरे बिना", "mere bina"),
            ("make me yours", "प्ले अपना बना ले।", "apana bana le"),
        ] {
            // no AI: the words by their sound
            assert_eq!(title(english, english, hindi, None), want);
            // an AI that goes for the English song all the same
            assert_eq!(title(english, english, hindi, Some("For You")), want);
        }
        assert_eq!(title("for you by atif aslam", "For You by Atif Aslam", "प्ले तेरे लिए बाई आतिफ असलम ऑन स्पॉटिफाई।", Some("Tere Liye")), "Tere Liye by atif aslam");
        // the hearing with the Hindi hint did not translate it
        assert_eq!(title("i'm yours", "Main Tera", "प्ले में टेरा उन स्पॉटिफाई।", Some("I'm Yours")), "main tera");
        assert_eq!(title("for you", "For You", "प्ले तेरे लिए ऑन स्पॉटिफाई।", Some("\"Tere Liye\"\n")), "Tere Liye");
    }

    #[test]
    fn an_english_title_stays() {
        for (english, hindi) in [
            ("for you", "प्ले पर यू उन स्पॉटिफाई।"),
            ("for you", "प्ले फॉटिफाई।"),
            ("starboy", "प्ले स्टारब। प्ले स्टारब। प्ले स्टा"),
            ("shape of you", "प्लेश अव्यू प्लेश प्लेश प्लेश प्ल"),
            ("shape of you", "प्लेशेप फ्लेशेप फ्लेशेप व उ प्लेशेप व उ प"),
            ("my liked songs", "प्ले माई लाइ लाइ लाइ लाइ लाइ लाइ"),
            ("believer", "प्लेवलिवर प्लेवर प्लेवर प्लेवर प्ल"),
            ("perfect by ed sheeran", "प्लेपर्फेक्ट पाइची अच्छी अच्छी"),
            ("blinding lights", "प्ले बिंदिग लाइट अन स्पॉटिफाई।"),
            ("someone like you", "प्ले सम्वन लाग यू उन स्पॉटिफाई।"),
            ("belgium by lil peep", "प्ले बेल्जिम बाइल पीप उन स्पॉटिफा"),
            ("six feet under", "प्ले 6 Feet Under on Spotify"),
        ] {
            assert_eq!(title(english, english, hindi, None), english, "{}", hindi);
            assert_eq!(title(english, english, hindi, Some("Carrie Underwood")), english, "{}", hindi);
        }
        assert_eq!(title("belgium by lil peep", "Belgium by Lil Peep", "", Some("Belgium")), "Belgium by lil peep");
        assert_eq!(title("starboy", "Starboy", "", Some("Starboy by The Weeknd")), "Starboy");
    }

    #[test]
    fn a_title_written_by_ear_is_spelled_right() {
        assert_eq!(title("thoom hee haw", "Tum Hi Ho", "प्ले तुम ही हो ऑन स्पॉटिफाई।", Some("Tum Hi Ho")), "Tum Hi Ho");
        assert_eq!(title("terry mary", "Terry Mary", "प्ले तेरी मेरी ओन स्पॉटिफाई।", Some("Teri Meri by Rahat Fateh Ali Khan")), "Teri Meri");
        assert_eq!(one_line("तेरे लिए"), None);
        assert_eq!(one_line("I am not sure which of these songs he could have meant, so please ask him again now"), None);
        assert_eq!(one_line(""), None);
    }
}
