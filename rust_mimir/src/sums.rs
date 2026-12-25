//! Sums and units, worked out here on the PC: "How much is 5 meter in terms of centimeters?" (25 Dec: that went to the chat
//! model), "What's 20 percent of 350?", "12 times 8". Every word has to be a part of the sum, or it is none.

use Kind::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Length,
    Weight,
    Volume,
    Time,
    Heat,
}

struct Unit {
    said: &'static [&'static str],
    one: &'static str,
    more: &'static str,
    kind: Kind,
    /// In metres, grams, litres or seconds
    size: f64,
}

const fn unit(said: &'static [&'static str], one: &'static str, more: &'static str, kind: Kind, size: f64) -> Unit {
    Unit { said, one, more, kind, size }
}

const UNITS: &[Unit] = &[
    unit(&["mm", "millimeter", "millimeters", "millimetre", "millimetres"], "millimetre", "millimetres", Length, 0.001),
    unit(&["cm", "cms", "centimeter", "centimeters", "centimetre", "centimetres"], "centimetre", "centimetres", Length, 0.01),
    unit(&["m", "meter", "meters", "metre", "metres"], "metre", "metres", Length, 1.0),
    unit(&["km", "kms", "kilometer", "kilometers", "kilometre", "kilometres"], "kilometre", "kilometres", Length, 1000.0),
    unit(&["inch", "inches"], "inch", "inches", Length, 0.0254),
    unit(&["foot", "feet", "ft"], "foot", "feet", Length, 0.3048),
    unit(&["yard", "yards"], "yard", "yards", Length, 0.9144),
    unit(&["mile", "miles"], "mile", "miles", Length, 1609.344),
    unit(&["mg", "milligram", "milligrams"], "milligram", "milligrams", Weight, 0.001),
    unit(&["g", "gram", "grams"], "gram", "grams", Weight, 1.0),
    unit(&["kg", "kgs", "kilo", "kilos", "kilogram", "kilograms"], "kilogram", "kilograms", Weight, 1000.0),
    unit(&["pound", "pounds", "lb", "lbs"], "pound", "pounds", Weight, 453.59237),
    unit(&["ounce", "ounces", "oz"], "ounce", "ounces", Weight, 28.349523125),
    unit(&["ml", "milliliter", "milliliters", "millilitre", "millilitres"], "millilitre", "millilitres", Volume, 0.001),
    unit(&["l", "liter", "liters", "litre", "litres"], "litre", "litres", Volume, 1.0),
    unit(&["gallon", "gallons"], "US gallon", "US gallons", Volume, 3.785411784),
    unit(&["second", "seconds"], "second", "seconds", Time, 1.0),
    unit(&["minute", "minutes"], "minute", "minutes", Time, 60.0),
    unit(&["hour", "hours"], "hour", "hours", Time, 3600.0),
    unit(&["day", "days"], "day", "days", Time, 86400.0),
    unit(&["week", "weeks"], "week", "weeks", Time, 604800.0),
    unit(&["celsius", "centigrade"], "degree Celsius", "degrees Celsius", Heat, 0.0),
    unit(&["fahrenheit"], "degree Fahrenheit", "degrees Fahrenheit", Heat, 0.0),
];

fn unit_called(w: &str) -> Option<&'static Unit> {
    UNITS.iter().find(|u| u.said.contains(&w))
}

fn is_fahrenheit(u: &Unit) -> bool {
    u.said.contains(&"fahrenheit")
}

