use super::probe::Probe;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Target {
    Mp4,
    Webm,
    Opus,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Plan {
    Publish,
    Remux,
    EncodeAudio,
    EncodeVideo,
    EncodeBoth,
    MixedAudio {
        encode_video: bool,
        encode_audio: Vec<bool>,
    },
}

impl Target {
    pub(super) fn for_format(format: &str) -> Option<Self> {
        match format {
            "mp4" => Some(Self::Mp4),
            "webm" => Some(Self::Webm),
            "opus" => Some(Self::Opus),
            _ => None,
        }
    }

    pub(super) fn format(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
            Self::Opus => "opus",
        }
    }

    fn can_copy_audio(self, codec: Option<&str>) -> bool {
        match self {
            Self::Opus => codec == Some("opus"),
            Self::Webm => matches!(codec, Some("opus" | "vorbis")),
            // A successful mux does not guarantee Windows playback. Vorbis
            // in MP4, for example, can leave Windows players silent.
            Self::Mp4 => matches!(codec, Some("aac" | "mp3" | "ac3" | "eac3" | "opus")),
        }
    }

    pub(super) fn plan(self, native: bool, probe: &Probe) -> Result<(Plan, Duration), String> {
        let duration = probe
            .format
            .duration
            .as_deref()
            .and_then(|v| v.parse::<f64>().ok())
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .unwrap_or_default();
        let mut videos = probe.streams.iter().filter(|s| s.is_video());
        let mut audio = probe
            .streams
            .iter()
            .filter(|s| s.codec_type == "audio")
            .map(|s| self.can_copy_audio(s.codec_name.as_deref()));
        let video = videos.next();
        if self != Self::Opus && video.is_none() {
            return Err("Conversion requires a video stream.".into());
        }
        let video_codec = video.and_then(|stream| stream.codec_name.as_deref());
        let native = native && probe.has_container(self.format());
        let (video_ok, audio_ok, direct) = match self {
            Self::Opus => {
                // Map exactly the audio track inspected here. A native Ogg
                // Opus file can retain its metadata and original packets.
                let track = audio
                    .next()
                    .ok_or("Opus extraction requires an audio stream.")?;
                (
                    true,
                    track,
                    probe.has_container("ogg") && video.is_none() && audio.next().is_none(),
                )
            }
            Self::Webm => (
                matches!(video_codec, Some("vp8" | "vp9" | "av1")),
                audio.clone().all(|copy| copy),
                native
                    && videos.next().is_none()
                    && probe
                        .streams
                        .iter()
                        .all(|s| s.is_video() || s.codec_type == "audio"),
            ),
            Self::Mp4 => (
                !matches!(
                    video_codec,
                    Some("vp8" | "theora" | "wmv1" | "wmv2" | "wmv3")
                ),
                audio.clone().all(|copy| copy),
                native,
            ),
        };
        // -map 0:a? preserves audio order. Only mixed inputs need
        // separate codec options for each output audio stream.
        let plan = match (video_ok, audio_ok, direct) {
            (_, false, _) if self != Self::Opus && audio.clone().any(|copy| copy) => {
                Plan::MixedAudio {
                    encode_video: !video_ok,
                    encode_audio: audio.map(|copy| !copy).collect(),
                }
            }
            (true, true, true) => Plan::Publish,
            (true, true, false) => Plan::Remux,
            (true, false, _) => Plan::EncodeAudio,
            (false, true, _) => Plan::EncodeVideo,
            (false, false, _) => Plan::EncodeBoth,
        };
        Ok((plan, duration))
    }

    pub(super) fn full_encode(self) -> Plan {
        match self {
            Self::Opus => Plan::EncodeAudio,
            Self::Webm | Self::Mp4 => Plan::EncodeBoth,
        }
    }

    pub(super) fn configure(self, plan: &Plan, cmd: &mut Command) {
        if self == Self::Opus {
            cmd.args(["-map", "0:a:0"]);
        } else {
            cmd.args(["-map", "0:V:0", "-map", "0:a?"]);
            let encode = matches!(
                plan,
                Plan::EncodeVideo
                    | Plan::EncodeBoth
                    | Plan::MixedAudio {
                        encode_video: true,
                        ..
                    }
            );
            self.configure_video(encode, cmd);
        }
        if let Plan::MixedAudio { encode_audio, .. } = plan {
            for (index, &encode) in encode_audio.iter().enumerate() {
                self.configure_audio(encode, &format!("a:{index}"), cmd);
            }
        } else {
            let encode = matches!(plan, Plan::EncodeAudio | Plan::EncodeBoth);
            self.configure_audio(encode, "a", cmd);
        }
        // Reject successful exits with only a header or an empty track.
        cmd.args([
            "-abort_on",
            "empty_output_stream",
            "-f",
            self.format(),
            "-progress",
            "pipe:1",
        ]);
    }

    fn configure_video(self, encode: bool, cmd: &mut Command) {
        match (self, encode) {
            (Self::Webm, true) => cmd.args([
                "-c:v",
                "libvpx-vp9",
                "-row-mt",
                "1",
                "-cpu-used",
                "4",
                "-crf",
                "32",
                "-b:v",
                "0",
            ]),
            // 4:2:0 needs even dimensions. Rounding down by at most one
            // pixel also keeps the output below the selected cap.
            (Self::Mp4, true) => cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-crf",
                "18",
                "-vf",
                "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                "-pix_fmt",
                "yuv420p",
            ]),
            _ => cmd.args(["-c:v", "copy"]),
        };
    }

    fn configure_audio(self, encode: bool, stream: &str, cmd: &mut Command) {
        cmd.arg(format!("-c:{stream}"));
        if !encode {
            cmd.arg("copy");
        } else if self == Self::Mp4 {
            cmd.arg("aac").arg(format!("-b:{stream}")).arg("192k");
        } else {
            // libopus rejects 5.1(side). Only filter the encoded track.
            cmd.arg("libopus")
                .arg(format!("-filter:{stream}"))
                .arg("aformat=channel_layouts=mono|stereo|3.0|quad|5.0|5.1|6.1|7.1");
            if self == Self::Webm {
                cmd.arg(format!("-b:{stream}")).arg("128k");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(target: Target, plan: &Plan) -> Vec<String> {
        let mut cmd = Command::new("ffmpeg");
        target.configure(plan, &mut cmd);
        cmd.get_args()
            .map(|s| s.to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn selects_minimum_compatible_processing() {
        for (file, v, a, expected) in [
            ("in.webm", "vp9", "opus", Plan::Publish),
            ("in.mkv", "vp9", "opus", Plan::Remux),
            ("in.mp4", "av1", "aac", Plan::EncodeAudio),
            ("in.mkv", "h264", "vorbis", Plan::EncodeVideo),
            ("in.mkv", "h264", "aac", Plan::EncodeBoth),
        ] {
            let json = serde_json::json!({"format":{"duration":"1.5","format_name":"matroska,webm"},
              "streams":[{"codec_type":"video","codec_name":v},{"codec_type":"audio","codec_name":a}]});
            assert_eq!(
                Target::Webm
                    .plan(
                        file == "in.webm",
                        &Probe::parse(json.to_string().as_bytes()).unwrap()
                    )
                    .unwrap(),
                (expected, Duration::from_millis(1500))
            );
        }
        assert!(arguments(Target::Webm, &Plan::Remux)
            .windows(2)
            .any(|v| v == ["-c:a", "copy"]));
        assert!(arguments(Target::Webm, &Plan::EncodeAudio)
            .windows(2)
            .any(|v| v == ["-c:v", "copy"]));
        assert!(arguments(Target::Webm, &Plan::EncodeBoth)
            .iter()
            .any(|arg| arg == "libvpx-vp9"));
        let mixed = serde_json::json!({
            "format":{"format_name":"matroska,webm"},
            "streams":[{"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}},
                       {"codec_type":"video","codec_name":"h264"},
                       {"codec_type":"audio","codec_name":"opus"}]
        });
        let input = Probe::parse(&serde_json::to_vec(&mixed).unwrap()).unwrap();
        let args = arguments(Target::Webm, &Target::Webm.plan(false, &input).unwrap().0);
        assert!(args.windows(2).any(|pair| pair == ["-map", "0:V:0"]));
        assert!(args.iter().any(|arg| arg == "libvpx-vp9"));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["-abort_on", "empty_output_stream"]));
        assert!(args.windows(2).any(|pair| pair == ["-c:a", "copy"]));
    }

    #[test]
    fn extract_opus_without_filtering_copied_packets() {
        for (container, codec, expected) in [
            ("ogg", "opus", Plan::Publish),
            ("matroska,webm", "opus", Plan::Remux),
            ("ogg", "vorbis", Plan::EncodeAudio),
            ("mov,mp4", "ac3", Plan::EncodeAudio),
        ] {
            let data = serde_json::json!({"format":{"format_name":container},
              "streams":[{"codec_type":"audio","codec_name":codec}]});
            let probe = Probe::parse(data.to_string().as_bytes()).unwrap();
            let plan = Target::Opus.plan(false, &probe).unwrap().0;
            assert_eq!(plan, expected);
            let args = arguments(Target::Opus, &plan);
            assert!(!args.iter().any(|arg| arg == "-c:v"));
            assert_eq!(
                args.iter().any(|arg| arg == "-filter:a"),
                plan == Plan::EncodeAudio
            );
            assert_eq!(
                args.iter().any(|arg| arg == "libopus"),
                plan == Plan::EncodeAudio
            );
        }
    }

    #[test]
    fn mixed_audio_preserves_the_compatible_track_in_each_container() {
        let data = br#"{"format":{"format_name":"matroska,webm"},"streams":[
            {"codec_type":"video","codec_name":"h264"},
            {"codec_type":"audio","codec_name":"aac"},
            {"codec_type":"subtitle"},
            {"codec_type":"audio","codec_name":"vorbis"}]}"#;
        let probe = Probe::parse(data).unwrap();
        for (target, expected) in [
            (Target::Mp4, ["copy", "copy", "aac"]),
            (Target::Webm, ["libvpx-vp9", "libopus", "copy"]),
        ] {
            let (plan, _) = target.plan(false, &probe).unwrap();
            let args = arguments(target, &plan);
            for (option, codec) in ["-c:v", "-c:a:0", "-c:a:1"].into_iter().zip(expected) {
                assert!(args.windows(2).any(|pair| pair == [option, codec]));
            }
            assert!(!args.iter().any(|arg| arg == "-c:a" || arg == "-filter:a:1"));
            assert_eq!(
                args.iter().any(|arg| arg == "-filter:a:0"),
                target == Target::Webm
            );
        }
    }

    #[test]
    fn mp4_preserves_compatible_tracks_and_requires_the_right_container() {
        for (container, video, audio, expected) in [
            ("mov,mp4", "h264", "aac", Plan::Publish),
            ("matroska,webm", "vp9", "opus", Plan::Remux),
            ("matroska,webm", "vp8", "opus", Plan::EncodeVideo),
            ("matroska,webm", "vp8", "vorbis", Plan::EncodeBoth),
            ("ogg", "theora", "vorbis", Plan::EncodeBoth),
            ("mov,mp4", "h264", "vorbis", Plan::EncodeAudio),
            ("matroska,webm", "h264", "flac", Plan::EncodeAudio),
            ("mov,mp4", "h264", "ac3", Plan::Publish),
            ("mov,mp4", "h264", "eac3", Plan::Publish),
            ("mov,mp4", "h264", "mp3", Plan::Publish),
            ("asf", "h264", "wmav2", Plan::EncodeAudio),
            ("asf", "wmv2", "wmav2", Plan::EncodeBoth),
        ] {
            let data = serde_json::json!({"format":{"format_name":container},
              "streams":[{"codec_type":"video","codec_name":video},{"codec_type":"audio","codec_name":audio}]});
            let probe = Probe::parse(data.to_string().as_bytes()).unwrap();
            let (plan, _) = Target::Mp4.plan(true, &probe).unwrap();
            assert_eq!(plan, expected);
            if plan == Plan::Publish {
                assert_eq!(Target::Mp4.plan(false, &probe).unwrap().0, Plan::Remux);
                continue;
            }
            let args = arguments(Target::Mp4, &plan);
            assert!(args.windows(2).any(|pair| pair == ["-f", "mp4"]));
            assert_eq!(
                args.iter().any(|arg| arg == "libx264"),
                matches!(plan, Plan::EncodeVideo | Plan::EncodeBoth)
            );
            assert_eq!(
                args.iter().any(|arg| arg == "aac"),
                matches!(plan, Plan::EncodeAudio | Plan::EncodeBoth)
            );
        }
    }
}
