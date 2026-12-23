/// Right-pad `s` with spaces (so `s` sits on the left).
pub(super) fn pad_right(s: String, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s
    } else {
        let mut out = s;
        out.extend(std::iter::repeat_n(' ', width - len));
        out
    }
}

/// Left-pad `s` with spaces (so `s` sits on the right — for right-aligned numerics).
pub(super) fn pad_left(s: String, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s
    } else {
        let pad: String = std::iter::repeat_n(' ', width - len).collect();
        pad + &s
    }
}

pub(super) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

/// A price in cents, as fine as it is: "57¢", "99.6¢".
pub(super) fn cents(p: f64) -> String {
    format!("{}¢", (p * 10_000.0).round() / 100.0)
}

/// Cuts the middle out of `s`, for names that differ only near their end.
pub(super) fn truncate_middle(s: &str, max: usize) -> String {
    let len = s.chars().count();
    if len <= max {
        return s.to_string();
    }
    let tail = max.saturating_sub(1) / 2;
    let head = max.saturating_sub(1 + tail);
    let start: String = s.chars().take(head).collect();
    let end: String = s.chars().skip(len - tail).collect();
    format!("{}…{}", start.trim_end(), end.trim_start())
}

#[cfg(test)]
mod tests {
    use super::truncate_middle;

    #[test]
    fn truncate_middle_keeps_both_ends() {
        assert_eq!(truncate_middle("short", 5), "short");
        assert_eq!(truncate_middle("the most votes in Ain?", 10), "the m…Ain?");
    }
}
