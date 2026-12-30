use super::records::{is_https, Entries, MediaRecord};
use super::MAX_INSPECTION_OUTPUT_BYTES;
use crate::downloader::{embedded, validation::download_url};
use crate::models::{MediaSelection, PlaylistEntry, PlaylistInfo, UrlInspection, VideoInfo};
use std::collections::HashSet;
use url::Url;

impl<E> MediaRecord<E> {
    fn is_playlist(&self) -> bool {
        matches!(self.kind.as_deref(), Some("playlist" | "multi_video"))
    }

    fn first_source(&self) -> Option<&str> {
        self.formats.as_ref()?.first_source.as_deref()
    }

    fn video_info(
        &self,
        url: &str,
        selection: Option<&MediaSelection>,
    ) -> Result<VideoInfo, String> {
        if self.is_playlist() || matches!(self.kind.as_deref(), Some("url" | "url_transparent")) {
            return Err("The selected entry did not resolve to a single video.".into());
        }
        let id = self
            .id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .ok_or("The video metadata has no media identity.")?;
        if let Some(selection) = selection {
            if id != embedded::media_id(selection)
                || !embedded::matches_source(selection, self.first_source())
                || self.extractor_key.as_deref() != Some(selection.extractor_key.as_str())
            {
                return Err(
                    "The selected playlist entry changed. Inspect the URL again before adding it."
                        .into(),
                );
            }
        }
        let formats = self.formats.as_ref();
        let heights = formats.map_or(&[][..], |formats| formats.heights.as_slice());
        let audio = self.acodec.as_deref();
        Ok(VideoInfo {
            id: id.to_owned(),
            title: self.title.as_deref().unwrap_or("Unknown Title").to_owned(),
            duration: self.duration,
            channel: self.channel.clone(),
            thumbnail: self
                .thumbnail
                .as_ref()
                .filter(|url| is_https(url))
                .cloned()
                .or_else(|| self.thumbnails.as_ref()?.best.clone()),
            url: url.to_owned(),
            available_qualities: heights.iter().map(|height| format!("{height}p")).collect(),
            has_audio: formats.map_or(audio != Some("none"), |formats| formats.has_audio(audio)),
            selection: selection.cloned(),
        })
    }

    fn into_entry(self, parent_url: &str, parent: &Url) -> Result<Option<PlaylistEntry>, String> {
        let id = self.id.as_deref().filter(|id| !id.trim().is_empty());
        let extractor = self.extractor_key.as_deref().or(self.ie_key.as_deref());
        let webpage = self
            .webpage_url
            .as_deref()
            .into_iter()
            .chain(self.original_url.as_deref())
            .find_map(|raw| download_url(raw).map(|parsed| (raw, parsed)));
        let resolved_video = self.kind.as_deref() == Some("video")
            || (self.kind.is_none() && self.formats.is_some());
        // Embedded clips may share a post URL. Replay only an authoritative
        // ordinal with a verified identity, never a guessed direct media URL.
        let needs_selection =
            resolved_video && webpage.as_ref().is_none_or(|(_, parsed)| parsed == parent);
        let (url, selection) = if needs_selection {
            let extractor =
                extractor.ok_or("An embedded playlist video has no extractor identity.")?;
            let id = id.ok_or("An embedded playlist video has no media identity.")?;
            let selection = MediaSelection {
                entry_id: embedded::selector_id(id, extractor, self.first_source()),
                extractor_key: extractor.to_owned(),
                playlist_index: self
                    .playlist_index
                    .ok_or("An embedded playlist video has no selection index.")?,
            };
            selection.validate()?;
            (parent_url.to_owned(), Some(selection))
        } else {
            let distinct = webpage
                .filter(|(_, parsed)| parsed != parent)
                .map(|(raw, _)| raw)
                .or_else(|| {
                    self.url
                        .as_deref()
                        .filter(|raw| download_url(raw).is_some_and(|parsed| &parsed != parent))
                });
            let url = if let Some(child) = distinct {
                child.to_owned()
            } else if let (Some(id), Some(key)) = (id, extractor) {
                if !key.to_ascii_lowercase().contains("youtube") {
                    return Ok(None);
                }
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("v", id)
                    .finish();
                format!("https://www.youtube.com/watch?{query}")
            } else {
                return Ok(None);
            };
            (url, None)
        };
        let video = if resolved_video && self.formats.is_some() && id.is_some() {
            Some(Box::new(self.video_info(&url, selection.as_ref())?))
        } else {
            None
        };
        Ok(Some(PlaylistEntry {
            id: id.unwrap_or(&url).to_owned(),
            title: self.title,
            duration: self.duration,
            url,
            thumbnail: self
                .thumbnails
                .and_then(|images| images.best)
                .or_else(|| self.thumbnail.filter(|url| is_https(url))),
            selection,
            video,
        }))
    }
}

