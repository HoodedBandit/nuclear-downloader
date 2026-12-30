use super::naming::normalize_filename_override;
use crate::app_error::AppError;
use crate::models::{CookieConfig, DownloadRequest, MediaSelection};
use std::io::Write;
use std::path::{Path, PathBuf};
use url::Url;

pub(super) const MAX_ACTIONABLE_FIELD_BYTES: usize = 4 * 1024;
pub(super) const VIDEO_FORMATS: &[&str] = &["mp4", "mkv", "webm"];
pub(crate) const AUDIO_FORMATS: &[&str] = &["mp3", "flac", "wav", "aac", "opus"];
const COOKIE_BROWSERS: &[&str] = &["firefox", "chrome", "edge", "brave", "opera", "chromium"];

pub(super) fn download_url(raw: &str) -> Option<Url> {
    // Validate the string we pass to the extractor. The URL parser can
    // silently repair missing slashes and strip embedded newlines or tabs.
    let (scheme, body) = raw.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || body.starts_with(['/', '\\'])
        || raw.chars().any(char::is_control)
        || body
            .match_indices("://")
            .any(|(at, _)| joined_link(&body[..at]))
    {
        return None;
    }
    Url::parse(raw).ok()
}

// A single-line paste can join two links with a space or no separator.
// Preserve redirects and archive links with a nested URL in a query or path.
fn joined_link(before_separator: &str) -> bool {
    let bytes = before_separator.as_bytes();
    for scheme in [b"http".as_slice(), b"https"] {
        let Some(start) = bytes.len().checked_sub(scheme.len()) else {
            continue;
        };
        if bytes[start..].eq_ignore_ascii_case(scheme) {
            return !matches!(
                bytes[..start].last(),
                Some(b'/' | b'=' | b'?' | b'#' | b'&' | b':')
            );
        }
    }
    false
}

pub async fn validate_fetch_request(
    url: &str,
    cookie_config: Option<&CookieConfig>,
    compat_config_path: Option<&str>,
) -> Result<(), String> {
    validate_media_source(url, None, None)?;
    validate_access_settings(cookie_config, compat_config_path).await
}

pub(crate) async fn validate_access_settings(
    cookie_config: Option<&CookieConfig>,
    compat_config_path: Option<&str>,
) -> Result<(), String> {
    let cookie_file = validate_cookie_config(cookie_config)?;
    if let Some(path) = compat_config_path {
        validate_actionable_input("compatibility config path", path)?;
    }
    let compat_file = compat_config_path
        .map(str::trim)
        .filter(|path| !path.is_empty());
    if cookie_file.is_none() && compat_file.is_none() {
        return Ok(());
    }

    // A disconnected drive or a locked file must not stall async workers.
    // No content is read and neither path appears in an error message.
    let cookies = cookie_file.map(PathBuf::from);
    let compat = compat_file.map(PathBuf::from);
    tokio::task::spawn_blocking(move || {
        if let Some(path) = cookies {
            check_readable_file(&path, "Cookie file")?;
        }
        if let Some(path) = compat {
            check_readable_file(&path, "Compatibility config file")?;
        }
        Ok(())
    })
    .await
    .map_err(|_| "Could not finish checking the selected files.")?
}

fn check_readable_file(path: &Path, label: &str) -> Result<(), String> {
    match std::fs::File::open(path).and_then(|file| file.metadata()) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(format!("{label} must be a regular file.")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("{label} was not found."))
        }
        Err(_) => Err(format!(
            "{label} could not be opened. Check its permissions and close any program locking it."
        )),
    }
}

pub(crate) fn validate_media_source(
    url: &str,
    selection: Option<&MediaSelection>,
    expected_media_id: Option<&str>,
) -> Result<(), String> {
    validate_actionable_input("URL", url)?;
    if download_url(url).is_none() {
        return Err("Only a single http:// or https:// URL is allowed.".into());
    }
    if let Some(selection) = selection {
        selection.validate()?;
    }
    if let Some(id) = expected_media_id {
        validate_actionable_input("expected media ID", id)?;
        if id.is_empty() || id.trim() != id || id.chars().any(char::is_control) {
            return Err("Expected media ID is malformed.".into());
        }
    }
    Ok(())
}