#[derive(Clone, Copy)]
enum Tok {
    Num(f64),
    Unit(&'static Unit),
    /// + - * /
    Op(char),
    /// "in", "to", "into"
    In,
    PercentOf,
    Root,
    Squared,
}

/// "5cm" -> "5", "cm"; "5,000.5" -> "5000.5"; "5 x 6", "5*6", "6÷2" with the signs as words.
fn pieces(text: &str) -> Vec<String> {
    let c: Vec<char> = text.to_lowercase().chars().filter(|c| !matches!(c, '\'' | '\u{2019}')).collect();
    let digit = |i: Option<usize>| i.and_then(|i| c.get(i)).is_some_and(char::is_ascii_digit);
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let from = i;
        if c[i].is_ascii_digit() {
            while digit(Some(i)) || (i < c.len() && matches!(c[i], '.' | ',') && digit(Some(i + 1))) {
                i += 1;
            }
            out.push(c[from..i].iter().filter(|c| **c != ',').collect());
            continue;
        }
        if c[i].is_alphabetic() {
            while i < c.len() && c[i].is_alphabetic() {
                i += 1;
            }
            out.push(c[from..i].iter().collect());
            continue;
        }
        let next_is_number = digit(c[i + 1..].iter().position(|x| !x.is_whitespace()).map(|k| i + 1 + k));
        match c[i] {
            '%' => out.push("percent".into()),
            '+' => out.push("plus".into()),
            '×' | '*' => out.push("times".into()),
            '÷' | '/' => out.push("over".into()),
            '-' | '−' if next_is_number => out.push("minus".into()),
            _ => {}
        }
        i += 1;
    }
    out
}

/// A number at the start of `w` and how many words it took: "5.5", "twenty five", "a hundred", "two hundred and fifty thousand".
fn number(w: &[String]) -> Option<(f64, usize)> {
    const ONES: &[&str] = &[
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen",
        "seventeen", "eighteen", "nineteen",
    ];
    const TENS: &[&str] = &["twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    let size = |i: usize| match w.get(i).map(String::as_str) {
        Some("hundred") => Some(1e2),
        Some("thousand") => Some(1e3),
        Some("lakh" | "lakhs") => Some(1e5),
        Some("million") => Some(1e6),
        Some("crore" | "crores") => Some(1e7),
        _ => None,
    };
    let ones = |i: usize| w.get(i).and_then(|x| ONES.iter().position(|o| o == x));
    let small = |i: usize| -> Option<(f64, usize)> {
        let x = w.get(i)?;
        if x.starts_with(|c: char| c.is_ascii_digit()) {
            return Some((x.parse().ok()?, 1));
        }
        if let Some(n) = ones(i) {
            return Some((n as f64, 1));
        }
        let tens = (TENS.iter().position(|t| t == x)? + 2) as f64 * 10.0;
        Some(ones(i + 1).filter(|n| (1..10).contains(n)).map_or((tens, 1), |n| (tens + n as f64, 2)))
    };
    let (mut now, mut at) = match small(0) {
        Some(x) => x,
        None if w.first().is_some_and(|x| x == "a") && size(1).is_some() => (1.0, 1),
        None => return None,
    };
    let mut total = 0.0;
    while let Some(s) = size(at) {
        at += 1;
        if s > 100.0 {
            total += now * s;
            now = 0.0;
        } else {
            now *= s;
        }
        let and = usize::from(w.get(at).is_some_and(|x| x == "and"));
        if let Some((more, k)) = small(at + and).filter(|(m, _)| *m < s) {
            now += more;
            at += and + k;
        }
    }
    // "two point five"
    if w.get(at).is_some_and(|x| x == "point") {
        let digits: String = (at + 1..).map_while(|i| ones(i).filter(|n| *n < 10)).map(|n| n.to_string()).collect();
        if !digits.is_empty() {
            return Some((total + now + format!("0.{}", digits).parse::<f64>().ok()?, at + 1 + digits.len()));
        }
    }
    Some((total + now, at))
}

