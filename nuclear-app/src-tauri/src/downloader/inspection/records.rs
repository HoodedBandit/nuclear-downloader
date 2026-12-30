//! Read the metadata the queue uses. Unknown fields (including large fragment
//! lists) are skipped by serde, and only the first level can contain children.
use super::MAX_PLAYLIST_ENTRIES;
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::fmt;
use url::Url;

#[derive(Deserialize)]
pub(super) struct MediaRecord<E> {
    #[serde(rename = "_type")]
    pub kind: Option<String>,
    pub id: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub channel: Option<String>,
    #[serde(default, deserialize_with = "numeric_hint")]
    pub duration: Option<f64>,
    pub url: Option<String>,
    pub webpage_url: Option<String>,
    pub original_url: Option<String>,
    pub extractor_key: Option<String>,
    pub ie_key: Option<String>,
    pub playlist_index: Option<u32>,
    pub thumbnail: Option<String>,
    pub thumbnails: Option<Thumbnails>,
    pub acodec: Option<String>,
    pub formats: Option<Formats>,
    pub entries: Option<E>,
}

// Optional numeric hints can arrive as strings or floats. A malformed hint
// should never prevent an otherwise valid item from being inspected.
fn numeric_hint<'de, D: Deserializer<'de>>(de: D) -> Result<Option<f64>, D::Error> {
    let raw = <&RawValue>::deserialize(de)?.get();
    Ok(raw
        .trim_matches('"')
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0))
}

#[derive(Default)]
pub(super) struct Entries {
    pub records: Vec<Option<MediaRecord<IgnoredAny>>>,
    pub truncated: bool,
}

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_seq(Self::default())
    }
}

impl<'de> Visitor<'de> for Entries {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a playlist entry list")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self, A::Error> {
        // Nulls and duplicates consume source positions, including in a
        // selected wrapper where exactly one resolved entry is required.
        while self.records.len() < MAX_PLAYLIST_ENTRIES {
            let Some(record) = seq.next_element()? else {
                return Ok(self);
            };
            self.records.push(record);
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {
            self.truncated = true;
        }
        Ok(self)
    }
}

#[derive(Deserialize)]
struct Thumbnail {
    url: Option<String>,
}

pub(super) fn is_https(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| url.scheme() == "https")
}

#[derive(Default)]
pub(super) struct Thumbnails {
    pub best: Option<String>,
}

impl<'de> Deserialize<'de> for Thumbnails {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_seq(Self::default())
    }
}

impl<'de> Visitor<'de> for Thumbnails {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a thumbnail list")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self, A::Error> {
        while let Some(item) = seq.next_element::<Option<Thumbnail>>()? {
            if let Some(url) = item.and_then(|image| image.url).filter(|url| is_https(url)) {
                self.best = Some(url);
            }
        }
        Ok(self)
    }
}

#[derive(Deserialize)]
struct Format {
    url: Option<String>,
    #[serde(default, deserialize_with = "numeric_hint")]
    height: Option<f64>,
    vcodec: Option<String>,
    acodec: Option<String>,
    ext: Option<String>,
    protocol: Option<String>,
    format_note: Option<String>,
}

#[derive(Default)]
pub(super) struct Formats {
    pub heights: Vec<u16>,
    pub first_source: Option<String>,
    audio: bool,
    silent_video: bool,
    unknown_audio: bool,
}

impl Formats {
    fn observe(&mut self, format: Format) {
        if format.ext.as_deref() == Some("mhtml")
            || format.protocol.as_deref() == Some("mhtml")
            || format.format_note.as_deref() == Some("storyboard")
        {
            return;
        }
        let video = format.vcodec.as_deref() != Some("none");
        match format.acodec.as_deref() {
            Some("none") => self.silent_video |= video,
            None | Some("") => self.unknown_audio |= video,
            Some(_) => self.audio = true,
        }
        if let Some(height) = format.height {
            if video && (100.0..=9999.0).contains(&height) && height.fract() == 0.0 {
                self.heights.push(height as u16);
            }
        }
    }

    pub(super) fn has_audio(&self, selected: Option<&str>) -> bool {
        self.audio
            || match selected {
                Some("none") => false,
                None | Some("") => self.unknown_audio || !self.silent_video,
                Some(_) => true,
            }
    }
}

impl<'de> Deserialize<'de> for Formats {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_seq(Self::default())
    }
}

impl<'de> Visitor<'de> for Formats {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a media format list")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self, A::Error> {
        let mut first = true;
        while let Some(format) = seq.next_element::<Option<Format>>()? {
            if let Some(mut format) = format {
                if first {
                    self.first_source = format.url.take();
                }
                self.observe(format);
            }
            first = false;
        }
        self.heights.sort_unstable_by(|a, b| b.cmp(a));
        self.heights.dedup();
        Ok(self)
    }
}
