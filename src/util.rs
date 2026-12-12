use std::io::Cursor;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Local, TimeZone};
use egui::Color32;

pub fn data_dir() -> PathBuf {
    if let Some(dirs) = directories::ProjectDirs::from("", "", "Folio") {
        dirs.data_local_dir().to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

pub fn ensure_data_dir() -> PathBuf {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

pub fn format_duration_long(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours} hr {minutes} min")
    } else {
        format!("{minutes} min")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn local_datetime(ts: i64) -> DateTime<Local> {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(Local::now)
}

pub fn date_label(ts: i64) -> String {
    let dt = local_datetime(ts);
    let today = Local::now().date_naive();
    let date = dt.date_naive();
    if date == today {
        "Today".to_string()
    } else if Some(date) == today.pred_opt() {
        "Yesterday".to_string()
    } else if date.year() == today.year() {
        dt.format("%A, %b %-d").to_string()
    } else {
        dt.format("%b %-d, %Y").to_string()
    }
}

pub fn time_label(ts: i64) -> String {
    local_datetime(ts).format("%H:%M").to_string()
}

pub fn short_date(ts: i64) -> String {
    local_datetime(ts).format("%b %-d, %Y").to_string()
}

pub fn day_key(ts: i64) -> String {
    local_datetime(ts).format("%Y-%m-%d").to_string()
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

pub fn initials(title: &str) -> String {
    title
        .split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .take(2)
        .filter_map(|w| w.chars().next())
        .collect::<String>()
        .to_uppercase()
}

pub fn hex_to_color(hex: &str) -> Option<Color32> {
    let hex = hex.trim().trim_start_matches('#').as_bytes();
    let (r, g, b) = match hex.len() {
        6 | 8 => (
            parse_hex_byte(&hex[0..2])?,
            parse_hex_byte(&hex[2..4])?,
            parse_hex_byte(&hex[4..6])?,
        ),
        _ => return None,
    };
    Some(Color32::from_rgb(r, g, b))
}

fn parse_hex_byte(hex: &[u8]) -> Option<u8> {
    let hex = std::str::from_utf8(hex).ok()?;
    u8::from_str_radix(hex, 16).ok()
}

pub fn color_to_hex(color: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b())
}

/// Decode a supported image format with explicit dimension and allocation
/// limits. Covers come from user-supplied books, so avoid decompression bombs.
pub fn decode_image_bounded(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
    max_alloc: u64,
) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_width);
    limits.max_image_height = Some(max_height);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    reader.decode().ok()
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

pub fn is_dark(color: Color32) -> bool {
    let luminance =
        0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32;
    luminance < 140.0
}

pub fn contrast_text(background: Color32) -> Color32 {
    if is_dark(background) {
        Color32::from_rgb(245, 243, 238)
    } else {
        Color32::from_rgb(28, 26, 24)
    }
}

pub fn normalized_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn supported_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "epub"
                    | "pdf"
                    | "fb2"
                    | "txt"
                    | "text"
                    | "html"
                    | "htm"
                    | "xhtml"
                    | "md"
                    | "markdown"
            )
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(65), "1m");
        assert_eq!(format_duration(3 * 3600 + 25 * 60), "3h 25m");
    }

    #[test]
    fn colors() {
        assert_eq!(hex_to_color("#ff0000"), Some(Color32::from_rgb(255, 0, 0)));
        assert_eq!(color_to_hex(Color32::from_rgb(0, 128, 255)), "#0080FF");
        assert_eq!(hex_to_color("界界"), None);
    }
}