fn read(text: &str) -> Option<Vec<Tok>> {
    const SMALL: &[&str] = &[
        "what", "whats", "is", "are", "how", "much", "many", "there", "the", "please", "tell", "me", "can", "could", "you", "do", "know", "convert", "calculate", "work",
        "out", "equals", "equal", "make", "makes", "hey", "mimir", "okay", "ok", "so", "and", "now", "lad", "bro", "man", "brother", "degree", "degrees", "does", "it", "be",
        "um", "uh", "just", "quickly", "exactly", "tall", "long", "far", "heavy", "hot", "cold", "warm",
    ];
    let w = pieces(text);
    if w.len() > 24 {
        return None;
    }
    let at = |i: usize| w.get(i).map_or("", String::as_str);
    let (mut out, mut i) = (Vec::new(), 0);
    while i < w.len() {
        if let Some((n, k)) = number(&w[i..]) {
            out.push(Tok::Num(n));
            i += k;
            continue;
        }
        let (tok, k) = match (at(i), at(i + 1), at(i + 2)) {
            ("in", "terms", "of") => (Tok::In, 3),
            ("in" | "to" | "into", ..) => (Tok::In, 1),
            ("percent", "of", _) => (Tok::PercentOf, 2),
            ("divided", "by", _) => (Tok::Op('/'), 2),
            ("multiplied", "by", _) => (Tok::Op('*'), 2),
            ("times" | "x", ..) => (Tok::Op('*'), 1),
            ("over", ..) => (Tok::Op('/'), 1),
            ("plus", ..) => (Tok::Op('+'), 1),
            ("minus", ..) => (Tok::Op('-'), 1),
            ("square", "root", "of") => (Tok::Root, 3),
            ("squared", ..) => (Tok::Squared, 1),
            // "half a mile", "half of 90"
            ("half", "a" | "an", u) if unit_called(u).is_some() => (Tok::Num(0.5), 2),
            ("half", "of", _) => {
                out.push(Tok::Num(0.5));
                (Tok::Op('*'), 2)
            }
            // "in a kilometer"
            ("a" | "an" | "one", u, _) if unit_called(u).is_some() => (Tok::Num(1.0), 1),
            (x, ..) => {
                if let Some(u) = unit_called(x) {
                    (Tok::Unit(u), 1)
                } else if SMALL.contains(&x) {
                    i += 1;
                    continue;
                } else {
                    return None;
                }
            }
        };
        out.push(tok);
        i += k;
    }
    Some(out)
}

/// The number as it is said, and whether that is all of it: two places after the point, more only for small ones.
fn say(v: f64) -> Option<(String, bool)> {
    if !v.is_finite() || v.abs() > 1e12 || (v != 0.0 && v.abs() < 0.001) {
        return None;
    }
    let places = if v.abs() >= 1.0 || v == 0.0 { 2 } else { 2 - v.abs().log10().floor() as i32 };
    let k = 10f64.powi(places);
    let r = (v * k).round() / k;
    let digits = format!("{:.*}", places as usize, r.abs());
    let digits = if digits.contains('.') { digits.trim_end_matches('0').trim_end_matches('.') } else { &digits };
    Some((format!("{}{}", if r < 0.0 { "minus " } else { "" }, digits), (r - v).abs() <= 1e-9 * v.abs().max(1.0)))
}

/// The answer to a sum or a question about units; None: it is something else.
pub fn answer(text: &str) -> Option<String> {
    let t = read(text)?;
    if t.iter().any(|x| matches!(x, Tok::Unit(_))) {
        return units(&t);
    }
    let v = sum(&t)?;
    // "24/7" and "5-10" alone are no sums; "5 times 6" is
    let w = pieces(text);
    let asks = text.contains('?') || w.iter().any(|x| matches!(x.as_str(), "what" | "whats" | "how" | "calculate" | "convert" | "equals"));
    let low = text.to_lowercase();
    let said = ["plus", "minus", "times", "divided", "multiplied", "percent", "%", "root", "squared", "half"].iter().any(|x| low.contains(x));
    if !(asks || said) {
        return None;
    }
    if v.is_infinite() {
        return Some("Nobody can divide by zero, lad. Not even me.".into());
    }
    let (n, all) = say(v)?;
    Some(if all { format!("That's {}, lad.", n) } else { format!("About {}, lad.", n) })
}

/// One number of the sum, with the minus, the root or the "squared" that belongs to it.
fn value(t: &[Tok], i: &mut usize, steps: &mut usize) -> Option<f64> {
    let mut next = || {
        *i += 1;
        t.get(*i - 1).copied()
    };
    let (mut x, mut sign, mut root) = (next()?, 1.0, false);
    if let Tok::Op('-') = x {
        (sign, x) = (-1.0, next()?);
    }
    if let Tok::Root = x {
        (root, x) = (true, next()?);
        *steps += 1;
    }
    let Tok::Num(mut n) = x else { return None };
    if let Some(Tok::Squared) = t.get(*i) {
        n *= n;
        *i += 1;
        *steps += 1;
    }
    Some(sign * if root { n.sqrt() } else { n })
}

