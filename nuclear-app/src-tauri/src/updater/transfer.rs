//! The app installer and runtime archive use the same signed download
//! contract. Their callers own the destination and all cleanup decisions.
use super::network::{read_http_error, validate_download_url};
use crate::lifecycle::{UpdateRunError, UpdateTaskContext};
use futures_util::StreamExt;
use reqwest::{Client, Response};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};

pub(crate) const DOWNLOAD_LIMIT: u64 = 1024 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Bound the request including body reads. The deadline cannot abort a
/// subsequent filesystem commit or skip the owner's cleanup.
pub(crate) async fn request(
    client: &Client,
    url: &str,
    label: &str,
    context: &UpdateTaskContext,
) -> Result<Response, UpdateRunError> {
    validate_download_url(url)?;
    let response = tokio::select! {
        biased;
        _ = context.cancelled() => return Err(UpdateRunError::Cancelled),
        result = client.get(url).timeout(DOWNLOAD_TIMEOUT).send() => result,
    }
    .map_err(|error| format!("Failed to download {label}: {}", error.without_url()))?;
    if !response.status().is_success() {
        return tokio::select! {
            biased;
            _ = context.cancelled() => Err(UpdateRunError::Cancelled),
            error = read_http_error(response, label) => Err(error.into()),
        };
    }
    Ok(response)
}

pub(crate) struct SignedDownload<'a> {
    response: Response,
    label: &'static str,
    size: u64,
    sha256: &'a str,
}

impl<'a> SignedDownload<'a> {
    pub(crate) fn new(
        response: Response,
        label: &'static str,
        size: u64,
        sha256: &'a str,
    ) -> Result<Self, String> {
        if size == 0 || size > DOWNLOAD_LIMIT {
            return Err(format!("Invalid signed size for {label}."));
        }
        if response
            .content_length()
            .is_some_and(|length| length != size)
        {
            return Err(format!(
                "The {label} Content-Length does not match the signed size."
            ));
        }
        Ok(Self {
            response,
            label,
            size,
            sha256,
        })
    }

    pub(crate) async fn save(
        self,
        file: File,
        context: &UpdateTaskContext,
        mut progress: impl FnMut(u64),
    ) -> Result<(), UpdateRunError> {
        let Self {
            response,
            label,
            size,
            sha256,
        } = self;
        let mut stream = response.bytes_stream();
        let mut writer = BufWriter::with_capacity(128 * 1024, file);
        let mut hasher = Sha256::new();
        let mut downloaded = 0u64;
        let mut last_report = Instant::now();
        loop {
            let item = tokio::select! {
                biased;
                _ = context.cancelled() => return Err(UpdateRunError::Cancelled),
                result = stream.next() => result,
            };
            let Some(chunk) = item else { break };
            let chunk = chunk.map_err(|error| {
                format!("Failed while downloading {label}: {}", error.without_url())
            })?;
            if chunk.len() as u64 > size - downloaded {
                return Err(format!("The {label} exceeded its signed size.").into());
            }
            writer
                .write_all(&chunk)
                .await
                .map_err(|error| format!("Failed to write {label}: {error}"))?;
            hasher.update(&chunk);
            downloaded += chunk.len() as u64;
            if downloaded < size && !chunk.is_empty() && last_report.elapsed() >= PROGRESS_INTERVAL
            {
                progress(downloaded);
                last_report = Instant::now();
            }
        }
        if downloaded != size {
            return Err(format!(
                "The {label} size mismatch: expected {size} bytes, got {downloaded} bytes."
            )
            .into());
        }
        if format!("{:x}", hasher.finalize()) != sha256 {
            return Err(format!("The {label} SHA-256 does not match its signed metadata.").into());
        }
        context.check_cancelled()?;
        writer
            .flush()
            .await
            .map_err(|error| format!("Failed to finalize {label}: {error}"))?;
        writer
            .get_ref()
            .sync_all()
            .await
            .map_err(|error| format!("Failed to sync {label}: {error}"))?;
        context.check_cancelled()?;
        progress(downloaded);
        Ok(())
    }
}
