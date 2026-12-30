//! yt-dlp writes its cookie jar back to the supplied path, even after an
//! inspection. Keep the selected export read-only and give each child its
//! own disposable copy outside the output and diagnostics folders.
use super::validation::validate_cookie_config;
use crate::file_checks::{ensure_no_reparse_components, is_reparse_metadata};
use crate::models::CookieConfig;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

const MAX_EXPORT_BYTES: u64 = 32 * 1024 * 1024;

pub(super) enum Cookies<'a> {
    Disabled,
    Browser(&'a str),
    Export(WorkingCopy),
}

impl<'a> Cookies<'a> {
    pub(super) async fn prepare(config: Option<&'a CookieConfig>) -> Result<Self, String> {
        let Some(config) = config.filter(|c| c.enabled) else {
            return Ok(Self::Disabled);
        };
        let Some(source) = validate_cookie_config(Some(config))? else {
            return Ok(Self::Browser(&config.browser));
        };
        let source = PathBuf::from(source);
        let copy = tokio::task::spawn_blocking(move || WorkingCopy::create(&source, &directory()?))
            .await
            .map_err(|_| "Cookie file preparation stopped unexpectedly.")??;
        Ok(Self::Export(copy))
    }

    pub(super) fn append_to(&self, args: &mut Vec<String>) {
        match self {
            Self::Disabled => {}
            Self::Browser(browser) => {
                args.extend(["--cookies-from-browser".into(), (*browser).into()])
            }
            Self::Export(copy) => {
                args.extend(["--cookies".into(), copy.path.to_string_lossy().into_owned()])
            }
        }
    }
}

fn directory() -> Result<PathBuf, String> {
    #[cfg(not(test))]
    let base = dirs::data_local_dir()
        .ok_or("Could not locate per-user application data.")?
        .join(crate::app_paths::USER_DATA_FOLDER);
    #[cfg(test)]
    let base = std::env::temp_dir().join(format!("nuclear-test-{}", std::process::id()));
    Ok(base.join("cookie-work"))
}

pub(super) struct WorkingCopy {
    file: File,
    path: PathBuf,
}

impl WorkingCopy {
    fn create(source: &Path, root: &Path) -> Result<Self, String> {
        const READ: &str = "Could not read the selected cookie export.";
        const SAVE: &str = "Could not prepare a temporary cookie file in application data.";
        let input = File::open(source).map_err(|_| READ)?;
        let metadata = input.metadata().map_err(|_| READ)?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_EXPORT_BYTES {
            return Err("Choose a nonempty cookies.txt export of at most 32 MiB.".into());
        }
        ensure_no_reparse_components(root).map_err(|_| SAVE)?;
        fs::create_dir_all(root).map_err(|_| SAVE)?;
        ensure_no_reparse_components(root).map_err(|_| SAVE)?;
        let path = root.join(format!("jar-{}.tmp", uuid::Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_TEMPORARY,
            };
            options.attributes(FILE_ATTRIBUTE_NOT_CONTENT_INDEXED | FILE_ATTRIBUTE_TEMPORARY);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|_| SAVE)?;
        let mut copy = Self { file, path };
        // Windows text editors can prepend a UTF-8 signature. The extractor
        // requires the Netscape header at byte zero. Keep the source intact.
        let mut input = BufReader::new(input);
        let mut skipped = 0;
        if input
            .fill_buf()
            .map_err(|_| READ)?
            .starts_with(b"\xef\xbb\xbf")
        {
            input.consume(3);
            skipped = 3;
        }
        let written =
            io::copy(&mut input.take(metadata.len() + 1), &mut copy.file).map_err(|_| SAVE)?;
        if written + skipped != metadata.len() {
            return Err("The cookie export changed while being read. Try again.".into());
        }
        Ok(copy)
    }
}

impl Drop for WorkingCopy {
    fn drop(&mut self) {
        // Truncate the owned handle even if another program delays deletion.
        let _ = self.file.set_len(0);
        let _ = fs::remove_file(&self.path);
    }
}

// The journal lock and startup gate exclude live workers in this profile.
// Only remove regular files with the exact name we create, never a tree.
pub(crate) fn cleanup_abandoned() -> Result<(), String> {
    cleanup_in(&directory()?).map_err(|_| "Could not clean up a temporary cookie file.".into())
}

fn cleanup_in(root: &Path) -> io::Result<()> {
    ensure_no_reparse_components(root).map_err(io::Error::other)?;
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut failure = None;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("jar-"))
            .and_then(|s| s.strip_suffix(".tmp"))
        else {
            continue;
        };
        if !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
            continue;
        }
        let metadata = entry.metadata()?;
        if metadata.is_file() && !is_reparse_metadata(&metadata) {
            if let Err(error) = fs::remove_file(entry.path()) {
                // One locked file must not prevent cleanup of other exports.
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
#[test]
fn cookie_copies_are_private_and_cleanup_only_claims_its_own_files() {
    let root = std::env::temp_dir().join(format!("nuclear-jars-{}", uuid::Uuid::new_v4()));
    let work = root.join("work");
    fs::create_dir(&root).unwrap();
    let source = root.join("export.txt");
    fs::write(&source, b"unchanged").unwrap();
    let copy = WorkingCopy::create(&source, &work).unwrap();
    let path = copy.path.clone();
    let second = WorkingCopy::create(&source, &work).unwrap();
    assert_ne!(path, second.path);
    let mut options = vec![];
    let access = Cookies::Export(copy);
    access.append_to(&mut options);
    assert_eq!(options, ["--cookies", path.to_str().unwrap()]);
    fs::write(&path, b"server response").unwrap();
    assert_eq!(fs::read(&second.path).unwrap(), b"unchanged");
    assert_eq!(fs::read(&source).unwrap(), b"unchanged");
    drop((access, second));
    assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
    let unrelated = work.join("jar-other.tmp");
    let subdir = work.join(format!("jar-{}.tmp", uuid::Uuid::new_v4()));
    fs::create_dir(&subdir).unwrap();
    fs::write(&unrelated, b"keep").unwrap();
    fs::write(&path, b"interrupted").unwrap();
    cleanup_in(&work).unwrap();
    assert!(!path.exists());
    assert!(subdir.is_dir());
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    fs::remove_dir_all(root).unwrap();
}
