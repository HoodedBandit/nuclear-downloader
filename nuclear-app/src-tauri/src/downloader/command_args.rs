use super::cookies::Cookies;
use super::naming::build_output_template;
use super::validation::{height_limit, is_x_or_twitter_url, AUDIO_FORMATS};
use crate::models::DownloadRequest;
use crate::runtime::YtdlpCommandConfig;
use std::path::Path;

pub(super) const FINAL_OUTPUT_RECORD_NAME: &str = ".nuclear-final-output-v1.jsonl";

pub(super) fn append_final_output_record_args(args: &mut Vec<String>, staging_dir: &Path) {
    let record_path = staging_dir
        .join(FINAL_OUTPUT_RECORD_NAME)
        .to_string_lossy()
        .replace('\\', "/")
        .replace('%', "%%");
    args.push("--print-to-file".to_string());
    args.push(
        r#"after_move:{"schema_version":1,"filepath":%(filepath)j,"id":%(id)j,"extractor_key":%(extractor_key)j}"#
            .to_string(),
    );
    args.push(record_path);
}

pub(super) fn append_ytdlp_runtime_args(
    args: &mut Vec<String>,
    runtime_config: &YtdlpCommandConfig,
    compat_config_path: Option<&str>,
) {
    args.push("--ignore-config".to_string());

    if let Some(path) = compat_config_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        args.push("--config-locations".to_string());
        args.push(path.to_string());
    }

    // Updates go through the app's verified runtime flow. Keep the
    // extractor's self-update advice out of unrelated failure messages.
    args.push("--no-update".into());
    if let Some(cache) = &runtime_config.cache_dir {
        args.extend(["--cache-dir".into(), cache.to_string_lossy().into_owned()]);
    }
    args.push("--no-plugin-dirs".to_string());
    if let Some(plugin_dir) = runtime_config.plugin_dir.as_ref() {
        args.push("--plugin-dirs".to_string());
        args.push(plugin_dir.to_string_lossy().to_string());
    }

    args.push("--no-js-runtimes".to_string());
    if let Some(deno_path) = runtime_config.deno_path.as_ref() {
        args.push("--js-runtimes".to_string());
        args.push(format!("deno:{}", deno_path.to_string_lossy()));
    }

    if let Some(ffmpeg_dir) = runtime_config.ffmpeg_dir.as_ref() {
        args.push("--ffmpeg-location".to_string());
        args.push(ffmpeg_dir.to_string_lossy().to_string());
    }
}

pub(super) fn append_twitter_syndication_args(args: &mut Vec<String>, url: &str, enabled: bool) {
    if enabled && is_x_or_twitter_url(url) {
        args.push("--extractor-args".to_string());
        args.push("twitter:api=syndication".to_string());
    }
}

fn format_selector_for_video(quality: &str) -> String {
    // bestvideo* compares video-only and combined streams. yt-dlp adds a
    // separate audio track only when the selected video needs one.
    match height_limit(quality) {
        None => "bestvideo*+bestaudio/best".into(),
        // Try known dimensions first. Direct links with unknown dimensions
        // still have to pass the staged ffprobe check before publication.
        Some(h) => format!(
            "bestvideo*[height<={h}]+bestaudio/best[height<={h}]/\
             bestvideo*[height<=?{h}]+bestaudio/best[height<=?{h}]"
        ),
    }
}

fn append_video_args(args: &mut Vec<String>, request: &DownloadRequest) {
    // Respect extractor and language preferences. Prefer a native container
    // and compatible codecs at equal height, without trading away resolution.
    let format = request.format.as_str();
    let order = match format {
        "mp4" => "lang,height,ext:mp4:m4a,vcodec:h264",
        "webm" => "lang,height,ext:webm:webm",
        _ => "lang,height",
    };
    args.extend([
        "-f".into(),
        format_selector_for_video(&request.quality),
        "--format-sort".into(),
        order.into(),
        "--merge-output-format".into(),
    ]);
    // Merge compatible pairs once into the requested container. Matroska
    // preserves incompatible pairs for the supervised conversion step.
    match format {
        "mp4" => args.push("mp4/mkv".into()),
        "webm" => args.push("webm/mkv".into()),
        _ => args.extend(["mkv".into(), "--remux-video".into(), "mkv".into()]),
    }
}

