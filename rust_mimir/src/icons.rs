//! What he calls a thing on the screen, and which control that is. A program names an icon by what it does: "the
//! microphone icon in the bottom text bar" is the button Claude calls "Dictate" (22 Dec: the chat model could not see
//! it, and the text recognition clicked Mimir's own pill). Also "the second Rename button", "the arrow at the bottom
//! right", and names that speech-to-text wrote a little differently ("local desk E").

use crate::uia::{match_level, normalize_name, split_target, Control};

type Rect = (i32, i32, i32, i32);

/// What he may call an icon, and the names programs give it: one string is as good as the other names in it ("a|b"),
/// the next string is second best.
const ICONS: &[(&str, &[&str])] = &[
    (
        "microphone|microphones|mic|mike|dictation|dictate|voice typing|voice input|voice note|voice message",
        &["dictate|dictation|microphone|mic", "voice input|voice typing|voice search|search by voice|search with your voice|use voice", "record|speak|talk|voice|unmute|mute"],
    ),
    ("voice|voice mode|voice chat|voice circle|voice cycle|talk|talking|speak|waveform|sound wave|sound waves", &["voice mode|voice chat|use voice|voice", "talk|speak", "dictate|dictation|microphone|mic|record"]),
    ("send|paper plane|paper airplane|airplane|aeroplane", &["send|submit"]),
    ("up arrow|arrow up|upward arrow|upwards arrow", &["send|submit", "scroll to top|scroll to the top|back to top", "previous|up|collapse|show less"]),
    (
        "down arrow|arrow down|downward arrow|downwards arrow",
        &["scroll to bottom|scroll to the bottom|jump to bottom|jump to latest|jump to present", "download|downloads", "expand|show more|next|down"],
    ),
    ("left arrow|arrow left|back arrow", &["back|go back", "previous|left"]),
    ("right arrow|arrow right|forward arrow", &["forward|go forward", "next|right", "send|submit"]),
    ("round arrow|circle arrow|circular arrow|refresh|reload|retry", &["reload|refresh", "retry|try again|regenerate|sync"]),
    (
        "arrow|arrows",
        &["send|submit", "scroll to bottom|scroll to the bottom|jump to bottom|jump to latest|scroll to top|back to top", "back|forward|go back|go forward|next|previous", "expand|collapse|show more"],
    ),
    ("three dots|3 dots|three dot|3 dot|dots|dot dot dot|ellipsis|more", &["more options|more actions|more|see more", "options|menu|settings and more"]),
    ("three lines|3 lines|three line|hamburger|burger|lines|menu", &["menu|main menu|guide|navigation", "sidebar|navigation pane", "more|options"]),
    ("gear|gears|cog|cogwheel|gear wheel|settings|setting|preferences|options", &["settings|setting|preferences|options", "configure|configuration|customise|customize"]),
    ("cross|x|x mark|cross mark|close", &["close|dismiss", "clear|cancel|remove"]),
    ("plus|plus sign|add|new", &["add|plus", "new|create", "attach|upload"]),
    ("minus|dash|minimize|minimise", &["minimise|minimize", "zoom out|decrease|remove|collapse"]),
    ("square|maximize|maximise|full screen|fullscreen|expand", &["full screen|fullscreen|enter full screen|exit full screen|maximise|maximize|restore", "expand"]),
    ("magnifying glass|magnifier|lens|search|find", &["search|find"]),
    ("bell|notification|notifications|alerts", &["notifications|notification|alerts", "activity|inbox"]),
    ("heart|like|love", &["like|love|add to liked songs|save to liked songs|favourite|favorite", "save|add to library"]),
    ("thumbs up|thumb up", &["like|thumbs up|good response|upvote"]),
    ("thumbs down|thumb down|dislike", &["dislike|thumbs down|bad response|downvote"]),
    ("bin|dustbin|trash|trash can|garbage|recycle bin|delete", &["delete|trash|bin|move to trash", "remove|discard"]),
    ("pencil|pen|edit", &["edit|rename", "compose|write|draw"]),
    ("paperclip|paper clip|clip|attachment|attach", &["attach|attachment|attach files|add files", "upload|add"]),
    ("profile|profile picture|profile photo|avatar|account|person|user", &["account|profile|avatar|avatar image|user"]),
    ("house|home", &["home"]),
    ("star", &["bookmark this tab|bookmark this page|favourite|favorite|star|starred", "bookmark|bookmarks|save"]),
    ("bookmark|bookmarks|ribbon", &["bookmark|bookmarks|bookmark this tab|bookmark this page", "save|saved"]),
    ("play|triangle|play pause", &["play|resume", "pause"]),
    ("pause|two lines", &["pause", "play"]),
    ("next|next song|next track|next video|skip|skip forward", &["next|skip|skip forward"]),
    ("previous|previous song|previous track|last song|skip back", &["previous|skip back|back"]),
    ("shuffle", &["shuffle|enable shuffle|disable shuffle"]),
    ("repeat|loop", &["repeat|loop|enable repeat|disable repeat"]),
    ("speaker|volume|sound|mute|unmute", &["mute|unmute", "volume|sound|speaker|audio"]),
    ("camera|video|video camera|webcam", &["camera|turn on camera|turn off camera|start video|stop video", "video|photo|search by image"]),
    ("phone|telephone|call", &["call|start call|voice call|phone"]),
    ("smiley|smiley face|smile|emoji|emojis", &["emoji|emojis|open emoji picker", "smiley|react|add reaction|sticker"]),
    ("share", &["share"]),
    ("download|downloads", &["download|downloads", "save"]),
    ("upload", &["upload", "attach|add files"]),
    ("sidebar|side bar|side panel", &["sidebar|hide sidebar|show sidebar|toggle sidebar|open sidebar|close sidebar|collapse sidebar", "side panel|navigation pane"]),
    ("copy|two squares|two pages", &["copy", "duplicate"]),
    ("eye", &["show|hide|preview|view|show password"]),
    ("lock|padlock", &["lock|unlock|view site information|site information"]),
    ("filter|funnel", &["filter|filters"]),
    ("clock|history|recent", &["history|recent|recents|clock|watch later"]),
    ("globe|world|language", &["language|globe|translate|web search|web"]),
    ("info|information|i", &["info|information|about|details"]),
    ("question mark|help", &["help|support"]),
    ("tick|tick mark|check mark|checkmark", &["done|ok|confirm|apply|save|accept"]),
    ("folder|folders", &["folder|open folder|browse|files|projects"]),
    ("picture|photo|image|gallery", &["photos|photo|images|image|picture|gallery|add photos"]),
    ("chat|message|messages|comment|comments|bubble|speech bubble", &["chat|new chat|messages|message|comment|comments|inbox"]),
    ("cart|basket|shopping cart|bag", &["cart|basket|bag"]),
    ("chain|link", &["copy link|link|insert link"]),
    ("moon|sun|dark mode|light mode|theme", &["dark mode|light mode|theme|dark theme|toggle theme|appearance"]),
    ("printer|print", &["print"]),
    ("floppy|floppy disk|save", &["save"]),
    ("pin|pushpin|thumbtack", &["pin|unpin"]),
    ("subtitles|captions|cc", &["subtitles|captions|closed captions"]),
    ("queue|list", &["queue|list|playlist"]),
    ("puzzle|puzzle piece|jigsaw|extensions", &["extensions|extension|plugins"]),
    ("stop", &["stop|cancel"]),
];

