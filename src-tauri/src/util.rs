use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// Current Unix epoch time in milliseconds (the canonical unit in the schema).
pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Lowercase SHA-256 hex digest used for content-addressed asset filenames and
/// upload deduplication.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Convert a free-form MIME type to a safe file extension (no leading dot).
pub fn extension_for_mime(mime_type: &str) -> &'static str {
    let essence = mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    match essence.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/webm" => "weba",
        "audio/mp4" | "audio/m4a" => "m4a",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/markdown" => "md",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/csv" => "csv",
        _ => "bin",
    }
}

/// Parse an RFC 3339 / ISO 8601 timestamp into Unix epoch milliseconds.
///
/// Local session stores use both `2024-05-01T12:00:00.000Z` and offset forms
/// such as `2024-05-01T15:00:00+03:00`. Fractional seconds beyond milliseconds
/// are truncated.
pub fn parse_rfc3339_millis(value: &str) -> Option<i64> {
    let value = value.trim();
    let separator = value.find(['T', 't'])?;
    let (date_part, time_part) = value.split_at(separator);
    let time_part = &time_part[1..];

    let mut date_fields = date_part.split('-');
    let year: i64 = date_fields.next()?.parse().ok()?;
    let month: u32 = date_fields.next()?.parse().ok()?;
    let day: u32 = date_fields.next()?.parse().ok()?;
    if date_fields.next().is_some() {
        return None;
    }

    let (time_part, offset_minutes) = split_timezone_offset(time_part)?;

    let mut time_fields = time_part.split(':');
    let hour: i64 = time_fields.next()?.parse().ok()?;
    let minute: i64 = time_fields.next()?.parse().ok()?;
    let seconds_field = time_fields.next()?;
    if time_fields.next().is_some() {
        return None;
    }

    let (second_str, fraction) = match seconds_field.split_once('.') {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (seconds_field, None),
    };
    let second: i64 = second_str.parse().ok()?;

    let millis = fraction
        .map(|fraction| {
            let digits: String = fraction.chars().take(3).collect();
            let digits = format!("{digits:0<3}");
            digits.parse::<i64>().unwrap_or(0)
        })
        .unwrap_or(0);

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;

    Some((seconds - offset_minutes * 60) * 1_000 + millis)
}

fn split_timezone_offset(time: &str) -> Option<(&str, i64)> {
    if let Some(stripped) = time.strip_suffix('Z').or_else(|| time.strip_suffix('z')) {
        return Some((stripped, 0));
    }

    let index = time.rfind(['+', '-'])?;
    let (time_part, offset) = time.split_at(index);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let (hours, minutes) = offset[1..].split_once(':')?;
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = minutes.parse().ok()?;

    Some((time_part, sign * (hours * 60 + minutes)))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (i64::from(month) + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;

    era * 146_097 + day_of_era - 719_468
}

/// Decode standard base64 (with optional padding and whitespace).
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        Some(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }

    let mut output = Vec::with_capacity(input.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    let mut padding = 0usize;

    for byte in input.bytes() {
        match byte {
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            b'=' => {
                padding += 1;
                continue;
            }
            _ => {}
        }

        if padding > 0 {
            return None;
        }

        let value = value(byte)?;
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;

        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }

    if padding > 2 {
        return None;
    }

    Some(output)
}

/// Collapse whitespace and shorten free-form text for conversation titles.
pub fn truncate_title(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }

    let mut title: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    title.push('…');
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_known_sha256_digests() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn maps_mime_types_to_safe_extensions() {
        assert_eq!(extension_for_mime("image/png"), "png");
        assert_eq!(extension_for_mime("IMAGE/JPEG; charset=binary"), "jpg");
        assert_eq!(extension_for_mime("application/x-unknown"), "bin");
    }

    #[test]
    fn parses_rfc3339_timestamps() {
        assert_eq!(parse_rfc3339_millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_millis("2024-05-01T12:00:00.123Z"),
            Some(1_714_564_800_123)
        );
        assert_eq!(
            parse_rfc3339_millis("2024-05-01T15:00:00+03:00"),
            Some(1_714_564_800_000)
        );
        assert_eq!(
            parse_rfc3339_millis("2024-05-01T09:00:00.5-03:00"),
            Some(1_714_564_800_500)
        );
        assert_eq!(parse_rfc3339_millis("not a timestamp"), None);
        assert_eq!(parse_rfc3339_millis("2024-13-01T00:00:00Z"), None);
    }

    #[test]
    fn decodes_base64_payloads() {
        assert_eq!(decode_base64("aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(decode_base64("aGVsbG8"), Some(b"hello".to_vec()));
        assert_eq!(decode_base64("aGVs bG8=\n"), Some(b"hello".to_vec()));
        assert_eq!(decode_base64("not base64!"), None);
    }

    #[test]
    fn truncates_titles_on_char_boundaries() {
        assert_eq!(truncate_title("  hello   world  ", 32), "hello world");
        assert_eq!(truncate_title("abcdefghij", 5), "abcd…");
        assert_eq!(truncate_title("çğıöşü", 3), "çğ…");
    }
}