/// An omitted setting is unchanged. Only a complete request may start a job.
pub(crate) fn validate_output_settings(
    format: Option<&str>,
    quality: Option<&str>,
    folder: Option<&str>,
    filename: Option<&str>,
) -> Result<(), String> {
    if let Some(format) = format {
        validate_actionable_input("output format", format)?;
        if !is_allowed_format(format) {
            return Err("Unsupported output format.".into());
        }
    }
    if let Some(quality) = quality {
        validate_actionable_input("quality", quality)?;
        if !is_allowed_quality(quality) {
            return Err("Unsupported quality selection.".into());
        }
    }
    if let Some(folder) = folder {
        validate_actionable_input("output folder", folder)?;
        if folder.trim().is_empty() {
            return Err("Output folder is not set.".into());
        }
    }
    if let Some(filename) = filename {
        validate_actionable_input("custom filename", filename)?;
        if normalize_filename_override(filename).is_none() {
            return Err("Custom filename must contain at least one valid character.".into());
        }
    }
    Ok(())
}

pub async fn validate_download_request(request: &DownloadRequest) -> Result<(), String> {
    validate_media_source(
        &request.url,
        request.selection.as_ref(),
        request.expected_media_id.as_deref(),
    )?;
    validate_output_settings(
        Some(&request.format),
        Some(&request.quality),
        Some(&request.output_dir),
        request.filename_override.as_deref(),
    )?;
    validate_access_settings(
        request.cookie_config.as_ref(),
        request.compat_config_path.as_deref(),
    )
    .await
}

pub(crate) fn validate_audio_output(format: &str, has_audio: bool) -> Result<(), AppError> {
    if !has_audio && AUDIO_FORMATS.contains(&format) {
        Err(AppError::invalid(
            "Audio-only output is unavailable because this item has no audio stream.",
        ))
    } else {
        Ok(())
    }
}

pub async fn validate_output_directory(path: &str) -> Result<String, AppError> {
    validate_actionable_input("output folder", path).map_err(AppError::invalid)?;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid("Output folder is not set."));
    }
    let path = PathBuf::from(trimmed);
    tokio::task::spawn_blocking(move || probe_output_directory(&path))
        .await
        .map_err(|_| AppError::internal("The output folder check did not finish."))?
}

fn check_output_directory_type(path: &Path) -> Result<(), AppError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        AppError::new(
            "output_directory_unavailable",
            "The selected output folder could not be inspected.",
        )
        .with_detail(error.kind().to_string())
    })?;
    if !metadata.is_dir() || crate::file_checks::is_reparse_metadata(&metadata) {
        return Err(AppError::new(
            "output_directory_unsafe",
            "The selected output folder must be a regular local directory.",
        ));
    }
    Ok(())
}

fn probe_output_directory(path: &Path) -> Result<String, AppError> {
    std::fs::create_dir_all(path).map_err(|error| {
        AppError::new(
            "output_directory_unavailable",
            "The selected output folder could not be created.",
        )
        .with_detail(error.kind().to_string())
    })?;
    check_output_directory_type(path)?;
    let canonical = path.canonicalize().map_err(|error| {
        AppError::new(
            "output_directory_unavailable",
            "The selected output folder could not be resolved.",
        )
        .with_detail(error.kind().to_string())
    })?;
    check_output_directory_type(&canonical)?;
    validate_actionable_input("output folder", &canonical.to_string_lossy())
        .map_err(AppError::invalid)?;

    #[cfg(windows)]
    if crate::windows_file::free_space_bytes(&canonical).map_err(|_| {
        AppError::new(
            "output_directory_unavailable",
            "Available output disk space could not be determined.",
        )
    })? == 0
    {
        return Err(AppError::new(
            "output_directory_full",
            "The selected output volume has no available space.",
        ));
    }

    let probe = canonical.join(format!(".nuclear-write-probe-{}", uuid::Uuid::new_v4()));
    let mut probe_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|error| {
            AppError::new(
                "output_directory_read_only",
                "The selected output folder is not writable.",
            )
            .with_detail(error.kind().to_string())
        })?;
    let result = probe_file
        .write_all(b"nuclear-downloader-write-probe")
        .and_then(|()| probe_file.sync_all());
    drop(probe_file);
    // Publication and stage cleanup also require delete access. Always try
    // to remove our own probe, including on a failed write or flush.
    result.and(std::fs::remove_file(&probe)).map_err(|error| {
        AppError::new(
            "output_directory_read_only",
            "The selected output folder must support writing and removing files.",
        )
        .with_detail(error.kind().to_string())
    })?;
    Ok(canonical.to_string_lossy().into_owned())
}