pub(super) fn parse_inspection(
    url: &str,
    bytes: &[u8],
    selection: Option<&MediaSelection>,
) -> Result<UrlInspection, String> {
    if bytes.len() > MAX_INSPECTION_OUTPUT_BYTES {
        return Err("process_output_limit: inspection metadata exceeded its output limit".into());
    }
    if let Some(selection) = selection {
        selection.validate()?;
    }
    let data: MediaRecord<Entries> = serde_json::from_slice(bytes).map_err(|error| {
        format!(
            "Failed to parse info at line {}, column {}.",
            error.line(),
            error.column()
        )
    })?;
    if !data.is_playlist() {
        return Ok(UrlInspection::Video {
            video: data.video_info(url, selection)?,
        });
    }
    let source = data.entries.ok_or("Failed to parse playlist entries")?;
    if let Some(selection) = selection {
        let [Some(selected)] = source.records.as_slice() else {
            return Err("The selected playlist entry did not resolve to exactly one video.".into());
        };
        return Ok(UrlInspection::Video {
            video: selected.video_info(url, Some(selection))?,
        });
    }
    let (parent_url, parent) = data
        .webpage_url
        .as_deref()
        .and_then(|raw| download_url(raw).map(|parsed| (raw, parsed)))
        .or_else(|| download_url(url).map(|parsed| (url, parsed)))
        .ok_or("The playlist has no usable URL.")?;
    let mut entries = Vec::with_capacity(source.records.len());
    let mut seen = HashSet::with_capacity(source.records.len());
    for record in source.records.into_iter().flatten() {
        if let Some(entry) = record.into_entry(parent_url, &parent)? {
            let identity = (
                entry.url.clone(),
                entry
                    .selection
                    .as_ref()
                    .map(|selection| (selection.entry_id.clone(), selection.extractor_key.clone())),
            );
            if seen.insert(identity) {
                entries.push(entry);
            }
        }
    }
    if entries.is_empty() {
        return Err("Failed to parse playlist entries".into());
    }
    Ok(UrlInspection::Playlist {
        playlist: PlaylistInfo {
            title: data.title.unwrap_or_else(|| "Playlist".to_owned()),
            channel: data.uploader.or(data.channel),
            entry_count: entries.len(),
            truncated: source.truncated,
            entries,
            inspection_settings_fingerprint: None,
        },
    })
}

#[cfg(test)]
mod quality_tests {
    fn inspect(data: &serde_json::Value) -> crate::models::VideoInfo {
        let bytes = serde_json::to_vec(data).unwrap();
        let crate::models::UrlInspection::Video { video } =
            super::parse_inspection("https://example.org", &bytes, None).unwrap()
        else {
            panic!("expected a video");
        };
        video
    }

    #[test]
    fn excludes_storyboards_audio_and_unselectable_heights() {
        let data = serde_json::json!({"id":"v","formats":[
            {"height":720},{"height":90},{"height":1080,"vcodec":"none"},
            {"height":180,"ext":"mhtml"},{"height":10000},{"height":360,"format_note":"storyboard"},
            {"height":1080.0},{"height":"720"},{"height":241.5},{"height":"unknown"},null]});
        assert_eq!(inspect(&data).available_qualities, ["1080p", "720p"]);
    }

    #[test]
    fn a_silent_video_track_does_not_hide_separate_audio() {
        let mut data = serde_json::json!({
            "id": "split", "acodec": "none",
            "formats": [{"height": 720, "acodec": "none"}, {"vcodec": "none", "acodec": "opus"}]
        });
        assert!(inspect(&data).has_audio);
        data["formats"].as_array_mut().unwrap().pop();
        assert!(!inspect(&data).has_audio);
        data.as_object_mut().unwrap().remove("acodec");
        assert!(!inspect(&data).has_audio);
        data["formats"][0].as_object_mut().unwrap().remove("acodec");
        assert!(inspect(&data).has_audio, "direct stream has unknown codecs");
    }
}
