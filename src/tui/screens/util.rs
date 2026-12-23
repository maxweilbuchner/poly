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

/// Which equal-width summary columns to draw so no label or value touches its
/// neighbour. `widths[i]` is the widest text in column `i`; while that leaves
/// less than a two-space gap, the next column in `drop_order` is removed.
pub(super) fn summary_columns_that_fit(
    widths: &[usize],
    drop_order: &[usize],
    avail: usize,
) -> Vec<usize> {
    let mut keep: Vec<usize> = (0..widths.len()).collect();
    for &drop in drop_order {
        let widest = keep.iter().map(|&i| widths[i]).max().unwrap_or(0);
        if avail / keep.len().max(1) >= widest + 2 {
            break;
        }
        keep.retain(|&i| i != drop);
    }
    keep
}

#[cfg(test)]
mod tests {
    use super::{summary_columns_that_fit, truncate_middle};

    #[test]
    fn truncate_middle_keeps_both_ends() {
        assert_eq!(truncate_middle("short", 5), "short");
        assert_eq!(truncate_middle("the most votes in Ain?", 10), "the m…Ain?");
    }

    #[test]
    fn summary_columns_drop_in_order_until_the_gap_fits() {
        // 7 columns of width 11 need 13 each: 74 / 7 = 10, / 6 = 12, / 5 = 14.
        let widths = [9, 6, 10, 10, 11, 11, 11];
        assert_eq!(
            summary_columns_that_fit(&widths, &[4, 5, 3], 74),
            vec![0, 1, 2, 3, 6]
        );
        // Wide enough: nothing is dropped.
        assert_eq!(
            summary_columns_that_fit(&widths, &[4, 5, 3], 136),
            vec![0, 1, 2, 3, 4, 5, 6]
        );
    }
}