pub(super) fn validate_cookie_config(
    config: Option<&CookieConfig>,
) -> Result<Option<&str>, String> {
    let Some(config) = config else {
        return Ok(None);
    };
    validate_actionable_input("cookie mode", &config.mode)?;
    validate_actionable_input("cookie browser", &config.browser)?;
    if let Some(path) = config.cookie_file.as_deref() {
        validate_actionable_input("cookie file path", path)?;
    }
    if !config.enabled {
        return Ok(None);
    }
    match config.mode.as_str() {
        "browser" if COOKIE_BROWSERS.contains(&config.browser.as_str()) => Ok(None),
        "browser" => Err("Unsupported browser for cookie import.".into()),
        "file" => {
            let path = config.cookie_file.as_deref().unwrap_or_default().trim();
            if path.is_empty() {
                return Err("Cookie file mode requires a cookies.txt path.".into());
            }
            Ok(Some(path))
        }
        _ => Err("Unsupported cookie mode.".into()),
    }
}

pub(super) fn validate_actionable_input(name: &str, value: &str) -> Result<(), String> {
    if value.len() > MAX_ACTIONABLE_FIELD_BYTES {
        Err(format!("The {name} exceeds the 4 KiB input limit."))
    } else {
        Ok(())
    }
}

pub(crate) fn is_allowed_format(format: &str) -> bool {
    VIDEO_FORMATS.contains(&format) || AUDIO_FORMATS.contains(&format)
}

pub(crate) fn is_allowed_quality(quality: &str) -> bool {
    quality == "best" || height_limit(quality).is_some()
}

pub(super) fn height_limit(quality: &str) -> Option<u32> {
    let height = quality.strip_suffix('p')?;
    if !matches!(height.len(), 3 | 4)
        || height.starts_with('0')
        || !height.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    height.parse().ok()
}