/// Words beside an icon's name that do not say which one it is.
const FILLERS: &[&str] = &[
    "icon", "icons", "button", "buttons", "symbol", "symbols", "sign", "logo", "the", "a", "an", "small", "little", "big", "tiny", "blue", "red",
    "green", "white", "black", "orange", "grey", "gray", "yellow", "one", "thing", "that", "looks", "look", "like", "with", "my", "pointing",
    "facing", "shaped",
];

/// Between two descriptions: "the voice icon, microphone icon".
const PARTS: &[&str] = &["icon", "icons", "button", "buttons", "symbol", "symbols", "logo", "and", "or"];

/// What he calls a box to write in.
const TEXT_BOXES: &[&str] = &[
    "text", "text bar", "text box", "text field", "text area", "message", "message box", "message bar", "chat box", "chat bar", "input", "input box", "input bar", "input field", "typing",
    "typing box", "typing bar", "typing area", "prompt", "prompt box", "prompt bar", "writing box",
];

/// The biggest an icon gets, in real pixels (48 of them on a screen at 200%).
const ICON_SIZE: i32 = 110;

/// Where on the window it is: "in the bottom text bar", "at the top right".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    top: bool,
    bottom: bool,
    left: bool,
    right: bool,
    /// Beside a box to write in
    by_box: bool,
}

impl Place {
    fn any(self) -> bool {
        self != Place::default()
    }

    fn and(self, o: Place) -> Place {
        Place {
            top: self.top || o.top,
            bottom: self.bottom || o.bottom,
            left: self.left || o.left,
            right: self.right || o.right,
            by_box: self.by_box || o.by_box,
        }
    }

