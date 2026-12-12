use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Plan {
    Publish,
    Remux,
    AudioOnly,
    Encode,
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
    format: Format,
}
#[derive(Deserialize)]
struct Format {
    format_name: String,
    duration: Option<String>,
}
#[derive(Deserialize)]
struct Stream {
    codec_type: String,
    codec_name: Option<String>,
}

// ffprobe uses the same demuxer name for Matroska and WebM. Only bypass
// the muxer for an explicit WebM DocType in the bounded EBML header.
pub(super) fn has_webm_header(path: &Path) -> bool {
    use std::io::Read;
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("webm"))
    {
        return false;
    }
    let mut header = [0u8; 64];
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(size) = file.read(&mut header) else {
        return false;
    };
    webm_doctype(&header[..size])
}

fn webm_doctype(header: &[u8]) -> bool {
    header.starts_with(b"\x1a\x45\xdf\xa3") && header.windows(7).any(|w| w == b"\x42\x82\x84webm")
}

pub(super) fn plan(webm_header: bool, data: &[u8]) -> Result<(Plan, f64), String> {
    let probe: Probe =
        serde_json::from_slice(data).map_err(|_| "Invalid ffprobe stream metadata.")?;
    let duration = probe
        .format
        .duration
        .as_deref()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or_default();
    let mut videos = probe.streams.iter().filter(|s| s.codec_type == "video");
    let video = videos
        .next()
        .ok_or("WebM output requires a video stream.")?;
    let compatible = matches!(video.codec_name.as_deref(), Some("vp8" | "vp9" | "av1"));
    let audio_ok = probe
        .streams
        .iter()
        .filter(|s| s.codec_type == "audio")
        .all(|s| matches!(s.codec_name.as_deref(), Some("opus" | "vorbis")));
    let direct = webm_header
        && probe.format.format_name.split(',').any(|f| f == "webm")
        && videos.next().is_none()
        && probe
            .streams
            .iter()
            .all(|s| matches!(s.codec_type.as_str(), "audio" | "video"));
    let plan = match (compatible, audio_ok, direct) {
        (true, true, true) => Plan::Publish,
        (true, true, false) => Plan::Remux,
        (true, false, _) => Plan::AudioOnly,
        (false, _, _) => Plan::Encode,
    };
    Ok((plan, duration))
}

impl Plan {
    pub(super) fn arguments(self) -> Vec<&'static str> {
        let mut args = vec!["-map", "0:v:0", "-map", "0:a?"];
        if self == Self::Encode {
            args.extend([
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
            ]);
        } else {
            args.extend(["-c:v", "copy"]);
        }
        if self == Self::Remux {
            args.extend(["-c:a", "copy"]);
        } else {
            args.extend(["-c:a", "libopus", "-b:a", "128k"]);
        }
        args.extend(["-f", "webm", "-progress", "pipe:1"]);
        args
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selects_minimum_compatible_processing() {
        assert!(webm_doctype(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x84webm"));
        assert!(!webm_doctype(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska"));
        for (file, v, a, expected) in [
            ("in.webm", "vp9", "opus", Plan::Publish),
            ("in.mkv", "vp9", "opus", Plan::Remux),
            ("in.mp4", "av1", "aac", Plan::AudioOnly),
            ("in.mkv", "h264", "aac", Plan::Encode),
        ] {
            let json = serde_json::json!({"format":{"duration":"1.5","format_name":"matroska,webm"},
              "streams":[{"codec_type":"video","codec_name":v},{"codec_type":"audio","codec_name":a}]});
            assert_eq!(
                plan(file == "in.webm", json.to_string().as_bytes()).unwrap(),
                (expected, 1.5)
            );
        }
        assert!(Plan::Remux
            .arguments()
            .windows(2)
            .any(|v| v == ["-c:a", "copy"]));
        assert!(Plan::AudioOnly
            .arguments()
            .windows(2)
            .any(|v| v == ["-c:v", "copy"]));
        assert!(Plan::Encode.arguments().contains(&"libvpx-vp9"));
    }
}
