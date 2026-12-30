use super::MAX_ENCRYPTED_JOURNAL_BYTES;
use crate::app_error::AppError;
use crate::bounded_read::{read_bounded, BoundedReadError};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::Path;

pub(super) fn read_encrypted_journal<R: Read>(reader: &mut R) -> Result<Vec<u8>, AppError> {
    match read_bounded(reader, MAX_ENCRYPTED_JOURNAL_BYTES) {
        Ok(bytes) => Ok(bytes),
        Err(BoundedReadError::LimitExceeded) => Err(journal_too_large()),
        Err(BoundedReadError::Io(_)) => Err(AppError::internal(
            "Could not read the application journal.",
        )),
        Err(BoundedReadError::InvalidLimit) => Err(AppError::internal(
            "The application journal read limit was invalid.",
        )),
    }
}

pub(super) fn journal_too_large() -> AppError {
    AppError::new(
        "journal_too_large",
        "The saved application state is too large to load safely. The existing journal was preserved.",
    )
}

pub(super) fn acquire_journal_lock(journal_path: &Path) -> Result<fs::File, AppError> {
    let parent = journal_path
        .parent()
        .ok_or_else(|| AppError::internal("Journal path did not have a parent folder."))?;
    fs::create_dir_all(parent).map_err(|error| {
        AppError::internal("Could not create the application data folder.")
            .with_detail(error.kind().to_string())
    })?;
    let lock_path = journal_path.with_extension("lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let lock_error = || {
        AppError::new(
            "journal_lock_failed",
            "Could not lock the application data. Check that its folder is writable.",
        )
    };
    let lock = options.open(lock_path).map_err(|error| {
        if crate::file_checks::is_sharing_conflict(&error) {
            return AppError::new(
                "already_running",
                "Another Nuclear Downloader instance is already using this application data.",
            )
            .retryable(true);
        }
        lock_error().with_detail(error.kind().to_string())
    })?;
    let metadata = lock.metadata().map_err(|_| lock_error())?;
    if !metadata.is_file() || crate::file_checks::is_reparse_metadata(&metadata) {
        return Err(lock_error());
    }
    Ok(lock)
}

#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB;

/// Own the allocation handed out by DPAPI. Read it in place while writing
/// the journal or decoding JSON, then release it with its original allocator.
#[cfg(windows)]
pub(super) struct DpapiBytes(CRYPT_INTEGER_BLOB);

#[cfg(windows)]
impl AsRef<[u8]> for DpapiBytes {
    fn as_ref(&self) -> &[u8] {
        if self.0.cbData == 0 {
            return &[];
        }
        // SAFETY: Only a successful DPAPI call creates this owner. For a
        // nonempty result the pointer is checked and valid for cbData bytes.
        // The borrow ends before Drop frees the allocation.
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }
}

#[cfg(windows)]
impl Drop for DpapiBytes {
    fn drop(&mut self) {
        // SAFETY: DPAPI transfers one LocalAlloc buffer to this unique owner.
        // LocalFree also accepts a null pointer for an empty result.
        unsafe { windows_sys::Win32::Foundation::LocalFree(self.0.pbData.cast()) };
    }
}

#[cfg(windows)]
pub(super) fn protect_for_current_user(plaintext: &[u8]) -> Result<DpapiBytes, AppError> {
    crypt_protect(plaintext, false)
}

#[cfg(windows)]
pub(super) fn unprotect_for_current_user(ciphertext: &[u8]) -> Result<DpapiBytes, AppError> {
    crypt_protect(ciphertext, true)
}

#[cfg(windows)]
fn crypt_protect(input: &[u8], decrypt: bool) -> Result<DpapiBytes, AppError> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::ERROR_INVALID_DATA;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN,
    };

    let size = u32::try_from(input.len())
        .map_err(|_| AppError::internal("Journal data exceeded the supported size."))?;
    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: size,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut output_blob = CRYPT_INTEGER_BLOB::default();
    // SAFETY: The SDK uses a mutable pointer for both blob directions. These
    // calls only read the borrowed input and fill a separate output record.
    // Neither pointer is retained beyond this synchronous call.
    let ok = unsafe {
        if decrypt {
            CryptUnprotectData(
                &input_blob,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output_blob,
            )
        } else {
            CryptProtectData(
                &input_blob,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output_blob,
            )
        }
    };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        if decrypt && error.raw_os_error() == Some(ERROR_INVALID_DATA as i32) {
            return Err(AppError::new(
                "journal_corrupt",
                "The application journal could not be decrypted because it is corrupt.",
            ));
        }
        return Err(AppError::new(
            "journal_crypto_failed",
            if decrypt {
                "Windows could not decrypt the application journal."
            } else {
                "Windows could not protect the application journal."
            },
        )
        .with_detail(error.kind().to_string()));
    }

    let output = DpapiBytes(output_blob);
    if (output.0.pbData.is_null() && output.0.cbData != 0)
        || output.0.cbData as usize > isize::MAX as usize
    {
        return Err(AppError::internal("Windows returned invalid journal data."));
    }
    Ok(output)
}

#[cfg(not(windows))]
pub(super) fn protect_for_current_user(_plaintext: &[u8]) -> Result<Vec<u8>, AppError> {
    Err(AppError::new(
        "unsupported_platform",
        "Encrypted queue persistence is supported only on Windows.",
    ))
}

#[cfg(not(windows))]
pub(super) fn unprotect_for_current_user(_ciphertext: &[u8]) -> Result<Vec<u8>, AppError> {
    Err(AppError::new(
        "unsupported_platform",
        "Encrypted queue persistence is supported only on Windows.",
    ))
}