    fn of(w: &[&str]) -> Place {
        let has = |list: &[&str]| w.iter().any(|x| list.contains(x));
        Place {
            top: has(&["top", "upper", "header", "title"]),
            bottom: has(&["bottom", "lower", "footer"]),
            left: has(&["left"]),
            right: has(&["right"]),
            by_box: has(&["text", "message", "chat", "input", "typing", "prompt", "box", "field"]),
        }
    }

    /// How many words stand before the place at the end of `w` ("microphone icon | in the bottom text bar"), and the
    /// place. All of them when there is none.
    fn at_the_end(w: &[&str]) -> (usize, Place) {
        const LINKS: &[&str] = &["in", "at", "on", "near", "by", "of", "from", "inside", "under", "below", "above", "beside", "next"];
        const PLACES: &[&str] = &[
            "top", "upper", "bottom", "lower", "left", "right", "middle", "centre", "center", "screen", "window", "page", "bar", "box", "field",
            "toolbar", "sidebar", "header", "footer", "corner",
        ];
        const BESIDE: &[&str] = &["the", "my", "this", "that", "a", "to", "very", "hand", "side", "edge", "part", "area", "text", "message", "chat", "input", "typing", "prompt", "search", "title", "app"];
        for i in 1..w.len() {
            let rest = &w[i + 1..];
            if LINKS.contains(&w[i])
                && rest.iter().any(|x| PLACES.contains(x))
                && rest.iter().all(|x| PLACES.contains(x) || BESIDE.contains(x) || LINKS.contains(x))
            {
                return (i, Place::of(rest));
            }
        }
        (w.len(), Place::default())
    }

    fn holds(self, c: &Control, window: Rect, boxes: &[Rect]) -> bool {
        let (x, y) = crate::marks::middle(c.rect);
        let fx = (x - window.0) as f32 / (window.2 - window.0).max(1) as f32;
        let fy = (y - window.1) as f32 / (window.3 - window.1).max(1) as f32;
        // on the line of the box, or just above or below it
        let beside = |b: &Rect| y > b.1 - 60 && y < b.3 + 60 && x > b.0 - 120 && x < b.2 + 200;
        (!self.top || fy < 0.4)
            && (!self.bottom || fy > 0.6)
            && (!self.left || fx < 0.4)
            && (!self.right || fx > 0.6)
            && (!self.by_box || boxes.is_empty() || boxes.iter().any(beside))
    }
}

/// The program at the end of `w` and how many words stand before it: "the microphone button | in the Claude app that's open
/// in front". "" for the one he is in ("in this app"). (23 Dec: with that ending, nothing was looked up by its name, and
/// the screen agent switched Claude's voice mode on, off and into mute.)
fn app_at_the_end(w: &[&str]) -> Option<(usize, String)> {
    const LINKS: &[&str] = &["in", "inside", "on", "of", "from", "within", "at"];
    const KINDS: &[&str] = &["app", "apps", "application", "window", "program", "browser", "website", "site"];
    const TAIL: &[&str] = &[
        "that", "thats", "s", "which", "is", "whats", "open", "opened", "in", "front", "right", "now", "on", "my", "the", "this", "screen", "here", "i", "am",
        "im", "m", "have", "at", "moment", "running", "currently", "already", "of", "me", "up", "using", "looking", "it", "active", "are", "we", "you", "see",
    ];
    const OPEN: &[&str] = &["open", "opened", "front", "running", "active", "using"];
    for i in 1..w.len() {
        if !LINKS.contains(&w[i]) {
            continue;
        }
        let mut from = i + 1;
        while w.get(from).is_some_and(|x| matches!(*x, "the" | "my" | "this" | "that" | "a")) {
            from += 1;
        }
        let rest = &w[from..];
        let named = |n: usize| !rest[..n].iter().any(|x| LINKS.contains(x) || matches!(*x, "top" | "bottom" | "left" | "right" | "bar"));
        let tail = |n: usize| rest[n..].iter().all(|x| TAIL.contains(x));
        // "in the Claude app ...", "in this app"
        if let Some(kind) = rest.iter().take(4).position(|x| KINDS.contains(x)) {
            if named(kind) && tail(kind + 1) {
                return Some((i, rest[..kind].join(" ")));
            }
        }
        // "in Claude that's open right now"
        for n in 1..=3usize.min(rest.len()) {
            if named(n) && !TAIL.contains(&rest[0]) && rest.len() >= n + 2 && tail(n) && rest[n..].iter().any(|x| OPEN.contains(x)) {
                return Some((i, rest[..n].join(" ")));
            }
        }
    }
    None
}

