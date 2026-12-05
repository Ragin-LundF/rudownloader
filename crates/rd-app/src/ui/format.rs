//! Number formats of the prototype: decimal units, "–" for unknown values.

const KB: f64 = 1e3;
const MB: f64 = 1e6;
const GB: f64 = 1e9;

pub fn bytes(value: u64) -> String {
    let b = value as f64;
    if b >= GB {
        let decimals = if b >= 100.0 * GB { 0 } else { 2 };
        format!("{:.*} GB", decimals, b / GB)
    } else if b >= MB {
        let decimals = if b >= 100.0 * MB { 0 } else { 1 };
        format!("{:.*} MB", decimals, b / MB)
    } else {
        format!("{:.0} KB", b / KB)
    }
}

pub fn speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "–".to_owned()
    } else {
        format!("{}/s", bytes(bytes_per_sec))
    }
}

/// Time left for `remaining` bytes at `bytes_per_sec`; "–" when nothing moves.
pub fn eta(remaining: u64, bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 || remaining == 0 {
        return "–".to_owned();
    }
    let secs = remaining.div_ceil(bytes_per_sec);
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {:02} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_use_decimal_units_with_fewer_decimals_for_large_values() {
        assert_eq!(bytes(0), "0 KB");
        assert_eq!(bytes(1_499), "1 KB");
        assert_eq!(bytes(1_500_000), "1.5 MB");
        assert_eq!(bytes(250_000_000), "250 MB");
        assert_eq!(bytes(1_620_000_000), "1.62 GB");
        assert_eq!(bytes(412_000_000_000), "412 GB");
    }

    #[test]
    fn speed_zero_is_a_dash() {
        assert_eq!(speed(0), "–");
        assert_eq!(speed(9_400_000), "9.4 MB/s");
    }

    #[test]
    fn eta_rounds_up_and_switches_units() {
        assert_eq!(eta(100, 0), "–");
        assert_eq!(eta(0, 100), "–");
        assert_eq!(eta(101, 100), "2 s");
        assert_eq!(eta(125 * 100, 100), "2 min 05 s");
        assert_eq!(eta(3 * 3600 * 100 + 42 * 60 * 100, 100), "3 h 42 min");
    }
}
