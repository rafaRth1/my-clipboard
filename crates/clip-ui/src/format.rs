//! Text formatting for list subtitles and the preview footer.

use clip_core::Kind;

/// Longest text shown in the preview pane, in characters.
pub const PREVIEW_MAX_CHARS: usize = 20_000;

/// "just now", "2m ago", "1h ago", "3d ago".
pub fn time_ago(now_ms: i64, then_ms: i64) -> String {
    let minutes = (now_ms - then_ms).max(0) / 60_000;
    match minutes {
        0 => "just now".to_string(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

/// Footer label: "168 chars" for text, "1.2 MB" for images.
pub fn size_label(kind: Kind, size: i64) -> String {
    if kind != Kind::Image {
        return if size == 1 {
            "1 char".to_string()
        } else {
            format!("{size} chars")
        };
    }
    const KB: f64 = 1024.0;
    let bytes = size as f64;
    if bytes < KB {
        format!("{size} B")
    } else if bytes < KB * KB {
        format!("{:.1} KB", bytes / KB)
    } else {
        format!("{:.1} MB", bytes / (KB * KB))
    }
}

/// Text for the preview pane, cut at [`PREVIEW_MAX_CHARS`].
pub fn preview_text(text: &str) -> String {
    match text.char_indices().nth(PREVIEW_MAX_CHARS) {
        None => text.to_string(),
        Some((cut, _)) => format!("{}\n\n… (truncated)", &text[..cut]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn time_ago_buckets() {
        assert_eq!(time_ago(100_000, 100_000), "just now");
        assert_eq!(time_ago(100_000, 100_000 - 59_000), "just now");
        assert_eq!(time_ago(10 * MIN, 8 * MIN), "2m ago");
        assert_eq!(time_ago(200 * MIN, 140 * MIN), "1h ago");
        assert_eq!(time_ago(5 * 24 * 60 * MIN, 2 * 24 * 60 * MIN), "3d ago");
    }

    #[test]
    fn time_ago_in_future_is_just_now() {
        assert_eq!(time_ago(1_000, 5_000), "just now");
    }

    #[test]
    fn size_label_for_text_counts_chars() {
        assert_eq!(size_label(Kind::Code, 168), "168 chars");
        assert_eq!(size_label(Kind::Text, 1), "1 char");
    }

    #[test]
    fn size_label_for_images_uses_bytes() {
        assert_eq!(size_label(Kind::Image, 512), "512 B");
        assert_eq!(size_label(Kind::Image, 2_048), "2.0 KB");
        assert_eq!(size_label(Kind::Image, 1_572_864), "1.5 MB");
    }

    #[test]
    fn preview_text_is_truncated_on_char_boundary() {
        assert_eq!(preview_text("short"), "short");
        let long = "é".repeat(PREVIEW_MAX_CHARS + 10);
        let cut = preview_text(&long);
        assert!(cut.starts_with(&"é".repeat(PREVIEW_MAX_CHARS)));
        assert!(cut.ends_with("… (truncated)"));
    }
}
