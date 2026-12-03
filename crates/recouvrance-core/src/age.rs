//! Durations as kubectl prints them in its columns.

/// kubectl's age ("45s", "2m3s", "5h", "3d4h", "2y") in seconds; None past what `i64` holds
/// (agents type durations too: `recent_changes`'s `since`).
pub fn age_seconds(age: &str) -> Option<i64> {
    let (mut total, mut num) = (0i64, 0i64);
    let mut digits = false;
    for c in age.chars() {
        if let Some(d) = c.to_digit(10) {
            num = num.checked_mul(10)?.checked_add(i64::from(d))?;
            digits = true;
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'y' => 31_536_000,
            _ => return None,
        };
        if !digits {
            return None;
        }
        total = total.checked_add(num.checked_mul(unit)?)?;
        (num, digits) = (0, false);
    }
    (!digits && total > 0 || age == "0s").then_some(total)
}

#[cfg(test)]
mod tests {
    #[test]
    fn kubectl_ages_read_as_seconds() {
        let a = super::age_seconds;
        assert_eq!(a("45s"), Some(45));
        assert_eq!(a("2m3s"), Some(123));
        assert_eq!(a("5h"), Some(18_000));
        assert_eq!(a("3d4h"), Some(3 * 86_400 + 4 * 3600));
        assert_eq!(a("2y"), Some(63_072_000));
        assert_eq!(a("0s"), Some(0));
        assert_eq!(a("<invalid>"), None);
        assert_eq!(a(""), None);
        assert_eq!(a("5"), None);
        assert_eq!(a("h5"), None);
        // Too big for seconds in an `i64`: none, not an overflow.
        assert_eq!(a("999999999999y"), None);
        assert_eq!(a("9223372036854775807s1s"), None);
        assert_eq!(a("9223372036854775807s"), Some(i64::MAX));
    }
}
