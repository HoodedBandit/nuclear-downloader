type Failure = (&'static str, &'static str);

pub(super) fn classify(stderr: &str, format: Option<&str>) -> Option<Failure> {
    let lower = stderr.to_ascii_lowercase();
    let errors = lower
        .lines()
        .filter(|line| line.trim_start().starts_with("error:"))
        .collect::<Vec<_>>()
        .join("\n");
    let cause = if errors.is_empty() {
        lower.as_str()
    } else {
        errors.as_str()
    };
    cookie_failure(cause)
        .or_else(|| access_failure(cause))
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
        && (cause.contains("could not copy") || cause.contains("locked"))
        || cause.contains("database is locked")
    {
        Some(("cookie_database_locked",
            "The selected browser cookie database is locked. Close that browser completely and retry, or select a cookies.txt file in Settings."))
    } else {
        None
    }
}

fn access_failure(cause: &str) -> Option<Failure> {
    if cause.contains("http error 429") || cause.contains("429: too many requests") {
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

fn media_failure(cause: &str, format: Option<&str>) -> Option<Failure> {
    if cause.contains("no supported javascript runtime")
        || cause.contains("js runtime")
        || cause.contains("ejs")
    {
        Some(("youtube_missing_js_runtime",
            "YouTube extraction needs the bundled JavaScript runtime. Update the download tools in Settings and retry."))
    } else if cause.contains("requested format is not available")
        || cause.contains("no video formats found")
        || cause.contains("no compatible formats")
    {
        Some((
            "format_unavailable",
            if format == Some("mp4") {
                "No compatible MP4 stream is available for this video. Choose MKV for best quality or WebM conversion and retry."
            } else {
                "The requested format is not available for this video. Choose another format or quality and retry."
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
