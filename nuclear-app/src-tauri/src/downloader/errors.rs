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

// The extractor and Python cookie parser both echo rejected rows. Remove
// the row before it can influence retries, classification or diagnostics.
fn redact_cookie_rows(value: &str) -> std::borrow::Cow<'_, str> {
    static ROW: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(skipping cookie file entry|invalid netscape format cookies file)\b[^\r\n]*",
        )
        .expect("valid cookie row pattern")
    });
    ROW.replace_all(value, "$1 [redacted]")
}

pub(super) fn should_retry_with_twitter_syndication(url: &str, message: &str) -> bool {
    if !is_x_or_twitter_url(url) {
        return false;
    }
    let cause = classification::cause_text(&redact_cookie_rows(message));
    if classification::rate_limited(&cause) {
        return false;
    }
    cause.contains("guest token")
        || cause.contains("failed to query api")
        || (cause.contains("[twitter]") && cause.contains("unauthorized"))
        || cause.contains("no video")
        || cause.contains("does not contain a video")
        || cause.contains("no media")
        || cause.contains("requested format is not available")
}

fn build_error_message(stderr_output: &str, exit_code: Option<i32>) -> String {
    let lines = stderr_output
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let mut summary: Vec<_> = lines
        .clone()
        .filter(|line| {
            !line
                .to_ascii_lowercase()
                .contains("drm protected stream detected, decoding will likely fail")
        })
        .take(3)
        .collect();
    if summary.is_empty() {
        summary.extend(lines.take(3));
    }
    if summary.is_empty() {
        return format!("yt-dlp exited with code {}", exit_code.unwrap_or(-1));
    }
    summary.reverse();
    summary.join(" | ")
}

pub(super) fn simple_error(code: &str, message: impl Into<String>) -> DownloadErrorInfo {
    let message = message.into();
    DownloadErrorInfo {
        code: code.to_string(),
        message: message.clone(),
        detail: message,
    }
}

pub(super) fn conversion_write_failed(stderr: &str) -> bool {
    classification::storage_failure(&classification::cause_text(stderr)).is_some()
}

pub(super) fn classify_process_error(
    stderr_output: &str,
    exit_code: Option<i32>,
    format_hint: Option<&str>,
) -> DownloadErrorInfo {
    let cleaned = redact_cookie_rows(stderr_output);
    let stderr_output = cleaned.as_ref();
    let (code, message) = match classification::classify(stderr_output, format_hint) {
        Some((code, message)) => (code, message.to_owned()),
        None => (
            "download_failed",
            build_error_message(stderr_output, exit_code),
        ),
    };
    let evidence = match stderr_output.trim() {
        "" => &message,
        text => text,
    };
    let detail = format!("{evidence}\n\nRuntime: {}", runtime::diagnostic_summary());
    DownloadErrorInfo {
        code: code.to_owned(),
        message,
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
        build_error_message, classify_process_error, error_for_fetch, is_x_or_twitter_url,
        should_retry_with_twitter_syndication,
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

        assert!(!should_retry_with_twitter_syndication(
            "https://x.com/sample/status/1",
            "WARNING: skipping cookie file entry due to invalid length 1: 'no video'"
        ));

        // The extractor quotes rejected Netscape rows, even in a warning
        // unrelated to the site's eventual HTTP error.
        for (stderr, code) in [
            ("WARNING: skipping cookie file entry due to invalid length 1: 'private-row'\nERROR: HTTP Error 403: Forbidden", "http_forbidden"),
            (r"ERROR: invalid Netscape format cookies file 'profile.txt': '.invalid\tFALSE\t/\tFALSE\t0\tid\tprivate-row'", "cookie_file_invalid"),
        ] {
            let failure = error_for_fetch(stderr, Some(1));
            assert_eq!(failure.code, code);
            assert!(!failure.summary.contains("private-row"));
            assert!(!failure.detail.unwrap().contains("private-row"));
        }
    }

    #[test]
    fn distinguishes_cookie_failures_and_server_denials() {
        for (stderr, code) in [
            (
                "ERROR: HTTP Error 403: blocked by site, check your cookies",
                "http_forbidden",
            ),
            (
                "ERROR: [generic] 6ejsf1: Requested format is not available",
                "format_unavailable",
            ),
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

        for (http, code) in [(404, "fragment_unavailable"), (429, "http_rate_limited")] {
            let stderr = format!("WARNING: Optional PO token\nERROR: \n[download] Got error: HTTP Error {http}. Giving up after 10 retries\nERROR: fragment 2 not found, unable to continue");
            let error = classify_process_error(&stderr, Some(1), Some("mp4"));
            assert_eq!(error.code, code);
        }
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

        let unavailable = "ERROR: requested format is not available";
        for format in crate::downloader::validation::VIDEO_FORMATS {
            let error = classify_process_error(unavailable, Some(1), Some(format));
            assert_eq!(error.code, "format_unavailable");
            assert!(error.message.contains("Best"));
            assert!(!error.message.contains("MKV"));
        }
        let audio = classify_process_error(unavailable, Some(1), Some("mp3"));
        assert!(audio.message.contains("audio"));
        assert!(!audio.message.contains("Best"));
        let inspect = error_for_fetch(unavailable, Some(1));
        assert_eq!(inspect.code, "format_unavailable");
        assert!(!inspect.summary.contains("Best"));
    }

    #[test]
    fn local_write_errors_do_not_need_a_second_encode() {
        for (stderr, code) in [
            ("Error opening output files: Permission denied", "output_directory_read_only"),
            ("[out#0/webm] Error writing trailer: No space left on device", "output_directory_full"),
            ("ERROR: unable to download video data: [WinError 112] There is not enough space on the disk", "output_directory_full"),
            ("[out#0/webm] Error writing trailer: File too large", "output_file_too_large"),
        ] {
            assert!(super::conversion_write_failed(stderr));
            assert_eq!(classify_process_error(stderr, Some(1), Some("webm")).code, code);
        }
        assert!(!super::conversion_write_failed(
            "Could not write header: Invalid argument"
        ));
        assert!(!super::conversion_write_failed(
            "ERROR: Unable to load cookies: Permission denied"
        ));
    }

    #[test]
    fn build_error_message_skips_drm_warning_when_real_error_exists() {
        assert_eq!(
            build_error_message(" \n \t\r\n", Some(7)),
            "yt-dlp exited with code 7"
        );
        assert_eq!(
            build_error_message("first\nsecond\nthird\nfourth", None),
            "second | third | fourth"
        );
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
        assert!(!should_retry_with_twitter_syndication(
            "https://x.com/user/status/1",
            "WARNING: No video in one response\nERROR: HTTP Error 429: Too many requests"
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
