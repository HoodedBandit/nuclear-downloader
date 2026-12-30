//! Check the actual media before publication. HTTP status, the extension and
//! a successful extractor exit do not establish a usable stream.
use super::errors::{simple_error, DownloadErrorInfo};
use super::process::{
    wait_with_bounded_output, DownloadJob, ProcessSpawnError, MAX_PROCESS_LINE_BYTES,
    MAX_STDERR_BYTES,
};
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

#[derive(Deserialize)]
pub(super) struct Probe {
    pub streams: Vec<Stream>,
    pub format: Format,
}

#[derive(Deserialize)]
pub(super) struct Format {
    format_name: String,
    pub duration: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Stream {
    pub codec_type: String,
    pub codec_name: Option<String>,
    height: Option<u32>,
    nb_read_packets: Option<String>,
    #[serde(default)]
    disposition: Disposition,
}

#[derive(Default, Deserialize)]
struct Disposition {
    #[serde(default)]
    attached_pic: u8,
}

impl Stream {
    fn unconfirmed_mp3(&self) -> bool {
        self.codec_type == "audio"
            && self.codec_name.as_deref() == Some("mp3")
            && self.sampled_packets() == 0
    }

    // ffprobe omits nb_read_packets for streams without sampled data.
    fn sampled_packets(&self) -> u32 {
        self.nb_read_packets
            .as_deref()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    pub(super) fn is_video(&self) -> bool {
        self.codec_type == "video" && self.disposition.attached_pic == 0
    }
}

impl Probe {
    pub(super) async fn read(
        input: &Path,
        format: &str,
        limit: Option<u32>,
        job: &DownloadJob,
    ) -> Result<Self, DownloadErrorInfo> {
        let mut probe = Self::sample(input, job, false).await?;
        probe.check_transfer(format, limit)?;
        // The MP4 header can identify MPEG audio as MP3 until FFprobe
        // reads a packet. A leading video sample can hide MP2 even on
        // short clips. Only ambiguous inputs need another probe.
        if format == "mp4"
            && probe.has_container("mp4")
            && probe.streams.iter().any(Stream::unconfirmed_mp3)
        {
            probe.resolve_mpeg_audio(Self::sample(input, job, true).await?);
        }
        Ok(probe)
    }

    fn resolve_mpeg_audio(&mut self, sample: Self) {
        // Both passes use demuxer order. If a second language track still
        // lacks a packet, prefer AAC over copying an unconfirmed codec.
        let mut tracks = sample.streams.into_iter();
        for stream in self.streams.iter_mut().filter(|s| s.codec_type == "audio") {
            let track = tracks.next();
            if stream.unconfirmed_mp3() {
                if let Some(track) =
                    track.filter(|s| s.codec_type == "audio" && s.sampled_packets() > 0)
                {
                    *stream = track;
                } else {
                    stream.codec_name = None;
                }
            }
        }
    }