pub(super) fn build_download_args_with_runtime(
    request: &DownloadRequest,
    staging_dir: &Path,
    use_twitter_syndication: bool,
    runtime_config: &YtdlpCommandConfig,
    cookies: &Cookies<'_>,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    append_ytdlp_runtime_args(
        &mut args,
        runtime_config,
        request.compat_config_path.as_deref(),
    );

    if request.format == "opus" {
        // The Opus encoder needs a layout filter for some surround sources.
        // Decide between copy and encoding after probing the selected track.
        args.extend(["-f".into(), "bestaudio/best".into()]);
    } else if AUDIO_FORMATS.contains(&request.format.as_str()) {
        args.push("-x".to_string());
        args.push("--audio-format".to_string());
        args.push(request.format.clone());
        args.push("--audio-quality".to_string());
        args.push("0".to_string());
    } else {
        append_video_args(&mut args, request);
    }

    // Overlap one extra request on segmented streams. Keep the five job
    // limit, and let an explicit compatibility config control concurrency.
    if request
        .compat_config_path
        .as_deref()
        .is_none_or(|path| path.trim().is_empty())
    {
        args.extend(["--concurrent-fragments".into(), "2".into()]);
    }
    // A skipped VOD fragment leaves a gap even if the container duration
    // and exit status look correct. Preserve normal retries, then fail closed.
    args.push("--abort-on-unavailable-fragments".to_string());
    args.push("--newline".to_string());
    args.push("--progress".to_string());
    // Keep processor messages and actual downloads enabled while asking
    // for just the IDs and size hints of the selected streams.
    args.extend([
        "--no-quiet".into(),
        "--no-simulate".into(),
        "--print".into(),
        "before_dl:nd_formats=%(requested_formats.:.{format_id,filesize,filesize_approx})j".into(),
        "--progress-template".into(),
        "download:[download] %(progress._default_template)s\t%(info.format_id)j".into(),
    ]);
    args.push("--progress-delta".to_string());
    args.push("0.5".to_string());
    if let Some(selection) = request.selection.as_ref() {
        args.push("--yes-playlist".to_string());
        args.push("--playlist-items".to_string());
        args.push(selection.playlist_index.to_string());
        super::embedded::append_source_check(&mut args, selection);
    } else {
        args.push("--no-playlist".to_string());
    }
    append_twitter_syndication_args(&mut args, &request.url, use_twitter_syndication);
    args.push("-o".to_string());
    args.push(build_output_template(staging_dir));
    append_final_output_record_args(&mut args, staging_dir);

    cookies.append_to(&mut args);
    args.push(request.url.clone());
    args
}

#[cfg(test)]
fn build_download_args(request: &DownloadRequest, use_twitter_syndication: bool) -> Vec<String> {
    let runtime_config = YtdlpCommandConfig {
        ffmpeg_dir: None,
        deno_path: None,
        plugin_dir: None,
        cache_dir: None,
    };
    build_download_args_with_runtime(
        request,
        Path::new(&request.output_dir),
        use_twitter_syndication,
        &runtime_config,
        &Cookies::Disabled,
    )
}

#[cfg(test)]
mod tests {
    use super::{
        append_final_output_record_args, build_download_args, build_download_args_with_runtime,
        FINAL_OUTPUT_RECORD_NAME,
    };
    use crate::models::DownloadRequest;
    use crate::runtime::YtdlpCommandConfig;
    use std::path::{Path, PathBuf};

