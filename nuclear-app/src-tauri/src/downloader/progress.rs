use crate::models::DownloadProgress;

// Only non-terminal updates travel this way. Completion (including the
// published filename) always comes from the durable finalizer.
pub(super) enum ProgressPhase {
    Download(f64),
    Postprocess,
    WaitingConversion,
    Conversion(f64),
}

impl ProgressPhase {
    pub(super) fn event(self, download_id: &str) -> DownloadProgress {
        let (phase, progress) = match self {
            Self::Download(percent) => ("download", percent),
            Self::Postprocess => ("postprocess", 100.0),
            Self::WaitingConversion => ("waiting_conversion", 0.0),
            Self::Conversion(percent) => ("conversion", percent),
        };
        let downloading = matches!(self, Self::Download(_));
        DownloadProgress {
            download_id: download_id.to_owned(),
            status: if downloading {
                "downloading"
            } else {
                "postprocessing"
            }
            .into(),
            progress,
            phase: Some(phase.to_owned()),
            download_progress: Some(if downloading { progress } else { 100.0 }),
            conversion_progress: matches!(self, Self::Conversion(_)).then_some(progress),
            speed: None,
            eta: None,
            error: None,
            error_code: None,
            error_detail: None,
            filename: None,
        }
    }
}

#[derive(serde::Deserialize)]
struct Track {
    format_id: String,
    filesize: Option<f64>,
    filesize_approx: Option<f64>,
}

impl Track {
    fn bytes(&self) -> Option<f64> {
        self.filesize
            .or(self.filesize_approx)
            .filter(|size| *size > 0.0)
    }
}

// Our selectors return a single resource or a video/audio pair. yt-dlp
// reports each track from zero. Reserve the second track's share up front.
struct Split {
    first: String,
    second: String,
    boundary: f64,
}

impl Split {
    fn parse(raw: &str) -> Option<Self> {
        let [first, second] = serde_json::from_str::<[Track; 2]>(raw).ok()?;
        if first.format_id == second.format_id {
            return None;
        }
        let boundary = match (first.bytes(), second.bytes()) {
            (Some(a), Some(b)) if (a + b).is_finite() => 100.0 * (a / (a + b)),
            _ => 50.0,
        };
        Some(Self {
            first: first.format_id,
            second: second.format_id,
            boundary,
        })
    }