    async fn sample(
        input: &Path,
        job: &DownloadJob,
        audio_only: bool,
    ) -> Result<Self, DownloadErrorInfo> {
        let output = read_streams(input, job, audio_only)
            .await
            .map_err(|error| simple_error("postprocess_failed", error))?;
        if !output.status.success() {
            return Err(DownloadErrorInfo {
                code: "invalid_media".into(),
                message:
                    "The downloaded file could not be read as media. Check the source and retry."
                        .into(),
                detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Self::parse(&output.stdout)
    }

    pub(super) fn parse(data: &[u8]) -> Result<Self, DownloadErrorInfo> {
        serde_json::from_slice(data)
            .map_err(|_| simple_error("postprocess_failed", "Invalid ffprobe stream metadata."))
    }

    pub(super) fn has_container(&self, name: &str) -> bool {
        self.format
            .format_name
            .split(',')
            .any(|alias| alias == name)
    }

    // An ID3 tag can precede the first ADTS frame. The demuxer can
    // distinguish these cases even when both staged files end in .m4a.
    pub(super) fn aac_extension(&self) -> &'static str {
        if self.has_container("aac") {
            "aac"
        } else {
            "m4a"
        }
    }

    fn check_transfer(&self, format: &str, limit: Option<u32>) -> Result<(), DownloadErrorInfo> {
        // MP4, WebM and Opus may be intermediates. The conversion planner
        // checks their containers before allowing direct publication.
        let matches = match format {
            "webm" | "mp4" | "opus" => true,
            "mkv" => self.has_container("matroska"),
            "aac" => self.has_container("aac") || self.has_container("m4a"),
            _ => self.has_container(format),
        };
        if !matches {
            return Err(simple_error(
                "invalid_media",
                format!("The downloaded file is not in the requested {format} format. Check the source and retry."),
            ));
        }
        // WAV and FLAC can report a valid codec from an empty file header.
        // The bounded sample is shared across streams, so do not require a
        // packet on each track of an interleaved file.
        if !self
            .streams
            .iter()
            .any(|stream| stream.sampled_packets() > 0)
        {
            return Err(simple_error(
                "invalid_media",
                "The downloaded file contains no readable media. Check the source and retry.",
            ));
        }
        if super::validation::VIDEO_FORMATS.contains(&format) {
            return self.check_video(limit);
        }
        let has_audio = self
            .streams
            .iter()
            .filter(|stream| stream.codec_type == "audio")
            .filter_map(|stream| stream.codec_name.as_deref())
            .any(|codec| match format {
                "opus" => !matches!(codec, "" | "unknown"),
                "wav" => codec.starts_with("pcm_"),
                _ => codec == format,
            });
        if !has_audio || (format != "opus" && self.streams.iter().any(Stream::is_video)) {
            return Err(simple_error(
                "invalid_media",
                "The requested audio track could not be verified. Try another audio format.",
            ));
        }
        Ok(())
    }

    fn check_video(&self, limit: Option<u32>) -> Result<(), DownloadErrorInfo> {
        let mut videos = self
            .streams
            .iter()
            .filter(|stream| stream.is_video())
            .peekable();
        if videos.peek().is_none() {
            return Err(simple_error(
                "format_unavailable",
                "This file contains no video. Choose an audio format and retry.",
            ));
        }
        // An image demuxer reports a static poster as a usable video track.
        // Only accept a sequence if the two-packet sample contains both.
        // Never apply this to normal video, where audio can arrive first.
        let demuxer = self.format.format_name.as_str();
        let image_source = demuxer.ends_with("_pipe")
            || matches!(demuxer, "image2" | "image2pipe" | "gif" | "apng");
        for stream in videos {
            if image_source && stream.sampled_packets() < 2 {
                return Err(simple_error(
                    "invalid_media",
                    "The source returned an image without a playable video. Check the link and retry.",
                ));
            }
            if matches!(stream.codec_name.as_deref(), None | Some("" | "unknown")) {
                return Err(simple_error(
                    "invalid_media",
                    "The video stream could not be identified. Check the source and retry.",
                ));
            }
            let Some(limit) = limit else {
                continue;
            };
            let Some(height) = stream.height.filter(|&height| height > 0) else {
                return Err(simple_error(
                    "format_unavailable",
                    "Could not verify the video height. Choose Best to remove the limit.",
                ));
            };
            if height > limit {
                return Err(simple_error(
                    "format_unavailable",
                    format!("The video is {height}p, above your {limit}p limit. Choose a higher limit or Best and retry."),
                ));
            }
        }
        Ok(())
    }
}

async fn read_streams(
    input: &Path,
    job: &DownloadJob,
    audio_only: bool,
) -> Result<std::process::Output, String> {
    if job.is_cancelled() {
        return Err("Media verification was cancelled.".into());
    }

    let ffprobe = job.required_runtime_tool("ffprobe")?;
    let mut cmd = Command::new(ffprobe);
    cmd.kill_on_drop(true);
    if audio_only {
        cmd.args(["-select_streams", "a"]);
    }
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-read_intervals",
        "%+#2",
        "-count_packets",
        "-show_entries",
        "format=duration,format_name:stream=codec_type,codec_name,height,nb_read_packets:stream_disposition=attached_pic",
        "-of",
        "json",
    ]);
    cmd.arg(input);

    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = job
        .spawn(&mut cmd, "ffprobe", false)
        .await
        .map_err(ProcessSpawnError::into_message)?;

