use super::manifest::{validate_canonical_sha256, validate_runtime_version};
use crate::updater::network::{
    self, download_signed_metadata, fetch_latest_release, GitHubRelease, GitHubReleaseAsset,
};
use reqwest::Client;
use serde::Deserialize;

pub(super) use crate::updater::transfer::DOWNLOAD_LIMIT as RUNTIME_ARCHIVE_LIMIT;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SignedRuntimeDescriptor {
    pub(super) schema_version: u32,
    pub(super) key_id: String,
    pub(super) runtime_version: String,
    pub(super) platform: String,
    pub(super) archive_name: String,
    pub(super) compressed_size: u64,
    pub(super) sha256: String,
    pub(super) manifest_sha256: String,
}

#[derive(Debug, Clone)]
pub(super) struct RuntimeAssetSelection {
    pub(super) version: String,
    pub(super) archive_name: String,
    pub(super) archive_url: String,
    pub(super) archive_size: u64,
    pub(super) archive_sha256: String,
    pub(super) manifest_sha256: String,
    pub(super) descriptor_bytes: Vec<u8>,
    pub(super) signature_bytes: Vec<u8>,
}

pub(super) async fn fetch_latest_runtime_asset(
    client: &Client,
) -> Result<RuntimeAssetSelection, String> {
    let release = fetch_latest_release(client).await?;
    let (descriptor_asset, signature_asset) = select_runtime_descriptor_assets(&release)?;
    let (descriptor_bytes, signature_bytes) = download_signed_metadata(
        client,
        descriptor_asset,
        signature_asset,
        "runtime descriptor",
    )
    .await?;
    let descriptor = parse_runtime_descriptor(&descriptor_bytes)?;
    crate::updater::verify_release_signature_for_key(
        &descriptor.key_id,
        &descriptor_bytes,
        &signature_bytes,
    )?;
    select_runtime_archive(&release, descriptor, descriptor_bytes, signature_bytes)
}

pub(super) fn build_client() -> Result<Client, String> {
    network::build_client(
        "NuclearDownloaderRuntime/1 (+https://github.com/HoodedBandit/nuclear-downloader)".into(),
    )
}

pub(super) fn select_runtime_descriptor_assets(
    release: &GitHubRelease,
) -> Result<(&GitHubReleaseAsset, &GitHubReleaseAsset), String> {
    let descriptor = release.asset("nuclear-downloader-runtime-windows-x64.json")?;
    let signature = release.asset("nuclear-downloader-runtime-windows-x64.json.sig")?;
    Ok((descriptor, signature))
}

pub(super) fn parse_runtime_descriptor(bytes: &[u8]) -> Result<SignedRuntimeDescriptor, String> {
    let descriptor: SignedRuntimeDescriptor = serde_json::from_slice(bytes)
        .map_err(|error| format!("Failed to parse signed runtime descriptor: {error}"))?;
    if descriptor.schema_version != 1 {
        return Err(format!(
            "Unsupported runtime descriptor schema version {}.",
            descriptor.schema_version
        ));
    }
    if !crate::updater::is_canonical_update_key_id(&descriptor.key_id) {
        return Err("Runtime descriptor key ID is not in the canonical release-key format.".into());
    }
    validate_runtime_version(&descriptor.runtime_version)?;
    if descriptor.platform != "windows-x64" {
        return Err("Runtime descriptor platform must be exactly windows-x64.".into());
    }
    let expected_name = format!(
        "nuclear-downloader-runtime-{}-windows-x64.zip",
        descriptor.runtime_version
    );
    if descriptor.archive_name != expected_name {
        return Err("Runtime descriptor archive name does not match its version.".into());
    }
    if descriptor.compressed_size == 0 || descriptor.compressed_size > RUNTIME_ARCHIVE_LIMIT {
        return Err("Runtime descriptor compressed size is outside the allowed range.".into());
    }
    validate_canonical_sha256(&descriptor.sha256)?;
    validate_canonical_sha256(&descriptor.manifest_sha256)?;
    Ok(descriptor)
}

pub(super) fn select_runtime_archive(
    release: &GitHubRelease,
    descriptor: SignedRuntimeDescriptor,
    descriptor_bytes: Vec<u8>,
    signature_bytes: Vec<u8>,
) -> Result<RuntimeAssetSelection, String> {
    let archive = release.asset(&descriptor.archive_name)?;
    let candidates = release
        .assets
        .iter()
        .filter(|asset| {
            asset.name.starts_with("nuclear-downloader-runtime-")
                && asset.name.ends_with("-windows-x64.zip")
        })
        .count();
    if candidates != 1 {
        return Err("The release contains ambiguous or extra runtime archives.".into());
    }
    if archive.size != descriptor.compressed_size {
        return Err("GitHub runtime archive size does not match the signed descriptor.".into());
    }
    Ok(RuntimeAssetSelection {
        version: descriptor.runtime_version,
        archive_name: descriptor.archive_name,
        archive_url: archive.browser_download_url.clone(),
        archive_size: descriptor.compressed_size,
        archive_sha256: descriptor.sha256,
        manifest_sha256: descriptor.manifest_sha256,
        descriptor_bytes,
        signature_bytes,
    })
}

pub(super) fn compare_local_runtime(
    local_status: &super::DownloaderRuntimeStatus,
    latest: &str,
) -> super::DownloaderRuntimeUpdateCheck {
    use super::{version_sort_key, DownloaderRuntimeState, DownloaderRuntimeUpdateCheck};
    let local_version = local_status.runtime_version.clone().or_else(|| {
        local_status
            .tools
            .iter()
            .find(|tool| tool.name == "yt-dlp" && tool.available)
            .and_then(|tool| tool.version.clone())
    });
    let update_available = local_status.state == DownloaderRuntimeState::RepairRequired
        || local_version
            .as_deref()
            .map(|version| version_sort_key(version) < version_sort_key(latest))
            .unwrap_or(true);

    DownloaderRuntimeUpdateCheck {
        update_available,
        latest_runtime_version: Some(latest.to_owned()),
        message: Some(if update_available {
            format!("Downloader runtime {} is available.", latest)
        } else {
            "Downloader runtime is current.".to_string()
        }),
    }
}
