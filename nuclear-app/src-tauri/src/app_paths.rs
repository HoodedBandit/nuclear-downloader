// A local UI preview must never load or alter the installed app's queue,
// preferences, diagnostics, downloaded tool versions or in-progress downloads.
#[cfg(feature = "local-preview")]
pub const STAGING_ROOT_NAME: &str = ".nuclear-downloader-preview-staging";
#[cfg(not(feature = "local-preview"))]
pub const STAGING_ROOT_NAME: &str = ".nuclear-downloader-staging";

#[cfg(feature = "local-preview")]
pub const USER_DATA_FOLDER: &str = "Nuclear Downloader Pulse Direct";
#[cfg(not(feature = "local-preview"))]
pub const USER_DATA_FOLDER: &str = "Nuclear Downloader";

#[cfg(feature = "local-preview")]
pub const TOOL_DATA_FOLDER: &str = "NuclearDownloaderPulseDirect";
#[cfg(not(feature = "local-preview"))]
pub const TOOL_DATA_FOLDER: &str = "NuclearDownloader";