    fn arg_value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    }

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

    fn deterministic_runtime_config() -> YtdlpCommandConfig {
        YtdlpCommandConfig {
            ffmpeg_dir: Some(PathBuf::from("C:\\NuclearRuntime")),
            deno_path: Some(PathBuf::from("C:\\NuclearRuntime\\deno.exe")),
            plugin_dir: Some(PathBuf::from("C:\\NuclearRuntime\\plugins")),
            cache_dir: Some(PathBuf::from(r"C:\NuclearRuntime\cache path")),
        }
    }

    #[test]
    fn expected_media_id_does_not_change_flat_url_selection_arguments() {
        let mut request = download_request("mp4", "best");
        request.expected_media_id = Some("expected-id".into());

        let args = build_download_args(&request, false);

        assert!(args.contains(&"--no-playlist".into()));
        assert!(!args.contains(&"--playlist-items".into()));
        assert_eq!(arg_value_after(&args, "--concurrent-fragments"), Some("2"));
    }

    #[test]
    fn video_outputs_rank_resolution_before_container_and_keep_conversion_ownership() {
        for (format, order, merge, remux) in [
            (
                "mp4",
                "lang,height,ext:mp4:m4a,vcodec:h264",
                "mp4/mkv",
                None,
            ),
            ("mkv", "lang,height", "mkv", Some("mkv")),
            ("webm", "lang,height,ext:webm:webm", "webm/mkv", None),
        ] {
            for quality in ["best", "720p"] {
                let args = build_download_args(&download_request(format, quality), false);
                assert_eq!(arg_value_after(&args, "--format-sort"), Some(order));
                if quality == "best" {
                    assert_eq!(
                        arg_value_after(&args, "-f"),
                        Some("bestvideo*+bestaudio/best")
                    );
                }
                assert_eq!(arg_value_after(&args, "--merge-output-format"), Some(merge));
                assert_eq!(arg_value_after(&args, "--remux-video"), remux);
                assert!(arg_value_after(&args, "--recode-video").is_none());
            }
        }
    }

    #[test]
    fn download_args_include_deterministic_runtime_flags() {
        let mut request = download_request("mp4", "best");
        request.compat_config_path = Some(r"  C:\Users\Mr.W\yt-dlp-compat.conf  ".into());
        let cookies = super::Cookies::Browser("firefox");
        let runtime_config = deterministic_runtime_config();

        let stage = PathBuf::from(r"C:\Users\Mr.W\Downloads\stage 100%");
        let args =
            build_download_args_with_runtime(&request, &stage, false, &runtime_config, &cookies);
        assert_eq!(
            arg_value_after(&args, "-o"),
            Some("C:/Users/Mr.W/Downloads/stage 100%%/media.%(ext)s")
        );

        assert_eq!(
            arg_value_after(&args, "--cookies-from-browser"),
            Some("firefox")
        );
        assert!(arg_value_after(&args, "--cookies").is_none());
        assert!(args.iter().any(|arg| arg == "--ignore-config"));
        assert_eq!(
            arg_value_after(&args, "--config-locations"),
            Some("C:\\Users\\Mr.W\\yt-dlp-compat.conf")
        );
        assert!(args.iter().any(|arg| arg == "--no-plugin-dirs"));
        assert!(args.iter().any(|arg| arg == "--no-update"));
        assert_eq!(
            arg_value_after(&args, "--cache-dir"),
            Some(r"C:\NuclearRuntime\cache path")
        );
        let config = YtdlpCommandConfig::new(Path::new("ffmpeg.exe"), None);
        assert_eq!(config.cache_dir.is_some(), cfg!(feature = "local-preview"));
        if let Some(path) = config.cache_dir {
            assert!(
                path.ends_with(Path::new(crate::app_paths::TOOL_DATA_FOLDER).join("yt-dlp-cache"))
            );
        }
        assert!(!args.iter().any(|arg| arg == "--concurrent-fragments"));
        assert!(args
            .iter()
            .any(|arg| arg == "--abort-on-unavailable-fragments"));
        assert_eq!(
            arg_value_after(&args, "--plugin-dirs"),
            Some("C:\\NuclearRuntime\\plugins")
        );
        assert!(args.iter().any(|arg| arg == "--no-js-runtimes"));
        assert_eq!(
            arg_value_after(&args, "--js-runtimes"),
            Some("deno:C:\\NuclearRuntime\\deno.exe")
        );
        assert_eq!(
            arg_value_after(&args, "--ffmpeg-location"),
            Some("C:\\NuclearRuntime")
        );
        assert_eq!(
            arg_value_after(&args, "--print-to-file"),
            Some(
                r#"after_move:{"schema_version":1,"filepath":%(filepath)j,"id":%(id)j,"extractor_key":%(extractor_key)j}"#
            )
        );
        assert!(args.iter().any(|argument| {
            argument.ends_with("/.nuclear-final-output-v1.jsonl")
                && argument.starts_with("C:/Users/Mr.W/Downloads/stage 100%%/")
        }));
    }

    #[test]
    fn audio_outputs_select_a_track_without_a_video_merge() {
        for format in ["mp3", "flac", "wav", "aac", "opus"] {
            let request = download_request(format, "best");
            let args = build_download_args(&request, false);

            if format == "opus" {
                assert_eq!(arg_value_after(&args, "-f"), Some("bestaudio/best"));
                assert!(!args.iter().any(|arg| arg == "-x"));
            } else {
                assert!(args.iter().any(|arg| arg == "-x"));
                assert_eq!(arg_value_after(&args, "--audio-format"), Some(format));
                assert_eq!(arg_value_after(&args, "--audio-quality"), Some("0"));
            }
            assert!(arg_value_after(&args, "--format-sort").is_none());
            assert!(arg_value_after(&args, "--merge-output-format").is_none());
            assert!(arg_value_after(&args, "--recode-video").is_none());
            assert!(arg_value_after(&args, "--remux-video").is_none());
        }
    }

    #[test]
    fn capped_video_selectors_never_contain_an_uncapped_fallback() {
        for format in ["mp4", "mkv", "webm"] {
            let request = download_request(format, "720p");
            let args = build_download_args(&request, false);
            let selector = arg_value_after(&args, "-f").unwrap();

            assert_eq!(selector, "bestvideo*[height<=720]+bestaudio/best[height<=720]/bestvideo*[height<=?720]+bestaudio/best[height<=?720]");
        }
    }

    #[test]
    fn output_record_args_use_after_move_json_and_escape_percent_in_record_path() {
        let stage = PathBuf::from(r"C:\Downloads\100% Ready");
        let mut args = Vec::new();

        append_final_output_record_args(&mut args, &stage);

        assert_eq!(args[0], "--print-to-file");
        assert_eq!(
            args[1],
            r#"after_move:{"schema_version":1,"filepath":%(filepath)j,"id":%(id)j,"extractor_key":%(extractor_key)j}"#
        );
        assert_eq!(
            args[2],
            format!("C:/Downloads/100%% Ready/{FINAL_OUTPUT_RECORD_NAME}")
        );
    }

    #[test]
    fn selected_media_uses_exact_playlist_ordinal_and_machine_identity_record() {
        let mut request = download_request("mp4", "best");
        request.selection = Some(crate::models::MediaSelection {
            entry_id: "clip-id".into(),
            extractor_key: "Youtube".into(),
            playlist_index: 7,
        });

        let args = build_download_args(&request, false);

        assert!(args.iter().any(|arg| arg == "--yes-playlist"));
        assert_eq!(arg_value_after(&args, "--playlist-items"), Some("7"));
        assert!(!args.iter().any(|arg| arg == "--no-playlist"));
        assert_eq!(
            arg_value_after(&args, "--print-to-file"),
            Some(
                r#"after_move:{"schema_version":1,"filepath":%(filepath)j,"id":%(id)j,"extractor_key":%(extractor_key)j}"#
            )
        );
    }
}
