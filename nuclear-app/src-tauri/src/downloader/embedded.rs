//! HTML5MediaEmbed builds IDs from the page name and ordinal. Reordering
//! the clips can leave both ID and extractor unchanged. Keep a fingerprint
//! of an inspected source. Old queue records still use their raw IDs.
use super::validation::download_url;
use crate::models::MediaSelection;
use sha2::{Digest, Sha256};

const EXTRACTOR: &str = "HTML5MediaEmbed";
const PREFIX: &str = "nd-html5-v1:";
pub(super) const CHANGED: &str =
    "The selected clip changed or could not be verified. Inspect the page again.";

fn source_key(source: &str) -> Option<String> {
    let url = download_url(source)?;
    // Ignore temporary credentials, signatures and fragment offsets. Retain
    // common media identifiers for hosts serving many clips from one path.
    let mut hash = Sha256::new();
    hash.update(&url[url::Position::BeforeHost..url::Position::AfterPath]);
    for (name, value) in url.query_pairs() {
        if matches!(name.as_ref(), "id" | "clip" | "video" | "file" | "v") {
            hash.update([0]);
            hash.update(name.as_bytes());
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
        }
    }
    Some(format!("{:x}", hash.finalize()))
}

pub(super) fn selector_id(id: &str, extractor: &str, source: Option<&str>) -> String {
    if extractor == EXTRACTOR {
        if let Some(key) = source.and_then(source_key) {
            return format!("{PREFIX}{key}:{id}");
        }
    }
    id.to_owned()
}

fn binding(selection: &MediaSelection) -> Option<(&str, &str)> {
    if selection.extractor_key != EXTRACTOR {
        return None;
    }
    let (key, id) = selection.entry_id.strip_prefix(PREFIX)?.split_once(':')?;
    (key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())).then_some((key, id))
}

pub(super) fn media_id(selection: &MediaSelection) -> &str {
    binding(selection).map_or(&selection.entry_id, |(_, id)| id)
}

pub(super) fn matches_source(selection: &MediaSelection, source: Option<&str>) -> bool {
    binding(selection).is_none_or(|(key, _)| source.and_then(source_key).as_deref() == Some(key))
}

pub(super) fn append_source_check(args: &mut Vec<String>, selection: &MediaSelection) {
    if binding(selection).is_some() {
        // Format preferences can reorder the same clip's sources. Send
        // the URLs only through the bounded private pipe, never an event.
        args.push("--print".to_owned());
        args.push("before_dl:nd_source=%(formats.:.url)j".to_owned());
    }
}

pub(super) struct SourceCheck<'a> {
    expected: Option<&'a str>,
    seen: bool,
}

impl<'a> SourceCheck<'a> {
    pub(super) fn new(selection: Option<&'a MediaSelection>) -> Self {
        Self {
            expected: selection.and_then(binding).map(|(key, _)| key),
            seen: false,
        }
    }

    pub(super) fn observe(&mut self, line: &str) -> Result<bool, String> {
        let Some(raw) = line.strip_prefix("nd_source=") else {
            return Ok(false);
        };
        if let Some(expected) = self.expected {
            let urls = serde_json::from_str::<Vec<String>>(raw).map_err(|_| CHANGED.to_owned())?;
            if self.seen
                || !urls
                    .iter()
                    .any(|url| source_key(url).as_deref() == Some(expected))
            {
                return Err(CHANGED.to_owned());
            }
            self.seen = true;
        }
        Ok(true)
    }

    pub(super) fn confirmed(&self) -> bool {
        self.expected.is_none() || self.seen
    }
}
