use crate::downloader::validation::{AUDIO_FORMATS, VIDEO_FORMATS};

type Failure = (&'static str, &'static str);

// An extractor can emit warnings for optional features before a fatal
// error. Use the same evidence for deciding whether to retry and for display.
pub(super) fn cause_text(stderr: &str) -> String {
    let mut cause = String::new();
    let mut continuation = false;
    for line in stderr.lines().map(str::trim) {
        let error = line
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("error:"));
        // yt-dlp can put the final HTTP error on a new line after an
        // otherwise empty ERROR marker when fragment retries run out.
        if error || (continuation && line.starts_with("[download]")) {
            if !cause.is_empty() {
                cause.push('\n');
            }
            cause.push_str(line);
        }
        continuation = error && line.len() == 6;
    }
    if cause.is_empty() {
        cause.push_str(stderr);
    }
    cause.make_ascii_lowercase();
    cause
}

fn contains_word(cause: &str, word: &str) -> bool {
    cause
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .any(|part| part == word)
}

pub(super) fn rate_limited(cause: &str) -> bool {
    cause.contains("http error 429") || cause.contains("429: too many requests")
}

pub(super) fn classify(stderr: &str, format: Option<&str>) -> Option<Failure> {
    let cause = &cause_text(stderr);
    cookie_failure(cause)
        .or_else(|| access_failure(cause))
        .or_else(|| storage_failure(cause))
        .or_else(|| media_failure(cause, format))
}

fn cookie_failure(cause: &str) -> Option<Failure> {
    if cause.contains("failed to decrypt")
        || cause.contains("dpapi")
        || cause.contains("app-bound encryption")
        || (cause.contains("decrypt") && cause.contains("cookie"))
    {
        Some(("cookie_decryption_failed",
            "Windows could not decrypt cookies from the selected browser. Use your signed-in Firefox browser or a Netscape-format cookies.txt file in Settings, then retry."))
    } else if cause.contains("cookie")
        && (cause.contains("expired") || cause.contains("no longer valid"))
        || cause.contains("session expired")
    {
        Some(("cookie_session_expired",
            "Your login cookies were rejected. Sign in again in the selected browser or select a fresh cookies.txt file in Settings, then retry."))
    } else if cause.contains("netscape") && cause.contains("cookie") {
        Some(("cookie_file_invalid",
            "The selected file is not a Netscape-format cookies.txt file. Choose a compatible cookie export in Settings, then retry."))
    } else if (cause.contains("could not find") || cause.contains("not found"))
        && (cause.contains("cookie") || cause.contains("browser profile"))
    {
        Some(("cookie_profile_missing",
            "The selected browser's cookie profile could not be found. Choose the browser where you are signed in, or select a cookies.txt file in Settings."))
    } else if cause.contains("cookie")
        && (cause.contains("could not copy") || contains_word(cause, "locked"))
        || cause.contains("database is locked")
    {
        Some(("cookie_database_locked",
            "The selected browser cookie database is locked. Close that browser completely and retry, or select a cookies.txt file in Settings."))
    } else {
        None
    }
}

fn access_failure(cause: &str) -> Option<Failure> {
    if rate_limited(cause) {
        Some(("http_rate_limited",
            "The site is limiting requests from this connection. Wait before retrying; repeated attempts may extend the limit."))
    } else if cause.contains("http error 403") || cause.contains("403: forbidden") {
        Some(("http_forbidden",
            "The site refused access to the media (HTTP 403). Check for download-tool updates in Settings, then retry. If it continues, check that the video plays on the same connection; cookies alone may not resolve this."))
    } else if cause.contains("login required")
        || cause.contains("authentication required")
        || cause.contains("private video")
        || cause.contains("members-only")
        || cause.contains("age-restricted")
        || cause.contains("sign in to confirm your age")
    {
        Some(("login_required",
            "This video requires an account that can access it. Select the signed-in browser or a cookies.txt file in Settings, then retry."))
    } else if cause.contains("po token")
        || cause.contains("potoken")
        || cause.contains("proof of origin")
        || cause.contains("not a bot")
        || cause.contains("bot verification")
    {
        Some(("youtube_bot_verification",
            "YouTube requires additional verification on this connection. Check for download-tool updates in Settings. If this continues, the current request cannot be completed."))
    } else {
        None
    }
}

pub(super) fn storage_failure(cause: &str) -> Option<Failure> {
    if cause.contains("no space left on device")
        || cause.contains("[errno 28]")
        || cause.contains("[winerror 112]")
        || cause.contains("not enough space on the disk")
        || cause.contains("disk quota exceeded")
    {
        Some((
            "output_directory_full",
            "The drive ran out of space. Free some space or choose another output folder and retry.",
        ))
    } else if cause.contains(": file too large")
        || cause.contains("[errno 27]")
        || cause.contains("[winerror 223]")
    {
        Some((
            "output_file_too_large",
            "This drive cannot store a file this large. Choose another drive or a lower quality.",
        ))
    } else if (cause.contains("error opening output")
        || cause.contains("error writing")
        || cause.contains("unable to open for writing")
        || cause.contains("unable to rename file"))
        && (cause.contains("permission denied")
            || cause.contains("access is denied")
            || cause.contains("[winerror 32]")
            || cause.contains("read-only file system"))
    {
        Some((
            "output_directory_read_only",
            "The output file could not be written. Close apps using it or choose another folder and retry.",
        ))
    } else {
        None
    }
}

fn media_failure(cause: &str, format: Option<&str>) -> Option<Failure> {
    if cause.contains("fragment ") && cause.contains("not found, unable to continue") {
        Some((
            "fragment_unavailable",
            "Part of this media was unavailable after retries. No incomplete file was saved. Try again later.",
        ))
    } else if cause.contains("no supported javascript runtime")
        || cause.contains("js runtime")
        || contains_word(cause, "ejs")
    {
        Some(("youtube_missing_js_runtime",
            "YouTube extraction needs the bundled JavaScript runtime. Update the download tools in Settings and retry."))
    } else if cause.contains("requested format is not available")
        || cause.contains("no video formats found")
        || cause.contains("no compatible formats")
    {
        Some((
            "format_unavailable",
            match format {
                Some(f) if VIDEO_FORMATS.contains(&f) => {
                    "No matching video stream was available. If you set a quality limit, try Best. For an audio-only source, choose an audio format."
                }
                Some(f) if AUDIO_FORMATS.contains(&f) => {
                    "No usable audio stream was available. Check that the source has sound and try again."
                }
                _ => "No media streams were available. Check the link and try again.",
            },
        ))
    } else if cause.contains("not available in your country")
        || cause.contains("geo-restricted")
        || cause.contains("not available in your region")
    {
        Some((
            "region_unavailable",
            "This video is not available from the current region or network.",
        ))
    } else if cause.contains("video unavailable")
        || cause.contains("this video is unavailable")
        || cause.contains("has been removed")
        || cause.contains("unsupported url")
    {
        Some((
            "unavailable",
            "This URL is unavailable or unsupported by the download tools.",
        ))
    } else if cause.contains("ffmpeg")
        || cause.contains("ffprobe")
        || cause.contains("post-process")
        || cause.contains("postprocess")
    {
        Some(("postprocess_failed", "The media downloaded but post-processing failed. Update the download tools in Settings and retry."))
    } else {
        None
    }
}