    fn percent(&self, id: &str, event: &mut DownloadProgress) -> Option<f64> {
        let id = serde_json::from_str::<String>(id).ok()?;
        let share = event.progress / 100.0;
        if id == self.first {
            // The extractor's ETA only covers the current stream.
            event.eta = None;
            Some(self.boundary * share)
        } else if id == self.second {
            Some(self.boundary + (100.0 - self.boundary) * share)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(super) struct TransferProgress {
    split: Option<Split>,
    last: f64,
}

impl TransferProgress {
    pub(super) fn push(&mut self, download_id: &str, line: &str) -> Option<DownloadProgress> {
        if let Some(raw) = line.strip_prefix("nd_formats=") {
            self.split = Split::parse(raw);
            return None;
        }
        let (line, track) = line.rsplit_once('\t').unwrap_or((line, ""));
        let mut event = parse_download_progress(download_id, line)?;
        if event.status == "downloading" {
            let percent = match &self.split {
                Some(split) => split.percent(track, &mut event)?,
                None => event.progress,
            };
            // Segment size estimates can change as more fragments arrive.
            self.last = self.last.max(percent).min(100.0);
            event.progress = self.last;
            event.download_progress = Some(self.last);
        }
        Some(event)
    }
}

fn parse_download_progress(download_id: &str, line: &str) -> Option<DownloadProgress> {
    // A URL, directory or title can contain words like "converting".
    // Only a processor's own line can change the phase.
    let mut fields = line.split_ascii_whitespace();
    match fields.next()? {
        "[Merger]" | "[VideoConvertor]" | "[VideoRemuxer]" | "[ExtractAudio]" => {
            return Some(ProgressPhase::Postprocess.event(download_id));
        }
        "[download]" => {}
        _ => return None,
    }
    let percent = fields.next()?.strip_suffix('%')?.parse::<f64>().ok()?;
    if !(0.0..=100.0).contains(&percent) || fields.next()? != "of" {
        return None;
    }
    let mut event = ProgressPhase::Download(percent).event(download_id);
    while let Some(label) = fields.next() {
        match label {
            "at" => {
                event.speed = fields
                    .next()
                    .filter(|speed| {
                        speed.len() <= 32
                            && speed.ends_with("/s")
                            && speed.as_bytes()[0].is_ascii_digit()
                    })
                    .map(str::to_owned);
            }
            "ETA" => {
                event.eta = fields
                    .next()
                    .filter(|eta| {
                        eta.len() <= 32 && eta.bytes().all(|b| b.is_ascii_digit() || b == b':')
                    })
                    .map(str::to_owned);
                break;
            }
            _ => {}
        }
    }
    Some(event)
}

fn parse_ffmpeg_time_value(value: &str) -> Option<f64> {
    let value = value.trim();
    if let Ok(microseconds) = value.parse::<u64>() {
        return Some(microseconds as f64 / 1_000_000.0);
    }

    let (hours, rest) = value.split_once(':')?;
    let (minutes, seconds) = rest.split_once(':')?;
    let hours = hours.parse::<u32>().ok()?;
    let minutes = minutes.parse::<u8>().ok()?;
    let seconds = seconds.parse::<f64>().ok()?;
    if minutes >= 60 || !(0.0..60.0).contains(&seconds) {
        return None;
    }
    Some(f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds)
}

pub(super) fn parse_ffmpeg_progress_percent(line: &str, duration_seconds: f64) -> Option<f64> {
    if duration_seconds <= 0.0 || !duration_seconds.is_finite() {
        return None;
    }

    let value = line
        .strip_prefix("out_time_us=")
        .or_else(|| line.strip_prefix("out_time_ms="))
        .or_else(|| line.strip_prefix("out_time="))?;
    let seconds = parse_ffmpeg_time_value(value)?;

    Some(((seconds / duration_seconds) * 100.0).clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::parse_ffmpeg_progress_percent;

    #[test]
    fn parses_ffmpeg_progress_from_microseconds_and_timestamps() {
        assert_eq!(
            parse_ffmpeg_progress_percent("out_time_us=5000000", 20.0),
            Some(25.0)
        );
        assert_eq!(
            parse_ffmpeg_progress_percent("out_time_ms=10000000", 20.0),
            Some(50.0)
        );
        assert_eq!(
            parse_ffmpeg_progress_percent("out_time=00:00:15.000000", 20.0),
            Some(75.0)
        );
        assert_eq!(
            parse_ffmpeg_progress_percent("out_time=00:00:30.000000", 20.0),
            Some(100.0)
        );
    }

    #[test]
    fn split_streams_report_one_continuous_transfer() {
        let lines = [
            r#"nd_formats=[{"format_id":"v","filesize":900},{"format_id":"a","filesize_approx":100}]"#,
            "[download] 50% of 900B at 25B/s ETA 00:18\t\"v\"",
            "[download] 100% of 900B in 00:00:36\t\"v\"",
            "[download] 10% of 100B at 10B/s ETA 00:09\t\"a\"",
            "[download] 100% of 100B in 00:00:10\t\"a\"",
        ];
        let mut transfer = super::TransferProgress::default();
        let updates = lines
            .iter()
            .filter_map(|line| transfer.push("id", line))
            .collect::<Vec<_>>();
        assert_eq!(
            updates
                .iter()
                .map(|event| event.progress)
                .collect::<Vec<_>>(),
            [45.0, 90.0, 91.0, 100.0]
        );
        assert_eq!(updates[0].eta, None);
        assert_eq!(updates[2].eta.as_deref(), Some("00:09"));
        assert!(updates
            .iter()
            .all(|event| event.download_progress == Some(event.progress)
                && event.status == "downloading"));

        let mut unreported = super::TransferProgress::default();
        unreported.push("id", r#"nd_formats=[{"format_id":"v"},{"format_id":"a"}]"#);
        assert_eq!(unreported.push("id", lines[2]).unwrap().progress, 50.0);
        assert_eq!(unreported.push("id", lines[3]).unwrap().progress, 55.0);
        assert_eq!(unreported.push("id", lines[1]).unwrap().progress, 55.0);
        assert_eq!(
            unreported.push("id", "[Merger] Merging").unwrap().status,
            "postprocessing"
        );
    }

    #[test]
    fn accepts_tool_progress_but_ignores_filenames_and_malformed_reports() {
        let parse = |line| super::parse_download_progress("job", line);
        for line in [
            r"[download] Destination: C:\Converting\media.mp4",
            "[info] Title [download] 90% of file",
            "[generic] Extracting URL: https://example.org/post-process/",
            "[download] 4.9.9% of 20.30KiB",
            "[download] NaN% of 1MiB",
            "[download] 999% of 1MiB",
        ] {
            assert!(parse(line).is_none(), "{line}");
        }
        let first = parse("[download]   4.9% of   20.30KiB at  Unknown B/s ETA Unknown").unwrap();
        assert_eq!((first.progress, first.speed, first.eta), (4.9, None, None));
        let next =
            parse("[download] 51.0% of ~ 20.30MiB at 1.21MiB/s ETA 00:08 (frag 3/5)").unwrap();
        assert_eq!(next.download_progress, Some(51.0));
        assert_eq!(next.speed.as_deref(), Some("1.21MiB/s"));
        assert_eq!(next.eta.as_deref(), Some("00:08"));
        let merged = parse("[Merger] Merging formats into media.mp4").unwrap();
        assert_eq!(merged.phase.as_deref(), Some("postprocess"));
        assert_eq!(merged.download_progress, Some(100.0));
    }

    #[test]
    fn rejects_invalid_ffmpeg_progress_inputs() {
        for line in [
            "out_time_us=inf",
            "out_time=00:00:NaN",
            "out_time=00:89:03",
            "out_time=00:03:90",
            "out_time=-01:00:00",
        ] {
            assert_eq!(parse_ffmpeg_progress_percent(line, 20.0), None, "{line}");
        }
        assert_eq!(
            parse_ffmpeg_progress_percent("progress=continue", 20.0),
            None
        );
        assert_eq!(parse_ffmpeg_progress_percent("out_time_us=N/A", 20.0), None);
        assert_eq!(parse_ffmpeg_progress_percent("out_time_us=1000", 0.0), None);
    }
}

#[derive(Default)]
pub(super) struct ConversionProgress {
    pending: Option<f64>,
    last: f64,
}
impl ConversionProgress {
    pub(super) fn push(&mut self, line: &str, duration: f64) -> Option<f64> {
        let pct = match line.trim() {
            "progress=end" => 100.0,
            "progress=continue" => self.pending.take()?,
            other => {
                if self.pending.is_none() {
                    self.pending = parse_ffmpeg_progress_percent(other, duration);
                }
                return None;
            }
        };
        if pct <= self.last {
            return None;
        }
        self.last = pct;
        Some(pct)
    }
}

#[test]
fn one_update_per_ffmpeg_report() {
    let mut progress = ConversionProgress::default();
    let updates = [
        "out_time_us=5000000",
        "out_time_ms=5000000",
        "out_time=00:00:05",
        "progress=continue",
        "out_time_us=5000000",
        "progress=continue",
        "progress=end",
    ]
    .into_iter()
    .filter_map(|line| progress.push(line, 20.0))
    .collect::<Vec<_>>();
    assert_eq!(updates, [25.0, 100.0]);
}