/// "The microphone in Claude": what may be a program at the end, for the caller to look up: what stands before it, and
/// its name.
pub fn maybe_in_an_app(spoken: &str) -> Option<(String, String)> {
    let w: Vec<&str> = spoken.split_whitespace().collect();
    let at = w.iter().rposition(|x| matches!(*x, "in" | "inside" | "on" | "of" | "from")).filter(|at| *at > 0)?;
    let name: Vec<&str> = w[at + 1..].iter().copied().skip_while(|x| matches!(*x, "the" | "my")).collect();
    (1..=3).contains(&name.len()).then(|| (w[..at].join(" "), name.join(" ")))
}

/// What he asked to click: "the microphone icon in the bottom text bar", "the second Rename button".
#[derive(Clone, Debug)]
pub struct Wanted {
    /// All of it: "first name" and "open in new window" are names too
    whole: String,
    /// The name alone: "microphone"
    pub name: String,
    kind: Option<&'static str>,
    /// He called it an icon or a button: what is on it counts before what is written elsewhere
    icon: bool,
    /// An icon, so there are no words on it to look for
    drawn: bool,
    /// "the arrow buttons"
    many: bool,
    place: Place,
    /// Which one, from the top: 1 is the first, 0 the last
    nth: Option<usize>,
    /// "in the Claude app": the program it is in; "" for the one in front
    app: Option<String>,
}

