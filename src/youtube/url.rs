//! YouTube URL / Video ID extraction and timestamp formatting utilities.

/// Returns `true` if `candidate` matches the standard 11-character YouTube video ID format.
pub fn is_valid_video_id(candidate: &str) -> bool {
    candidate.len() == 11
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Returns the canonical YouTube watch URL for a validated video ID.
pub fn canonical_watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

/// Extracts a YouTube 11-character video ID from a URL or raw ID string.
///
/// Supported inputs:
/// - Raw 11-character video ID (e.g. `dQw4w9WgXcQ`)
/// - Standard watch URL (`https://www.youtube.com/watch?v=...`, `m.youtube.com`, `music.youtube.com`)
/// - Short URL (`https://youtu.be/...`)
/// - Shorts / Embed / Live / legacy `/v/` URLs (`youtube.com/shorts/...`, `/embed/...`, `/live/...`)
/// - URLs with or without `https://` scheme and with arbitrary extra query parameters or fragments.
pub fn extract_video_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    if is_valid_video_id(trimmed) {
        return Some(trimmed.to_string());
    }

    // Strip optional scheme.
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("//"))
        .unwrap_or(trimmed);

    // Split host and the rest (path + query + fragment).
    let slash_idx = without_scheme.find('/')?;
    let (host_port, rest) = (&without_scheme[..slash_idx], &without_scheme[slash_idx..]);

    // Strip optional port and normalize host to lowercase.
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    // Separate fragment (`#...`), then query (`?...`).
    let without_fragment = rest.split('#').next().unwrap_or(rest);
    let (path, query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_fragment, None),
    };

    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    if host == "youtu.be" || host == "www.youtu.be" {
        if let Some(&first) = segments.first()
            && is_valid_video_id(first)
        {
            return Some(first.to_string());
        }
        return None;
    }

    let is_youtube_host = matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com"
    );
    if !is_youtube_host {
        return None;
    }

    // Check query parameter `v=...` first (standard `/watch?v=...`).
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((key, val)) = pair.split_once('=')
                && key == "v"
                && is_valid_video_id(val)
            {
                return Some(val.to_string());
            }
        }
    }

    // Check path-based formats: `/shorts/<id>`, `/embed/<id>`, `/live/<id>`, `/v/<id>`.
    if segments.len() >= 2
        && matches!(segments[0], "shorts" | "embed" | "live" | "v")
        && is_valid_video_id(segments[1])
    {
        return Some(segments[1].to_string());
    }

    None
}

/// Formats a playback time in seconds as `MM:SS` (or `H:MM:SS` for >= 1 hour).
pub fn format_timestamp(seconds: f64) -> String {
    let clamped = if seconds.is_finite() && seconds > 0.0 {
        seconds.floor() as u64
    } else {
        0
    };
    let hours = clamped / 3600;
    let mins = (clamped % 3600) / 60;
    let secs = clamped % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Parses a human-entered timestamp (`ss`, `mm:ss`, or `hh:mm:ss`) into seconds.
#[allow(dead_code)]
pub fn parse_timestamp(input: &str) -> Option<f64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        1 => {
            let secs: f64 = parts[0].parse().ok()?;
            if secs.is_finite() && secs >= 0.0 {
                Some(secs)
            } else {
                None
            }
        }
        2 => {
            let mins: u64 = parts[0].parse().ok()?;
            let secs: f64 = parts[1].parse().ok()?;
            if secs.is_finite() && (0.0..60.0).contains(&secs) {
                Some(mins as f64 * 60.0 + secs)
            } else {
                None
            }
        }
        3 => {
            let hours: u64 = parts[0].parse().ok()?;
            let mins: u64 = parts[1].parse().ok()?;
            let secs: f64 = parts[2].parse().ok()?;
            if mins < 60 && secs.is_finite() && (0.0..60.0).contains(&secs) {
                Some(hours as f64 * 3600.0 + mins as f64 * 60.0 + secs)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_raw_video_id() {
        assert_eq!(
            extract_video_id("dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("  abc_DEF-123  ").as_deref(),
            Some("abc_DEF-123")
        );
    }

    #[test]
    fn extracts_standard_watch_urls() {
        assert_eq!(
            extract_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/watch?list=PL123&v=dQw4w9WgXcQ&t=42s")
                .as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("http://m.youtube.com/watch?v=dQw4w9WgXcQ#top").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("music.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
    }

    #[test]
    fn extracts_short_shorts_embed_and_live_urls() {
        assert_eq!(
            extract_video_id("https://youtu.be/dQw4w9WgXcQ?t=15").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/embed/dQw4w9WgXcQ?enablejsapi=1").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/live/dQw4w9WgXcQ?si=xyz").as_deref(),
            Some("dQw4w9WgXcQ")
        );
    }

    #[test]
    fn rejects_invalid_or_non_youtube_urls() {
        assert_eq!(extract_video_id(""), None);
        assert_eq!(extract_video_id("short"), None);
        assert_eq!(
            extract_video_id("https://example.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/watch?v=too_short"),
            None
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/channel/UC123456"),
            None
        );
    }

    #[test]
    fn formats_and_parses_timestamps() {
        assert_eq!(format_timestamp(-5.0), "00:00");
        assert_eq!(format_timestamp(0.0), "00:00");
        assert_eq!(format_timestamp(65.9), "01:05");
        assert_eq!(format_timestamp(3661.0), "1:01:01");

        assert_eq!(parse_timestamp("45"), Some(45.0));
        assert_eq!(parse_timestamp("01:30"), Some(90.0));
        assert_eq!(parse_timestamp("1:02:03"), Some(3723.0));
        assert_eq!(parse_timestamp("1:75"), None);
        assert_eq!(parse_timestamp(""), None);
    }
}