#[cfg(windows)]
pub(super) fn is_x_or_twitter_url(raw: &str) -> bool {
    Url::parse(raw)
        .ok()
        .and_then(|url| url.host_str().map(|host| host.to_ascii_lowercase()))
        .map(|host| {
            host == "x.com"
                || host.ends_with(".x.com")
                || host == "twitter.com"
                || host.ends_with(".twitter.com")
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{validate_download_request, validate_fetch_request, MAX_ACTIONABLE_FIELD_BYTES};
    use crate::models::{CookieConfig, DownloadRequest, MediaSelection};

    fn download_request(format: &str, quality: &str) -> DownloadRequest {
        DownloadRequest {
            url: "https://example.com/video".into(),
            quality: quality.into(),
            format: format.into(),
            output_dir: "C:\\Users\\Mr.W\\Downloads".into(),
            cookie_config: None,
            filename_override: None,
            compat_config_path: None,
            selection: None,
            expected_media_id: None,
        }
    }
    #[tokio::test]
    async fn rejects_malformed_urls_and_invalid_output_formats() {
        for url in [
            "https://example.com/a\nhttps://example.org/b",
            "https://example.com/a HTTPS://example.org/b",
            "https://example.com/ahttp://example.org/b",
            "https://example.com/?v=cliphttps://example.org/b",
            "https://exa\tmple.com",
            "http:example.com/clip",
            "https://https://example.com/clip",
        ] {
            assert!(
                validate_fetch_request(url, None, None).await.is_err(),
                "{url}"
            );
        }
        for url in [
            "HTTPS://example.com/clip 2.mp4",
            "https://example.com/路径/https://example.org/clip",
            "https://example.com/?to=https://example.org/clip",
        ] {
            validate_fetch_request(url, None, None).await.unwrap();
        }
        let mut request = download_request("mp4", "best");
        request.url = "file:///C:/Users/test/video.mp4".into();
        assert!(validate_download_request(&request).await.is_err());
        assert!(validate_download_request(&download_request("avi", "best"))
            .await
            .is_err());
    }

    #[test]
    fn quality_is_best_or_a_selectable_ascii_height() {
        for good in ["best", "100p", "354p", "720p", "1080p", "9999p"] {
            assert!(super::is_allowed_quality(good));
        }
        for bad in [
            "000p",
            "099p",
            "0123p",
            "１２３p",
            "10p",
            "10000p",
            "720pp",
            "720P",
        ] {
            assert!(!super::is_allowed_quality(bad), "accepted {bad}");
        }
    }

    #[tokio::test]
    async fn rejects_invalid_media_selection() {
        let mut request = download_request("mp4", "best");
        request.selection = Some(MediaSelection {
            entry_id: "video-id".into(),
            extractor_key: "Twitter\n".into(),
            playlist_index: 1,
        });

        assert!(validate_download_request(&request).await.is_err());
    }

    #[tokio::test]
    async fn rejects_actionable_request_fields_over_four_kibibytes() {
        let oversized = "x".repeat(MAX_ACTIONABLE_FIELD_BYTES + 1);
        let mut request = download_request("mp4", "best");

        request.url = format!("https://example.com/{oversized}");
        assert!(validate_download_request(&request)
            .await
            .unwrap_err()
            .contains("URL exceeds the 4 KiB"));

        request.url = "https://example.com/video".to_string();
        request.output_dir.clone_from(&oversized);
        assert!(validate_download_request(&request)
            .await
            .unwrap_err()
            .contains("output folder exceeds the 4 KiB"));

        request.output_dir = "C:\\Downloads".to_string();
        request.filename_override = Some(oversized.clone());
        assert!(validate_download_request(&request)
            .await
            .unwrap_err()
            .contains("custom filename exceeds the 4 KiB"));

        request.filename_override = None;
        request.cookie_config = Some(CookieConfig {
            enabled: false,
            mode: oversized.clone(),
            browser: String::new(),
            cookie_file: None,
        });
        assert!(validate_download_request(&request)
            .await
            .unwrap_err()
            .contains("cookie mode exceeds the 4 KiB"));

        request.cookie_config = None;
        request.compat_config_path = Some(oversized.clone());
        assert!(validate_download_request(&request)
            .await
            .unwrap_err()
            .contains("compatibility config path exceeds the 4 KiB"));

        request.compat_config_path = None;
        request.expected_media_id = Some(oversized);
        assert!(validate_download_request(&request)
            .await
            .unwrap_err()
            .contains("expected media ID exceeds the 4 KiB"));
    }

    #[tokio::test]
    async fn rejects_empty_or_control_bearing_expected_media_id() {
        for id in ["", " media-id", "media\nid"] {
            let mut request = download_request("mp4", "best");
            request.expected_media_id = Some(id.into());
            assert!(
                validate_download_request(&request).await.is_err(),
                "accepted {id:?}"
            );
        }
    }

    #[tokio::test]
    async fn rejects_cookie_file_mode_without_path() {
        let cookie_config = CookieConfig {
            enabled: true,
            mode: "file".into(),
            browser: "firefox".into(),
            cookie_file: Some("   ".into()),
        };

        assert!(
            validate_fetch_request("https://example.com/video", Some(&cookie_config), None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn rejects_missing_cookie_file() {
        let path =
            std::env::temp_dir().join(format!("nuclear-access-{}.txt", uuid::Uuid::new_v4()));
        let padded = format!("  {}  ", path.display());
        let cookie_config = CookieConfig {
            enabled: true,
            mode: "file".into(),
            browser: "firefox".into(),
            cookie_file: Some(padded.clone()),
        };
        let url = "https://example.com/video";
        assert!(validate_fetch_request(url, Some(&cookie_config), None)
            .await
            .is_err());
        assert!(validate_fetch_request(url, None, Some(&padded))
            .await
            .is_err());
        std::fs::write(&path, b"test fixture").unwrap();
        assert!(
            validate_fetch_request(url, Some(&cookie_config), Some(&padded))
                .await
                .is_ok()
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap();
            let cookie = validate_fetch_request(url, Some(&cookie_config), None).await;
            let compat = validate_fetch_request(url, None, Some(&padded)).await;
            drop(exclusive);
            std::fs::remove_file(&path).unwrap();
            assert!(cookie.is_err() && compat.is_err(), "{cookie:?} {compat:?}");
        }
        #[cfg(not(windows))]
        std::fs::remove_file(path).unwrap();
    }
}
