use crate::models::DownloadRequest;
use std::path::{Path, PathBuf};

const MAX_CUSTOM_FILENAME_UTF16_UNITS: usize = 180;
// Leave room in the 255-unit Windows component for " (9999)" and the extension.
const MAX_DEFAULT_STEM_UNITS: usize = 240;

fn is_windows_reserved_filename_stem(value: &str) -> bool {
    let upper = value.trim_end_matches(' ').to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|port| {
            matches!(port.as_bytes(), [b'1'..=b'9']) || matches!(port, "¹" | "²" | "³")
        })
}

fn truncate_utf16(value: &str, max_units: usize) -> &str {
    let mut used = 0;
    for (index, ch) in value.char_indices() {
        used += ch.len_utf16();
        if used > max_units {
            return &value[..index];
        }
    }
    value
}

fn sanitize_filename_component(raw: &str, limit: usize) -> Option<String> {
    let trimmed = raw.trim().trim_matches([' ', '.']);
    // Truncation can expose a device name such as "NUL" before a run of spaces.
    let mut cleaned: String = truncate_utf16(trimmed, limit)
        .trim_end_matches([' ', '.'])
        .chars()
        .map(|ch| {
            if ch.is_ascii_control()
                || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let stem_end = cleaned.find('.').unwrap_or(cleaned.len());
    if is_windows_reserved_filename_stem(&cleaned[..stem_end]) {
        cleaned.insert(stem_end, '_');
        cleaned.truncate(
            truncate_utf16(&cleaned, limit)
                .trim_end_matches([' ', '.'])
                .len(),
        );
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

pub(super) fn normalize_filename_override(raw: &str) -> Option<String> {
    // Queue overrides are stems. The editor already removed one typed suffix.
    sanitize_filename_component(raw, MAX_CUSTOM_FILENAME_UTF16_UNITS)
}

pub(super) fn build_output_template(staging_dir: &Path) -> String {
    // Every operation owns a separate directory. Keep the temporary stem
    // short even when yt-dlp appends format, fragment and partial suffixes.
    let dir = staging_dir
        .to_string_lossy()
        .replace('\\', "/")
        .replace('%', "%%");
    format!("{dir}/media.%(ext)s")
}

pub(super) fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn default_stem(title: &str, media_id: Option<&str>) -> String {
    let raw = match media_id {
        Some(id) => {
            // Only the displayed suffix is bounded. The full ID is still
            // checked against the downloader's record before publication.
            let id = truncate_utf16(id, 80);
            // Allow one escape character if the title starts with a device name.
            let budget = MAX_DEFAULT_STEM_UNITS - id.encode_utf16().count() - 4;
            let title = truncate_utf16(title.trim(), budget).trim_end();
            format!("{title} [{id}]")
        }
        None => title.to_owned(),
    };
    sanitize_filename_component(&raw, MAX_DEFAULT_STEM_UNITS).unwrap_or_else(|| "download".into())
}

fn output_extension<'a>(request: &DownloadRequest, staged: &'a Path) -> Result<&'a str, String> {
    let ext = staged
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())
        .ok_or("Downloaded file did not have a valid extension.")?;
    // A recorded transfer can be an intermediate file. The conversion
    // planner and ffprobe decide whether it can be published as-is.
    if let Some(target) = super::conversion::Target::for_format(&request.format) {
        if ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("jsonl") {
            return Err("The downloader returned metadata instead of media.".into());
        }
        return Ok(target.format());
    }
    // The extractor writes both ADTS and MP4-wrapped AAC as .m4a.
    // Keep the requested suffix here until the media probe identifies it.
    if request.format == "aac" && ext.eq_ignore_ascii_case("m4a") {
        return Ok("aac");
    }
    if ext.eq_ignore_ascii_case(&request.format)
        || (request.format == "opus" && ext.eq_ignore_ascii_case("ogg"))
    {
        return Ok(ext);
    }
    Err("Downloaded file did not match the requested output format.".into())
}

pub(super) fn build_final_output_path(
    request: &DownloadRequest,
    title: &str,
    staged_path: &Path,
) -> Result<PathBuf, String> {
    let stem = match &request.filename_override {
        Some(name) => normalize_filename_override(name)
            .ok_or("Custom filename must contain at least one valid character.")?,
        None => default_stem(title, request.expected_media_id.as_deref()),
    };
    let extension = output_extension(request, staged_path)?;
    Ok(Path::new(&request.output_dir).join(format!("{stem}.{extension}")))
}

pub(super) fn suffixed_output_path(base_path: &Path, suffix: usize) -> PathBuf {
    if suffix <= 1 {
        return base_path.to_path_buf();
    }
    // The destination is already sanitized. Reuse it verbatim so a collision
    // does not shorten the title or remove its media ID.
    let stem = base_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let extension = base_path.extension().and_then(|s| s.to_str());
    let filename = match extension {
        Some(ext) if !ext.is_empty() => format!("{stem} ({suffix}).{ext}"),
        _ => format!("{stem} ({suffix})"),
    };
    base_path.with_file_name(filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> DownloadRequest {
        DownloadRequest {
            url: "https://example.com/video".into(),
            quality: "best".into(),
            format: "mp4".into(),
            output_dir: r"C:\Users\Mr.W\100%Downloads".into(),
            cookie_config: None,
            filename_override: None,
            compat_config_path: None,
            selection: None,
            expected_media_id: Some("abc123".into()),
        }
    }

    #[test]
    fn stage_is_independent_of_title_and_custom_name() {
        let mut req = request();
        let template = "C:/Users/Mr.W/100%%Downloads/media.%(ext)s";
        assert_eq!(build_output_template(Path::new(&req.output_dir)), template);
        let stage = Path::new("media.mp4");
        let folder = Path::new(&req.output_dir);
        assert_eq!(
            build_final_output_path(&req, "Title", stage).unwrap(),
            folder.join("Title [abc123].mp4")
        );

        assert!(build_final_output_path(&req, "Title", Path::new("media.info.json")).is_err());
        req.filename_override = Some("CON: 100%? %(id)s".into());
        assert_eq!(build_output_template(folder), template);
        assert_eq!(
            build_final_output_path(&req, "ignored", stage).unwrap(),
            folder.join("CON_ 100%_ %(id)s.mp4")
        );
        req.format = "webm".into();
        assert_eq!(
            build_final_output_path(&req, "ignored", stage).unwrap(),
            folder.join("CON_ 100%_ %(id)s.webm")
        );
    }

    #[test]
    fn long_unicode_defaults_keep_the_id_and_room_for_collisions() {
        let mut req = request();
        req.format = "webm".into();
        let title = "📼".repeat(300);
        let path = build_final_output_path(&req, &title, Path::new("media.mkv")).unwrap();
        let suffixed = suffixed_output_path(&path, 9999);
        let name = suffixed.file_name().unwrap().to_str().unwrap();
        assert!(name.ends_with(" [abc123] (9999).webm"));
        assert!(name.encode_utf16().count() <= 255);
        let id = "id?/".repeat(100);
        let stem = default_stem(&title, Some(&id));
        assert!(!stem.contains(['/', '?']));
        assert!(stem.encode_utf16().count() <= MAX_DEFAULT_STEM_UNITS);
    }

    #[test]
    fn normalizes_reserved_extensions_and_utf16_length() {
        for reserved in ["conin$", "ConOut$", "com¹", "LPT³", "NUL "] {
            assert_eq!(
                normalize_filename_override(&format!("{reserved}.clip")),
                Some(format!("{reserved}_.clip"))
            );
        }
        assert_eq!(
            normalize_filename_override("NUL.txt"),
            Some("NUL_.txt".into())
        );
        assert_eq!(
            normalize_filename_override("clip.MP4"),
            Some("clip.MP4".into())
        );

        let truncated_device = format!("NUL{}tail", " ".repeat(180));
        assert_eq!(
            normalize_filename_override(&truncated_device).as_deref(),
            Some("NUL_")
        );
        assert!(default_stem(&format!("NUL.{}", "a".repeat(260)), Some("id")).ends_with(" [id]"));
        let long_name = format!("{}😀", "a".repeat(179));
        let normalized = normalize_filename_override(&long_name).expect("name should remain valid");
        assert_eq!(normalized.encode_utf16().count(), 179);
    }
}
