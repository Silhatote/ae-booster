//! Numbers the way each language writes them: 26.876 and 24,8 in Portuguese, 26,876 and 24.8
//! in English.

use crate::i18n::is_english;

fn separators() -> (char, char) {
    if is_english() {
        (',', '.')
    } else {
        ('.', ',')
    }
}

/// 26876 → "26.876" / "26,876".
pub fn int(n: u64) -> String {
    let (thousands, _) = separators();
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out.push(thousands);
        }
        out.push(c);
    }
    out
}

/// 24.83 with 1 place → "24,8" / "24.8".
pub fn dec(x: f64, places: usize) -> String {
    let (thousands, decimal) = separators();
    let s = format!("{:.*}", places, x.abs());
    let (whole, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut out = String::new();
    if x < 0.0 && s.chars().any(|c| c.is_ascii_digit() && c != '0') {
        out.push('-');
    }
    for (k, c) in whole.chars().enumerate() {
        if k > 0 && (whole.len() - k).is_multiple_of(3) {
            out.push(thousands);
        }
        out.push(c);
    }
    if !frac.is_empty() {
        out.push(decimal);
        out.push_str(frac);
    }
    out
}

/// A percentage with one decimal place: "42,3%".
pub fn pct(fraction: f64) -> String {
    format!("{}%", dec((fraction * 100.0).clamp(0.0, 100.0), 1))
}

const MB: f64 = 1_048_576.0;

/// A size: "980 KB", "12,4 MB", "259 MB", "2,31 GB".
pub fn bytes(n: u64) -> String {
    let n = n as f64;
    if n < MB {
        format!("{} KB", dec((n / 1024.0).ceil(), 0))
    } else if n < 100.0 * MB {
        format!("{} MB", dec(n / MB, 1))
    } else if n < 1024.0 * MB {
        format!("{} MB", dec(n / MB, 0))
    } else {
        format!("{} GB", dec(n / (1024.0 * MB), 2))
    }
}

/// "109 / 259 MB": both in the unit of the total.
pub fn bytes_of(done: u64, total: u64) -> String {
    let t = total as f64;
    let (unit, div, places) = if t < MB {
        ("KB", 1024.0, 0)
    } else if t < 100.0 * MB {
        ("MB", MB, 1)
    } else if t < 1024.0 * MB {
        ("MB", MB, 0)
    } else {
        ("GB", 1024.0 * MB, 2)
    };
    format!(
        "{} / {} {unit}",
        dec(done as f64 / div, places),
        dec(t / div, places)
    )
}

/// A speed: "850 KB/s", "12,4 MB/s".
pub fn speed(bytes_per_sec: f32) -> String {
    format!("{}/s", bytes(bytes_per_sec.max(0.0) as u64))
}

/// Time left: "< 1 min", "6 min", "1 h 05 min".
pub fn eta(secs: f32) -> String {
    let mins = (secs / 60.0).round() as u64;
    if secs < 45.0 {
        tr!("< 1 min", "< 1 min").to_string()
    } else if mins < 60 {
        format!("{mins} min")
    } else {
        format!("{} h {:02} min", mins / 60, mins % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{set_language, Language};

    #[test]
    fn both_languages() {
        set_language(Language::Pt);
        assert_eq!(int(26876), "26.876");
        assert_eq!(dec(24.83, 1), "24,8");
        assert_eq!(bytes(271_581_184), "259 MB");
        assert_eq!(bytes_of(114_294_784, 271_581_184), "109 / 259 MB");
        assert_eq!(pct(0.4234), "42,3%");
        set_language(Language::En);
        assert_eq!(int(26876), "26,876");
        assert_eq!(int(999), "999");
        assert_eq!(dec(1234.5, 1), "1,234.5");
        assert_eq!(bytes(2_480_000_000), "2.31 GB");
        assert_eq!(eta(3900.0), "1 h 05 min");
        assert_eq!(eta(10.0), "< 1 min");
    }
}
