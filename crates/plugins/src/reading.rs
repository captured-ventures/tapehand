//! What plugins write for their values, and which position of a knob a text means. Most plugins
//! can turn a text into a position themselves; some can't even read their own, or take any text
//! for something. So what a plugin made of a text is compared with how that reads, and the
//! position can be searched for by the readings alone.

use std::borrow::Cow;

/// A reading with its units.
pub fn with_units(text: &str, units: &str) -> String {
    let (t, u) = (&*plain_number(text.trim()), units.trim());
    // most plugins leave the units to the host, some write them
    if u.is_empty() || t.is_empty() || t.ends_with(u) || !t.ends_with(|c: char| c.is_ascii_digit()) { t.into() } else { format!("{t} {u}") }
}

/// "80.000000" and "120.000008" are how some plugins write 80 and 120.
fn plain_number(t: &str) -> Cow<'_, str> {
    match t.split_once('.') {
        Some((_, d)) if d.len() > 2 && d.bytes().all(|b| b.is_ascii_digit()) => {
            let short = if d.len() > 4 { t.parse::<f64>().map_or(Cow::Borrowed(t), |v| Cow::Owned(format!("{v:.4}"))) } else { Cow::Borrowed(t) };
            let short = short.trim_end_matches('0').trim_end_matches('.');
            Cow::Owned(if short == "-0" { "0" } else { short }.to_string())
        }
        _ => Cow::Borrowed(t),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind { Time, Frequency, Other }

/// The first number of a text and what follows it.
#[derive(Clone, Debug, PartialEq)]
struct Quantity {
    number: f64,
    decimals: i32,
    kind: Kind,
    /// Seconds or hertz in one of its units.
    scale: f64,
    rest: String,
}

fn quantity(text: &str) -> Option<Quantity> {
    let s = text.trim().replace('\u{2212}', "-").to_lowercase();
    let (number, decimals, rest) = match s.find(|c: char| c.is_ascii_digit()) {
        Some(digit) => {
            let from = if s[..digit].ends_with('.') { digit - 1 } else { digit };
            let end = s[from..].find(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(s.len(), |n| from + n);
            let digits = s[from..end].trim_end_matches('.');
            let n: f64 = digits.parse().ok()?;
            let decimals = digits.split_once('.').map_or(0, |(_, d)| d.len() as i32);
            (if s[..from].trim_end().ends_with('-') { -n } else { n }, decimals, s[end..].trim().to_string())
        }
        None => {
            let (at, len) = s.find("inf").map(|i| (i, 3)).or_else(|| s.find('\u{221e}').map(|i| (i, 3)))?;
            (if s[..at].trim_end().ends_with('-') { f64::NEG_INFINITY } else { f64::INFINITY }, 0, s[at + len..].trim().to_string())
        }
    };
    let word: String = rest.chars().take_while(|c| c.is_alphabetic()).collect();
    let (kind, scale) = match word.as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => (Kind::Time, 1.0),
        "ms" | "msec" | "millisecond" | "milliseconds" => (Kind::Time, 1e-3),
        "us" | "\u{b5}s" | "\u{3bc}s" => (Kind::Time, 1e-6),
        "hz" => (Kind::Frequency, 1.0),
        "khz" | "k" => (Kind::Frequency, 1e3),
        _ => (Kind::Other, 1.0),
    };
    Some(Quantity { number, decimals, kind, scale, rest })
}

impl Quantity {
    /// What `other` says, in the units of `self`.
    fn from(&self, other: &Quantity) -> Option<f64> {
        if self.kind == Kind::Other { return Some(other.number); }
        (self.kind == other.kind).then(|| other.number * other.scale / self.scale)
    }

    /// "50 L" and "50 R", "1/4" and "1/8".
    fn said_otherwise(&self, other: &Quantity) -> bool {
        let digits = |q: &Quantity| q.rest.contains(|c: char| c.is_ascii_digit());
        if digits(self) && digits(other) { return self.rest != other.rest; }
        let letter = |q: &Quantity| q.rest.chars().find(|c| c.is_alphabetic());
        self.kind == Kind::Other && other.kind == Kind::Other && matches!((letter(self), letter(other)), (Some(a), Some(b)) if a != b)
    }
}

fn same(a: &str, b: &str) -> bool { a.trim().to_lowercase() == b.trim().to_lowercase() }

/// Whether a reading is clearly something else than what was asked for.
pub fn differs(asked: &str, reads: &str) -> bool {
    if same(asked, reads) { return false; }
    match (quantity(asked), quantity(reads)) {
        (Some(a), Some(r)) => {
            // as exact as the reading is
            let near = |v: f64| v == r.number || (v - r.number).abs() <= 0.6 * 10f64.powi(-r.decimals) + 0.01 * r.number.abs();
            let ok = match r.from(&a).filter(|_| a.kind == r.kind) {
                Some(v) => near(v),
                // one of them has no units
                None => (a.kind == Kind::Other || r.kind == Kind::Other) && (near(a.number) || near(a.number * 1000.0) || near(a.number / 1000.0)),
            };
            !ok || a.said_otherwise(&r)
        }
        (None, None) => {
            let (a, r) = (asked.trim().to_lowercase(), reads.trim().to_lowercase());
            !a.contains(&r) && !r.contains(&a)
        }
        _ => true,
    }
}

/// The position, 0..=1, at which a parameter reads as asked for. `steps` is the number
/// of settings less one, 0 for a continuous one.
pub fn position(asked: &str, steps: i32, read: impl Fn(f64) -> String) -> Option<f64> {
    let n = if (1..=1000).contains(&steps) { steps } else { 64 };
    let mut grid: Vec<(f64, String)> = Vec::with_capacity((n + 1) as usize);
    for i in 0..=n {
        let x = i as f64 / n as f64;
        let t = read(x);
        if same(&t, asked) { return Some(x); }
        grid.push((x, t));
    }
    let want = quantity(asked).filter(|q| q.number.is_finite())?;
    let value = |t: &str| quantity(t).and_then(|q| want.from(&q));
    let known: Vec<(f64, Option<f64>)> = grid.iter().map(|(x, t)| (*x, value(t))).skip_while(|(_, v)| v.is_none()).collect();
    // from the first that reads as a number to the last; an "Off" at an end is left out
    let last = known.iter().rposition(|(_, v)| v.is_some())?;
    let known: Vec<(f64, f64)> = known[..=last].iter().map(|(x, v)| v.map(|v| (*x, v))).collect::<Option<_>>()?;
    let ((lo, first), (hi, end)) = (known[0], known[last]);
    let up = if first <= end { 1.0 } else { -1.0 };
    // a pan that reads 100 L .. C .. 100 R, or numbers that mix ms and s, can't be searched
    if known.windows(2).any(|w| (w[1].1 - w[0].1) * up < 0.0) { return None; }
    let a = want.number * up;
    if a < first * up || a > end * up { return None; }
    let at = if steps > 0 && n == steps {
        known.iter().min_by(|p, q| (p.1 - want.number).abs().total_cmp(&(q.1 - want.number).abs()))?.0
    } else {
        // the middle of the positions that read so, narrowed to the bracketing grid cell first
        let edge = |over: &dyn Fn(f64) -> bool| {
            let idx = known.partition_point(|&(_, v)| !over(v * up));
            let (mut l, mut h) = if idx > 0 && idx < known.len() { (known[idx - 1].0, known[idx].0) } else { (lo, hi) };
            for _ in 0..34 {
                let m = 0.5 * (l + h);
                if value(&read(m)).is_some_and(|v| over(v * up)) { h = m } else { l = m }
            }
            0.5 * (l + h)
        };
        let (from, to) = (if first * up >= a { lo } else { edge(&|v| v >= a) }, if end * up <= a { hi } else { edge(&|v| v > a) });
        0.5 * (from + to)
    };
    (!differs(asked, &read(at))).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings() {
        assert_eq!([with_units("80.000000", "%"), with_units("2.575000", "s"), with_units("0.000000", ""), with_units("1.50", "x")], ["80 %", "2.575 s", "0", "1.50 x"]);
        assert_eq!([with_units("120.000008", "Hz"), with_units("0.300003", ""), with_units("-0.000012", "")], ["120 Hz", "0.3", "0"]);
        assert_eq!([with_units("-6.0", "dB"), with_units("-6.0 dB", "dB"), with_units("Off", "dB"), with_units("3", ""), with_units("", "dB")], ["-6.0 dB", "-6.0 dB", "Off", "3", ""]);
        for (asked, reads) in [
            ("2.5 s", "2.5 s"), ("2.5", "2.50 s"), ("2500 ms", "2.5 s"), ("2.5 s", "2500"), ("1.2 kHz", "1200 Hz"), ("1200 Hz", "1.2k"), ("-3", "\u{2212}3.0 dB"),
            ("3:1", "3.00"), ("10 ms", "10.04 ms"), ("Hall", "Large Hall"), ("on", "On"), ("-inf dB", "-inf"), ("80%", "80 %"), ("2 seconds", "2.0 s"),
            ("- 6.0", "-6 dB"), ("-.5", "-0.50"),
        ] { assert!(!differs(asked, reads), "{asked} / {reads}"); }
        for (asked, reads) in [
            ("10 ms", "50 ms"), ("0.10 s", "0.15 s"), ("10 ms", "10 s"), ("-33 dB", "-30.00 dB"), ("50 L", "50 R"), ("1/4", "1/8"), ("Hall", "Plate"), ("-inf", "-60 dB"), ("3 dB", "-3 dB"),
        ] { assert!(differs(asked, reads), "{asked} / {reads}"); }
    }

    #[test]
    fn positions_by_the_readings() {
        let near = |got: Option<f64>, want: f64| assert!(got.is_some_and(|x| (x - want).abs() < 2e-3), "{got:?}, not {want}");
        let db = |x: f64| format!("{:.2} dB", x * 60.0 - 60.0);
        near(position("-33 dB", 0, db), 0.45);
        near(position("-33.00", 0, db), 0.45);
        near(position("0 dB", 0, db), 1.0);
        assert_eq!(position("3 dB", 0, db), None);
        // logarithmic, with a silent end, and the wrong way round
        let gain = |x: f64| if x == 0.0 { "-inf".into() } else { format!("{:.2} dB", 20.0 * (x * 4.0).log10()) };
        near(position("0 dB", 0, gain), 0.25);
        assert_eq!(position("-inf", 0, gain), Some(0.0));
        near(position("2 kHz", 0, |x| format!("{:.0} Hz", 20_000.0 - x * 19_000.0)), 18.0 / 19.0);
        // units that change on the way
        let time = |x: f64| { let s = 0.004 * 8000f64.powf(x); if s < 1.0 { format!("{:.2} ms", s * 1000.0) } else { format!("{s:.2} s") } };
        near(position("2 s", 0, time), (500f64).ln() / 8000f64.ln());
        near(position("40 ms", 0, time), 10f64.ln() / 8000f64.ln());
        assert_eq!(position("5", 0, time), None, "5 ms or 5 s");
        // settings
        let list = |x: f64| ["1/1", "1/2", "1/4", "1/8"][(x * 3.0).round() as usize].to_string();
        near(position("1/4", 3, list), 2.0 / 3.0);
        assert_eq!(position("1/16", 3, list), None);
        near(position("44", 4, |x| format!("{} st", 40.0 + x * 4.0)), 1.0);
        // the middle of what reads the same
        near(position("50 %", 0, |x| format!("{:.0} %", x * 100.0)), 0.5);
        // no way to tell the sides apart by numbers
        let pan = |x: f64| if x < 0.5 { format!("{:.0} L", 100.0 - 200.0 * x) } else { format!("{:.0} R", 200.0 * x - 100.0) };
        assert_eq!(position("30 L", 0, pan), None);
        assert_eq!(position("x", 0, pan), None);
    }
}