impl Wanted {
    pub fn of(spoken: &str) -> Wanted {
        const NTH: &[&str] = &["last", "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
        const NTH_SHORT: &[&str] = &["", "1st", "2nd", "3rd", "4th", "5th", "6th", "7th", "8th", "9th", "10th"];
        let plain = normalize_name(spoken);
        let mut w: Vec<&str> = plain.split(' ').filter(|x| !x.is_empty()).collect();
        while w.len() > 1 && matches!(w[0], "the" | "a" | "an" | "on" | "in" | "at" | "to" | "into" | "my" | "that" | "this") {
            w.remove(0);
        }
        let whole = w.join(" ");
        let many = w.iter().any(|x| matches!(*x, "buttons" | "icons" | "arrows" | "symbols"));
        let drawn = w.iter().any(|x| matches!(*x, "icon" | "icons" | "symbol" | "symbols" | "logo"));
        let icon = drawn || w.iter().any(|x| matches!(*x, "button" | "buttons"));
        // "... at the bottom of the Claude app", "... in the Claude app at the bottom"
        let (mut place, mut app) = (Place::default(), None);
        loop {
            if let Some((before, name)) = app_at_the_end(&w).filter(|_| app.is_none()) {
                w.truncate(before);
                app = Some(name);
                continue;
            }
            let (before, more) = Place::at_the_end(&w);
            if before == w.len() {
                break;
            }
            w.truncate(before);
            place = place.and(more);
        }
        // "the bottom arrow", "the top right cross"; "the right arrow" is an arrow of its own
        if w.len() > 1 && matches!(w[0], "top" | "bottom" | "upper" | "lower") {
            let n = if w.len() > 2 && matches!(w[1], "left" | "right") { 2 } else { 1 };
            let front = Place::of(&w[..n]);
            place = Place { by_box: place.by_box, ..place.and(front) };
            w.drain(..n);
        }
        let nth = NTH.iter().position(|n| *n == w.first().copied().unwrap_or("")).or_else(|| NTH_SHORT.iter().position(|n| !n.is_empty() && *n == w.first().copied().unwrap_or("")));
        let nth = nth.filter(|_| w.len() > 1);
        if nth.is_some() {
            w.remove(0);
        }
        let (mut name, mut kind) = split_target(&w.join(" "));
        // "the second link": any link
        if let (Some(_), (n, Some(k))) = (nth, split_target(&format!("x {}", name))) {
            if n == "x" {
                (name, kind) = (String::new(), Some(k));
            }
        }
        Wanted { whole, name, kind, icon, drawn, many, place, nth, app }
    }

    /// The program he named with it: "in the Claude app".
    pub fn app(&self) -> Option<&str> {
        self.app.as_deref().filter(|a| !a.is_empty())
    }

    /// `c` alone answers to it.
    pub fn is(&self, c: &Control) -> bool {
        let anywhere = Wanted { place: Place::default(), nth: None, ..self.clone() };
        !pick(std::slice::from_ref(c), &anywhere, c.rect).is_empty()
    }

    pub fn is_drawn(&self) -> bool {
        self.drawn
    }

    /// The words to look for where they stand in the window: "the second video" is all of it, or none.
    pub fn words(&self) -> &str {
        if self.nth.is_some() || self.name.is_empty() { &self.whole } else { &self.name }
    }

    /// He may have meant something else than a click ("open your library"): only a control with this very name.
    pub fn by_its_very_name(&self, all: &[Control]) -> Vec<Control> {
        let hits = match_level(all, &self.whole, self.kind, 0);
        if !hits.is_empty() || self.nth.is_some() {
            return only_once(hits);
        }
        let hits = match_level(all, &self.name, self.kind, 0);
        if !hits.is_empty() || !self.whole.contains(' ') {
            return only_once(hits);
        }
        // two words and more may be the start or the end of a name that is a little longer
        let mut hits = match_level(all, &self.whole, self.kind, 1);
        hits.retain(|c| normalize_name(&c.name).split(' ').count() <= self.whole.split(' ').count() + 2);
        only_once(without_its_buttons(hits))
    }

    /// What answers to it among `some`, the best kind of match only, and whether by its name.
    fn hits(&self, some: &[Control]) -> (Vec<Control>, bool) {
        if self.name.is_empty() {
            return (some.iter().filter(|c| Some(c.kind) == self.kind).cloned().collect(), false);
        }
        let level = |l: usize| match_level(some, &self.name, self.kind, l);
        let exact = level(0);
        if !exact.is_empty() {
            return (exact, true);
        }
        let boxed = TEXT_BOXES.contains(&self.name.as_str()) && (self.kind == Some("box") || self.name.ends_with("bar") || self.name.ends_with("area") || self.name == "input");
        if boxed {
            let boxes: Vec<Control> = some.iter().filter(|c| c.kind == "box").cloned().collect();
            if !boxes.is_empty() {
                return (boxes, false);
            }
        }
        let icons = self.icon_hits(some);
        if self.icon && !icons.is_empty() {
            return (icons, false);
        }
        if let Some(h) = Some(level(1)).filter(|h| !h.is_empty()) {
            return (h, true);
        }
        if !icons.is_empty() {
            return (icons, false);
        }
        ([level(2), level(3), heard_as(some, &self.name)].into_iter().find(|h| !h.is_empty()).unwrap_or_default(), true)
    }

    /// The controls that are the icon he described.
    fn icon_hits(&self, some: &[Control]) -> Vec<Control> {
        let said: Vec<&str> = self.name.split(' ').collect();
        // "the voice icon, microphone icon": the last one he named counts
        for part in said.split(|w| PARTS.contains(w)).rev().filter(|p| !p.is_empty()) {
            let plain: Vec<&str> = part.iter().copied().filter(|w| !FILLERS.contains(w)).collect();
            let hits = self.icon_called(some, if plain.is_empty() { part } else { &plain });
            if !hits.is_empty() {
                return hits;
            }
        }
        Vec::new()
    }

    fn icon_called(&self, some: &[Control], said: &[&str]) -> Vec<Control> {
        let small = |c: &Control| c.rect.2 - c.rect.0 <= ICON_SIZE && c.rect.3 - c.rect.1 <= ICON_SIZE;
        for (calls, names) in ICONS {
            // every word is one of this icon's: "search history" is no magnifying glass, "the right arrow" more than an arrow
            let mut known = vec![false; said.len()];
            for call in calls.split('|') {
                let c: Vec<&str> = call.split(' ').collect();
                for at in 0..(said.len() + 1).saturating_sub(c.len()) {
                    if said[at..at + c.len()] == c[..] {
                        known[at..at + c.len()].fill(true);
                    }
                }
            }
            if known.contains(&false) {
                continue;
            }
            // an icon is small; a wide button may have the icon beside its words
            for wide in [false, true] {
                let mut found: Vec<Control> = Vec::new();
                for level in names.iter() {
                    found.extend(some.iter().filter(|c| c.kind != "box" && (if wide { c.kind == "button" } else { small(c) }) && is_called(&c.name, level)).cloned());
                    if !found.is_empty() && !self.many {
                        break;
                    }
                }
                if !found.is_empty() {
                    return only_once(found);
                }
            }
        }
        Vec::new()
    }
}

/// "The microphone icon" of "the microphone icon in the bottom text bar".
pub fn without_place(spoken: &str) -> String {
    let mut w: Vec<&str> = spoken.split_whitespace().collect();
    loop {
        let before = app_at_the_end(&w).map_or_else(|| Place::at_the_end(&w).0, |(n, _)| n);
        if before == w.len() {
            return w.join(" ");
        }
        w.truncate(before);
    }
}

/// A control with one of `names` ("a|b"): "Send message", "Search with your voice", not a chat called "Mimir's
/// unreliable voice detection".
fn is_called(control: &str, names: &str) -> bool {
    let own = normalize_name(control.split('(').next().unwrap_or(control));
    let few = own.split(' ').count() <= 4;
    let padded = format!(" {} ", own);
    names.split('|').any(|n| {
        let n = format!(" {} ", n);
        padded.starts_with(&n) || (few && padded.contains(&n))
    })
}

/// Names that speech-to-text wrote in another way: "plug ins", "local desk E" for "Local Disk (E:)".
fn heard_as(some: &[Control], name: &str) -> Vec<Control> {
    let joined = |s: &str| normalize_name(s).replace(' ', "");
    let said = joined(name);
    if said.len() < 5 {
        return Vec::new();
    }
    let same: Vec<Control> = some.iter().filter(|c| joined(&c.name) == said).cloned().collect();
    if !same.is_empty() {
        return only_once(same);
    }
    let words: Vec<&str> = name.split(' ').filter(|w| w.len() > 2).collect();
    if words.len() >= 2 {
        let all: Vec<Control> = some
            .iter()
            .filter(|c| {
                let own = format!(" {} ", normalize_name(&c.name));
                words.iter().all(|w| own.contains(&format!(" {} ", w)))
            })
            .cloned()
            .collect();
        if !all.is_empty() {
            return only_once(all);
        }
    }
    // one letter in four may differ, and the nearest name wins
    let near: Vec<(usize, &Control)> = some
        .iter()
        .filter_map(|c| {
            let own = joined(&c.name);
            if own.len().abs_diff(said.len()) * 4 > said.len() {
                return None;
            }
            let d = crate::speech::edit_distance(&said, &own);
            (d * 4 <= said.len()).then_some((d, c))
        })
        .collect();
    let best = near.iter().map(|(d, _)| *d).min().unwrap_or(0);
    only_once(near.into_iter().filter(|(d, _)| *d == best).map(|(_, c)| c.clone()).collect())
}

/// Without the second of two with one name in one place: a button and the text on it.
fn only_once(mut hits: Vec<Control>) -> Vec<Control> {
    let inside = |a: Rect, b: Rect| a.0 >= b.0 && a.1 >= b.1 && a.2 <= b.2 && a.3 <= b.3;
    let mut i = 0;
    while i < hits.len() {
        let c = &hits[i];
        if hits.iter().enumerate().any(|(j, o)| j != i && normalize_name(&o.name) == normalize_name(&c.name) && inside(o.rect, c.rect) && (o.rect != c.rect || j < i)) {
            hits.remove(i);
        } else {
            i += 1;
        }
    }
    hits
}

/// Without "More options for X" when X itself answers to the name: he means the thing, not the buttons about it.
fn without_its_buttons(hits: Vec<Control>) -> Vec<Control> {
    let names: Vec<String> = hits.iter().map(|c| format!(" {} ", normalize_name(&c.name))).collect();
    let mut keep = names.iter().map(|n| !names.iter().any(|o| o.trim().len() > 2 && o.len() < n.len() && n.contains(o.as_str())));
    hits.into_iter().filter(|_| keep.next().unwrap_or(true)).collect()
}

/// Top to bottom and left to right; what is up to 12 pixels higher or lower is in the same row.
fn in_reading_order(hits: &mut [Control]) {
    hits.sort_by_key(|c| crate::marks::middle(c.rect).1);
    let mut from = 0;
    for i in 1..=hits.len() {
        if i == hits.len() || crate::marks::middle(hits[i].rect).1 - crate::marks::middle(hits[from].rect).1 > 12 {
            hits[from..i].sort_by_key(|c| c.rect.0);
            from = i;
        }
    }
}

/// The controls of a window that answer to what he said, the best kind of match only; several when he has to choose.
pub fn pick(all: &[Control], want: &Wanted, window: Rect) -> Vec<Control> {
    // all of it may be a name: "First name", "Open in new window"
    if want.nth.is_some() || want.place.any() || want.app.is_some() {
        let whole = match_level(all, &want.whole, None, 0);
        if !whole.is_empty() {
            return whole;
        }
    }
    let boxes: Vec<Rect> = all.iter().filter(|c| c.kind == "box").map(|c| c.rect).collect();
    let there: Vec<Control> = if want.place.any() { all.iter().filter(|c| want.place.holds(c, window, &boxes)).cloned().collect() } else { Vec::new() };
    for some in [&there[..], all] {
        let (hits, by_name) = want.hits(some);
        let mut hits = only_once(if by_name { without_its_buttons(hits) } else { hits });
        if hits.is_empty() {
            continue;
        }
        let first = normalize_name(&hits[0].name);
        let one_name = hits.iter().all(|c| normalize_name(&c.name) == first);
        if let Some(n) = want.nth {
            // "the second video" is not the second thing with "video" in its name, and "the first chat" is not "Chat options"
            if by_name && !want.name.is_empty() && !(one_name && (hits.len() > 1 || first == want.name)) {
                return Vec::new();
            }
            in_reading_order(&mut hits);
            let one = if n == 0 { hits.pop() } else { hits.into_iter().nth(n - 1) };
            return one.into_iter().collect();
        }
        // File Explorer shows "Downloads" in the navigation pane and again in Quick access: items with one name go to the
        // same place, so the first is pressed (buttons with one name stay a question)
        if one_name && hits.iter().all(|c| c.kind == "item") {
            hits.truncate(1);
        }
        return hits;
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Rect = (0, 0, 1920, 1040);

    fn c(name: &str, kind: &'static str, x: i32, y: i32, w: i32, h: i32) -> Control {
        Control { name: name.into(), kind, rect: (x, y, x + w, y + h) }
    }

    /// The Claude window as it was on 22 Dec, with chats that have "voice" in their names.
    fn claude() -> Vec<Control> {
        vec![
            c("Minimise", "button", 1783, 0, 45, 44),
            c("Close", "button", 1874, 0, 46, 44),
            c("Menu", "button", 12, 8, 28, 28),
            c("Hide sidebar", "button", 44, 8, 28, 28),
            c("Back", "button", 76, 8, 28, 28),
            c("Search", "button", 8, 86, 250, 32),
            c("Your library", "button", 8, 154, 250, 32),
            c("Plugins", "button", 8, 188, 250, 32),
            c("A voice agent prompt", "link", 8, 308, 250, 32),
            c("Hide nested sessions A voice agent prompt", "button", 182, 315, 19, 18),
            c("More options for A voice agent prompt", "button", 230, 312, 24, 24),
            c("Fix the unreliable voice detection", "link", 8, 342, 250, 32),
            c("More options for Fix the unreliable voice detection", "button", 230, 346, 24, 24),
            c("Rename", "button", 1205, 210, 25, 19),
            c("Rename", "button", 1216, 291, 25, 19),
            c("Rename", "button", 1236, 372, 25, 19),
            c("Add", "button", 309, 956, 28, 28),
            c("Prompt", "box", 345, 959, 676, 22),
            c("Talk to Claude", "button", 921, 956, 28, 28),
            c("Dictate", "button", 957, 956, 28, 28),
            c("Send message", "button", 993, 956, 28, 28),
            c("Local Disk (E:)", "item", 400, 500, 200, 40),
        ]
    }

    fn asked(spoken: &str) -> Vec<String> {
        pick(&claude(), &Wanted::of(spoken), WINDOW).into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn icons_by_what_they_are_called_22_dec() {
        for t in [
            "the microphone icon in the bottom text bar",
            "the voice icon microphone icon",
            "the microphone icon",
            "the mic",
            "the microphone button",
            "mic icon at the bottom right",
            "Dictate",
        ] {
            assert_eq!(asked(t), ["Dictate"], "{}", t);
        }
        assert_eq!(asked("the voice icon"), ["Talk to Claude"]);
        assert_eq!(asked("the arrow button"), ["Send message"]);
        assert_eq!(asked("the up arrow"), ["Send message"]);
        assert_eq!(asked("the arrow buttons"), ["Send message", "Back"]);
        assert_eq!(asked("the back arrow"), ["Back"]);
        assert_eq!(asked("the plus icon"), ["Add"]);
        assert_eq!(asked("the magnifying glass"), ["Search"]);
        assert_eq!(asked("the cross"), ["Close"]);
        assert_eq!(asked("the hamburger menu"), ["Menu"]);
        assert_eq!(asked("the three dots").len(), 2);
    }

    #[test]
    fn names_places_and_numbers() {
        assert_eq!(asked("the text box"), ["Prompt"]);
        assert_eq!(asked("in the text bar"), ["Prompt"]);
        assert_eq!(asked("plug ins"), ["Plugins"]);
        assert_eq!(asked("your library"), ["Your library"]);
        assert_eq!(asked("local desk E"), ["Local Disk (E:)"]);
        assert_eq!(asked("the rename button").len(), 3);
        let which = |t: &str| pick(&claude(), &Wanted::of(t), WINDOW).first().map(|c| c.rect.1);
        assert_eq!(which("the second rename button"), Some(291));
        assert_eq!(which("the last rename button"), Some(372));
        assert_eq!(which("the first link"), Some(308));
        assert_eq!(which("the fifth rename button"), None);
        for t in ["the water", "the server to work on", "the search history icon", "the red car", "the second voice", "the third agent"] {
            assert!(asked(t).is_empty(), "{}: {:?}", t, asked(t));
        }
        // the chat itself, not the two small buttons about it
        for t in ["voice agent prompt", "the voice agent", "voice prompt"] {
            assert_eq!(asked(t), ["A voice agent prompt"], "{}", t);
        }
    }

    #[test]
    fn matching_prefers_exact_then_kind() {
        let at = |name: &str, kind: &'static str, x: i32| c(name, kind, x, 0, 20, 20);
        let of = |all: &[Control], t: &str| pick(all, &Wanted::of(t), WINDOW);
        let cs = vec![at("&Save", "button", 0), at("Save as...", "menu", 30), at("File", "menu", 60), at("File", "tab", 90)];
        assert_eq!(of(&cs, "save").iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["&Save"]);
        assert_eq!(of(&cs, "file").len(), 2);
        assert_eq!(of(&cs, "the file tab")[0].kind, "tab");
        assert!(of(&cs, "print").is_empty() && of(&cs, "class").is_empty());
        assert_eq!(of(&[at("Inbox", "item", 0), at("Inbox", "item", 0)], "inbox").len(), 1);
        // "Click on Download." in File Explorer (21 Dec)
        let ex = [at("Downloads", "item", 0), at("Documents", "item", 30), at("Downloads", "item", 200)];
        let hits = of(&ex, "on download");
        assert_eq!((hits.len(), hits[0].rect.0), (1, 0));
        assert_eq!(of(&ex, "documents")[0].name, "Documents");
        assert_eq!(of(&[at("Delete", "button", 0), at("Delete", "button", 50)], "delete").len(), 2);
    }

    #[test]
    fn rows_are_read_like_a_page() {
        let mut all = [c("b", "link", 300, 101, 40, 20), c("d", "link", 10, 140, 40, 20), c("a", "link", 10, 106, 40, 20), c("c", "link", 600, 96, 40, 20)];
        in_reading_order(&mut all);
        assert_eq!(all.iter().map(|c| c.name.as_str()).collect::<String>(), "abcd");
    }

    #[test]
    fn a_name_with_a_place_or_a_number_in_it() {
        let all = [c("First name", "box", 10, 10, 200, 20), c("Open in new window", "menu", 10, 40, 200, 20), c("Sign in", "button", 10, 70, 60, 20), c("Name", "box", 10, 100, 200, 20)];
        let one = |t: &str| pick(&all, &Wanted::of(t), WINDOW).first().map(|c| c.name.clone()).unwrap_or_default();
        assert_eq!(one("first name"), "First name");
        assert_eq!(one("open in new window"), "Open in new window");
        assert_eq!(one("sign in"), "Sign in");
        assert_eq!(one("the sign in button on the left"), "Sign in");
        assert_eq!(one("the first sign in"), "Sign in");
        assert_eq!(one("the first open"), "");
    }

    #[test]
    fn only_a_very_name_when_it_may_be_something_else() {
        let sure = |t: &str| Wanted::of(t).by_its_very_name(&claude()).into_iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(sure("your library"), ["Your library"]);
        assert_eq!(sure("plugins"), ["Plugins"]);
        for t in ["sleep", "voice", "the microphone", "local desk e", "fix"] {
            assert!(sure(t).is_empty(), "{}: {:?}", t, sure(t));
        }
    }

    /// Read-only: what each request in ASK ("a;b") would press in the first window of the program NAMES_OF.
    /// Nothing is pressed.
    #[test]
    #[ignore]
    fn live_names() {
        let exe = std::env::var("NAMES_OF").unwrap_or_else(|_| "claude".into());
        for (hwnd, title) in crate::pc::windows_called(&exe) {
            let t = std::time::Instant::now();
            let all = crate::uia::list_controls(hwnd).unwrap();
            println!("{} controls of {:?} in {} ms", all.len(), title.chars().take(30).collect::<String>(), t.elapsed().as_millis());
            let window = crate::uia::window_rect(hwnd);
            for ask in std::env::var("ASK").unwrap_or_default().split(';').filter(|a| !a.is_empty()) {
                let hits: Vec<String> = pick(&all, &Wanted::of(ask), window).iter().map(|c| format!("{} [{}] {:?}", c.name.chars().take(40).collect::<String>(), c.kind, c.rect)).collect();
                println!("{:45} -> {} {}", ask, hits.len(), hits.iter().take(4).cloned().collect::<Vec<_>>().join(" | "));
            }
        }
    }
}