/// Times and divided go before plus and minus.
fn sum(t: &[Tok]) -> Option<f64> {
    let (mut i, mut steps, mut total) = (0, 0, 0.0);
    // what stands between two plus or minus signs
    let mut part = value(t, &mut i, &mut steps)?;
    while i < t.len() {
        let op = match t[i] {
            Tok::Op(c) => c,
            Tok::PercentOf => '%',
            _ => return None,
        };
        i += 1;
        steps += 1;
        let v = value(t, &mut i, &mut steps)?;
        match op {
            '*' => part *= v,
            '/' => part /= v,
            '%' => part *= v / 100.0,
            _ => {
                total += part;
                part = if op == '-' { -v } else { v };
            }
        }
    }
    (steps > 0).then_some(total + part)
}

/// "5 meters in centimeters", "how many centimeters in a meter", "how many feet is 180 cm", "5 foot 8 in cm".
fn units(t: &[Tok]) -> Option<String> {
    let (from, to) = match t {
        [Tok::Unit(to), Tok::In, from @ ..] | [Tok::Unit(to), from @ ..] if matches!(from.first(), Some(Tok::Num(_))) => (from, *to),
        [from @ .., Tok::In, Tok::Unit(to)] => (from, *to),
        _ => return None,
    };
    let (sign, from) = match from {
        [Tok::Op('-'), from @ ..] if to.kind == Heat => (-1.0, from),
        _ => (1.0, from),
    };
    let mut parts: Vec<(f64, &Unit)> = Vec::new();
    let mut i = 0;
    while i < from.len() {
        let Tok::Num(n) = from[i] else { return None };
        let u = match from.get(i + 1) {
            Some(Tok::Unit(u)) => *u,
            None if parts.last().is_some_and(|(_, u)| u.one == "foot") => unit_called("inch")?,
            // "20 degrees in Fahrenheit": of the other scale
            None if parts.is_empty() && to.kind == Heat => unit_called(if is_fahrenheit(to) { "celsius" } else { "fahrenheit" })?,
            _ => return None,
        };
        parts.push((n * sign, u));
        i += 2;
    }
    let first = parts.first()?.1;
    if to.kind != first.kind || parts.iter().any(|(_, u)| u.kind != first.kind || u.one == to.one) || parts.len() > 3 {
        return None;
    }
    let v = match parts[..] {
        [(n, u)] if u.kind == Heat => if is_fahrenheit(u) { (n - 32.0) * 5.0 / 9.0 } else { n * 9.0 / 5.0 + 32.0 },
        _ if first.kind == Heat => return None,
        _ => parts.iter().map(|(n, u)| n * u.size).sum::<f64>() / to.size,
    };
    let named = |n: String, u: &Unit| format!("{} {}", n, if n == "1" || n == "minus 1" { u.one } else { u.more });
    let (n, all) = say(v)?;
    let result = if to.one == "foot" && !all && v > 1.0 {
        // "5.91 feet" is no height
        let inches = (v * 12.0).round();
        let rest = inches % 12.0;
        let feet = named(say((inches - rest) / 12.0)?.0, to);
        if rest > 0.0 { format!("{} {}", feet, named(say(rest)?.0, unit_called("inch")?)) } else { feet }
    } else {
        named(n, to)
    };
    let asked: Vec<String> = parts.iter().map(|(n, u)| Some(named(say(*n)?.0, u))).collect::<Option<_>>()?;
    let asked = asked.join(" ");
    let mut c = asked.chars();
    let asked: String = c.next().map(|f| f.to_uppercase().to_string() + c.as_str())?;
    Some(format!("{} is {}{}, lad.", asked, if all { "" } else { "about " }, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_worked_out_here() {
        for (asked, said) in [
            ("How much is 5 meter in terms of centimeters?", "5 metres is 500 centimetres, lad."),
            ("Hey Mimir, how many centimeters are there in a meter?", "1 metre is 100 centimetres, lad."),
            ("Convert 10 miles to kilometers.", "10 miles is about 16.09 kilometres, lad."),
            ("What's a kilometre in miles?", "1 kilometre is about 0.621 miles, lad."),
            ("What's 5 feet 8 inches in centimeters?", "5 feet 8 inches is 172.72 centimetres, lad."),
            ("5 foot 8 in cm", "5 feet 8 inches is 172.72 centimetres, lad."),
            ("How many feet is 180cm?", "180 centimetres is about 5 feet 11 inches, lad."),
            ("How many feet are 3 yards?", "3 yards is 9 feet, lad."),
            ("How tall is 170 centimeters in feet?", "170 centimetres is about 5 feet 7 inches, lad."),
            ("Can you tell me how much 2.5 kilos is in grams?", "2.5 kilograms is 2500 grams, lad."),
            ("How many minutes are in a day?", "1 day is 1440 minutes, lad."),
            ("How many days are two weeks?", "2 weeks is 14 days, lad."),
            ("What is half a mile in meters?", "0.5 miles is about 804.67 metres, lad."),
            ("What is 100 degrees Fahrenheit in Celsius?", "100 degrees Fahrenheit is about 37.78 degrees Celsius, lad."),
            ("How much is 20 degrees in Fahrenheit?", "20 degrees Celsius is 68 degrees Fahrenheit, lad."),
            ("What's -40 celsius in fahrenheit?", "Minus 40 degrees Celsius is minus 40 degrees Fahrenheit, lad."),
        ] {
            assert_eq!(answer(asked).as_deref(), Some(said), "{asked}");
        }
    }

    #[test]
    fn sums_worked_out_here() {
        for (asked, said) in [
            ("What's 12 times 8?", "That's 96, lad."),
            ("5x6?", "That's 30, lad."),
            ("How much is two plus three times four?", "That's 14, lad."),
            ("What is 20% of 350?", "That's 70, lad."),
            ("What's fifteen percent of 80?", "That's 12, lad."),
            ("What's 10 divided by 3?", "About 3.33, lad."),
            ("1,500 minus 250", "That's 1250, lad."),
            ("five minus eight", "That's minus 3, lad."),
            ("What is two hundred and fifty thousand minus five?", "That's 249995, lad."),
            ("Calculate two point five times four.", "That's 10, lad."),
            ("What's the square root of 144?", "That's 12, lad."),
            ("What is 7 squared?", "That's 49, lad."),
            ("What's half of ninety?", "That's 45, lad."),
            ("What is 0.1 + 0.2?", "That's 0.3, lad."),
            ("What is 5 divided by 0?", "Nobody can divide by zero, lad. Not even me."),
        ] {
            assert_eq!(answer(asked).as_deref(), Some(said), "{asked}");
        }
    }

    #[test]
    fn everything_else_is_no_sum() {
        for s in [
            "", "24/7", "9 to 5", "5-10", "5 minutes to 10", "in 5 minutes", "In a minute.", "one two three", "5 times", "What is 5?", "How many minutes?", "What time is it?",
            "Set a timer for 5 minutes.", "Press Ctrl plus R.", "Press control plus 5.", "Play six feet under.", "Can you place six feet under?", "B minus 2b when",
            "as thousand kilometers an hour.", "In SMD components is 103 100 ohm or 100 kilo ohm?", "How many days until Christmas?", "How much is 5 dollars in rupees?",
            "How much is it in total?", "What's 5 kilos in meters?", "What is 5 meters in meters?", "Turn the volume to 20 percent.", "20 percent", "How much is 20 percent?",
            "One plus", "What is a meter?", "How long is a mile?", "How long is 5 feet?", "What is the square root of minus 4?", "1.2.3 plus 4", "How many seconds is it?",
        ] {
            assert_eq!(answer(s), None, "{s}");
        }
    }
}
