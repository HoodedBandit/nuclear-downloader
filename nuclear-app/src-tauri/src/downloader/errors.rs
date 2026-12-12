use super::validation::is_x_or_twitter_url;
use crate::app_error::AppError;
use crate::runtime;

mod classification;

#[derive(Debug, Clone)]
pub(super) struct DownloadErrorInfo {
    pub(super) code: String,
    pub(super) message: String,
    pub(super) detail: String,
}

fn is_twitter_api_auth_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("guest token")
        || lower.contains("bad guest token")
        || lower.contains("failed to query api")
        || (lower.contains("[twitter]") && lower.contains("unauthorized"))
}

pub(super) fn should_retry_with_twitter_syndication(url: &str, message: &str) -> bool {
    is_x_or_twitter_url(url)
        && (is_twitter_api_auth_error(message) || is_twitter_missing_video_error(message))
}

fn is_twitter_missing_video_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("no video")
        || lower.contains("does not contain a video")
        || lower.contains("no video could be found")
        || lower.contains("no media")
        || lower.contains("requested format is not available")
}

fn is_non_actionable_error_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty()
        || trimmed
            .to_ascii_lowercase()
            .contains("drm protected stream detected, decoding will likely fail")
}

fn build_error_message(stderr_output: &str, exit_code: Option<i32>) -> String {
    if stderr_output.is_empty() {
        return format!("yt-dlp exited with code {}", exit_code.unwrap_or(-1));
    }

    let lines = stderr_output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();

    let summary_lines = {
        let actionable_lines = lines
            .iter()
            .copied()
            .filter(|line| !is_non_actionable_error_line(line))
            .collect::<Vec<_>>();

        if actionable_lines.is_empty() {
            lines
        } else {
            actionable_lines
        }
    };

    summary_lines
        .into_iter()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

pub(super) fn simple_error(code: &str, message: impl Into<String>) -> DownloadErrorInfo {
    let message = message.into();
    DownloadErrorInfo {
        code: code.to_string(),
        message: message.clone(),
        detail: message,
    }
}

pub(super) fn classify_process_error(
    stderr_output: &str,
    exit_code: Option<i32>,
    format_hint: Option<&str>,
) -> DownloadErrorInfo {
    let summary = build_error_message(stderr_output, exit_code);
    let (code, message) = classification::classify(stderr_output, format_hint)
        .unwrap_or(("download_failed", &summary));

    let detail = format!(
        "{}\n\nRuntime: {}",
        if stderr_output.trim().is_empty() {
            summary.clone()
        } else {
            stderr_output.trim().to_string()
        },
        runtime::diagnostic_summary()
    );

    DownloadErrorInfo {
        code: code.to_string(),
        message: message.to_string(),
        detail,
    }
}

pub(super) fn error_for_fetch(stderr_output: &str, exit_code: Option<i32>) -> AppError {
    let error = classify_process_error(stderr_output, exit_code, None);
    AppError::new(error.code, error.message)
        .with_detail(error.detail)
        .retryable(true)
}

#[cfg(test)]
mod tests {
    use super::{
        build_error_message, classify_process_error, error_for_fetch, is_twitter_api_auth_error,
        is_twitter_missing_video_error, is_x_or_twitter_url, should_retry_with_twitter_syndication,
    };

    #[test]
    fn inspection_failure_retains_code_and_redacted_diagnostics() {
        let error = error_for_fetch(
            "ERROR: Failed to decrypt with DPAPI. See https://example.test/private\nCookie: private-session\nC:\\Users\\Private\\Cookies",
            Some(1));
        assert_eq!(error.code, "cookie_decryption_failed");
        let detail = error.detail.unwrap();
        assert!(detail.contains("DPAPI"));
        assert!(detail.contains("Runtime:"));
        assert!(!detail.contains("private-session"));
        assert!(!detail.contains("https://"));
        assert!(!detail.contains("C:\\Users"));
    }

    #[test]
    fn distinguishes_cookie_failures_and_server_denials() {
        for (stderr, code) in [
            (
                "ERROR: Failed to decrypt with DPAPI. See https://example.test/help",
                "cookie_decryption_failed",
            ),
            (
                "ERROR: Could not copy Chrome cookie database",
                "cookie_database_locked",
            ),
            (
                "ERROR: cookies are no longer valid; use --cookies-from-browser",
                "cookie_session_expired",
            ),
            (
                "ERROR: does not look like a Netscape format cookies file",
                "cookie_file_invalid",
            ),
            (
                "ERROR: could not find firefox cookies database",
                "cookie_profile_missing",
            ),
            (
                "ERROR: unable to download video data: HTTP Error 403: Forbidden",
                "http_forbidden",
            ),
            (
                "ERROR: HTTP Error 429: Too Many Requests",
                "http_rate_limited",
            ),
            (
                "ERROR: [youtube] Sign in to confirm your age",
                "login_required",
            ),
        ] {
            let error = classify_process_error(stderr, Some(1), None);
            assert_eq!(error.code, code, "{stderr}");
        }
    }

    #[test]
    fn a_warning_about_tokens_does_not_hide_the_actual_http_failure() {
        let error = classify_process_error(
            "WARNING: Some formats are missing a PO Token\nERROR: unable to download video data: HTTP Error 403: Forbidden",
            Some(1), None,
        );
        assert_eq!(error.code, "http_forbidden");
        assert!(error.detail.contains("PO Token"));
    }

    #[test]
    fn classifies_youtube_runtime_and_format_errors() {
        let js = classify_process_error(
            "WARNING: [youtube] No supported JavaScript runtime could be found",
            Some(1),
            Some("mp4"),
        );
        assert_eq!(js.code, "youtube_missing_js_runtime");

        let bot = classify_process_error(
            "ERROR: [youtube] Sign in to confirm you're not a bot",
            Some(1),
            Some("mp4"),
        );
        assert_eq!(bot.code, "youtube_bot_verification");

        let format = classify_process_error(
            "ERROR: requested format is not available",
            Some(1),
            Some("mp4"),
        );
        assert_eq!(format.code, "format_unavailable");
        assert!(format.message.contains("MP4"));
    }

    #[test]
    fn build_error_message_skips_drm_warning_when_real_error_exists() {
        let stderr = "\
    [hls @ 000001] DRM protected stream detected, decoding will likely fail!\n\
    ERROR: unable to open segment 3\n\
    ffmpeg exited with code 1";

        assert_eq!(
            build_error_message(stderr, Some(1)),
            "ERROR: unable to open segment 3 | ffmpeg exited with code 1"
        );
    }

    #[test]
    fn build_error_message_keeps_drm_warning_when_it_is_all_we_have() {
        let stderr = "[hls @ 000001] DRM protected stream detected, decoding will likely fail!";

        assert_eq!(
            build_error_message(stderr, Some(1)),
            "[hls @ 000001] DRM protected stream detected, decoding will likely fail!"
        );
    }

    #[test]
    fn identifies_x_and_twitter_hosts() {
        assert!(is_x_or_twitter_url("https://x.com/user/status/1"));
        assert!(is_x_or_twitter_url("https://twitter.com/user/status/1"));
        assert!(is_x_or_twitter_url(
            "https://mobile.twitter.com/user/status/1"
        ));
        assert!(!is_x_or_twitter_url("https://example.com/video"));
    }

    #[test]
    fn detects_twitter_guest_auth_failures() {
        assert!(is_twitter_api_auth_error(
            "ERROR: [twitter] 12345: Failed to query API: Bad guest token"
        ));
        assert!(should_retry_with_twitter_syndication(
            "https://x.com/user/status/1",
            "ERROR: [twitter] 12345: Failed to query API: Bad guest token"
        ));
        assert!(!should_retry_with_twitter_syndication(
            "https://example.com/video",
            "ERROR: [twitter] 12345: Failed to query API: Bad guest token"
        ));
    }

    #[test]
    fn retries_x_missing_video_errors_with_syndication() {
        assert!(is_twitter_missing_video_error(
            "ERROR: [twitter] 12345: No video could be found in this post"
        ));
        assert!(should_retry_with_twitter_syndication(
            "https://x.com/user/status/1",
            "ERROR: [twitter] 12345: No video could be found in this post"
        ));
        assert!(should_retry_with_twitter_syndication(
            "https://x.com/user/status/1",
            "ERROR: requested format is not available"
        ));
        assert!(!should_retry_with_twitter_syndication(
            "https://example.com/video",
            "ERROR: requested format is not available"
        ));
    }
}