    wait_with_bounded_output(
        child,
        job,
        MAX_PROCESS_LINE_BYTES,
        MAX_STDERR_BYTES,
        Duration::from_secs(30),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::Probe;
    use serde_json::json;

    #[test]
    fn enforce_height_on_video_tracks_but_ignore_cover_art() {
        let mut input = json!({
            "format":{"format_name":"mov,mp4"},
            "streams":[{"codec_type":"video","height":1400,"disposition":{"attached_pic":1}},
                       {"codec_type":"audio","nb_read_packets":"2"},{"codec_type":"video","codec_name":"h264","height":720}]
        });
        let check = |data: &serde_json::Value| {
            Probe::parse(&serde_json::to_vec(data).unwrap())
                .unwrap()
                .check_transfer("mp4", Some(720))
        };
        check(&input).unwrap();
        for height in [json!(721), json!(0), json!(null)] {
            input["streams"][2]["height"] = height;
            assert_eq!(check(&input).unwrap_err().code, "format_unavailable");
        }
        input["streams"].as_array_mut().unwrap().pop();
        assert!(check(&input).is_err());
    }

    #[test]
    fn distinguish_delayed_mp2_from_mp3_without_reordering_languages() {
        let parse = |streams| {
            let data = json!({"format":{"format_name":"mov,mp4"}, "streams":streams});
            Probe::parse(&serde_json::to_vec(&data).unwrap()).unwrap()
        };
        let mut probe = parse(json!([
            {"codec_type":"audio","codec_name":"aac"},
            {"codec_type":"video","codec_name":"h264","nb_read_packets":"2"},
            {"codec_type":"audio","codec_name":"mp3"},
            {"codec_type":"audio","codec_name":"mp3"},
            {"codec_type":"audio","codec_name":"mp3"}
        ]));
        assert!(probe.streams[2].unconfirmed_mp3());
        probe.resolve_mpeg_audio(parse(json!([
            {"codec_type":"audio","codec_name":"aac"},
            {"codec_type":"audio","codec_name":"mp2","nb_read_packets":"1"},
            {"codec_type":"audio","codec_name":"mp3","nb_read_packets":"1"},
            {"codec_type":"audio","codec_name":"mp3"}
        ])));
        assert_eq!(probe.streams[0].codec_name.as_deref(), Some("aac"));
        assert_eq!(probe.streams[2].codec_name.as_deref(), Some("mp2"));
        assert_eq!(probe.streams[3].codec_name.as_deref(), Some("mp3"));
        assert!(probe.streams[4].codec_name.is_none());
        assert!(!probe.streams.iter().any(super::Stream::unconfirmed_mp3));
    }

    #[test]
    fn header_only_audio_cannot_be_published() {
        for (format, codec) in [("wav", "pcm_s16le"), ("flac", "flac")] {
            let mut data = json!({
                "format":{"format_name":format},
                "streams":[{"codec_type":"audio","codec_name":codec}]
            });
            let check = |data: &serde_json::Value| {
                Probe::parse(&serde_json::to_vec(data).unwrap())
                    .unwrap()
                    .check_transfer(format, None)
            };
            assert_eq!(check(&data).unwrap_err().code, "invalid_media");
            data["streams"][0]["nb_read_packets"] = json!("1");
            check(&data).unwrap();
        }
    }

    #[test]
    fn best_still_requires_the_requested_media_and_container() {
        let file = json!({
            "format":{"format_name":"matroska,webm"},
            "streams":[{"codec_type":"video","codec_name":"vp9","height":1080,"nb_read_packets":"2"}]
        });
        let probe = Probe::parse(&serde_json::to_vec(&file).unwrap()).unwrap();
        probe.check_transfer("mp4", None).unwrap();
        probe.check_transfer("mkv", None).unwrap();
        assert!(probe.check_transfer("flac", None).is_err());
        assert!(probe.check_transfer("opus", None).is_err());
        probe.check_transfer("webm", None).unwrap();

        let mut image = json!({
            "format":{"format_name":"jpeg_pipe"},
            "streams":[{"codec_type":"video","codec_name":"mjpeg","height":180,"nb_read_packets":"1"}]
        });
        let verify = |image: &serde_json::Value| {
            Probe::parse(&serde_json::to_vec(image).unwrap())
                .unwrap()
                .check_transfer("mp4", None)
        };
        assert_eq!(verify(&image).unwrap_err().code, "invalid_media");
        image["streams"][0]["nb_read_packets"] = json!("2");
        verify(&image).unwrap();

        let audio = json!({
            "format":{"format_name":"mov,mp4,m4a"},
            "streams":[{"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}},
                {"codec_type":"audio","codec_name":"aac","nb_read_packets":"1"}]
        });
        let probe = Probe::parse(&serde_json::to_vec(&audio).unwrap()).unwrap();
        probe.check_transfer("aac", Some(720)).unwrap();
        probe.check_transfer("opus", None).unwrap();
        assert_eq!(probe.aac_extension(), "m4a");
        let mut tagged = audio.clone();
        tagged["format"]["format_name"] = json!("aac");
        let raw = Probe::parse(&serde_json::to_vec(&tagged).unwrap()).unwrap();
        raw.check_transfer("aac", None).unwrap();
        assert_eq!(raw.aac_extension(), "aac");
        assert!(probe.check_transfer("mp4", None).is_err());
        assert!(probe.check_transfer("mp3", None).is_err());
    }
}
