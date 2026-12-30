//! Bound plaintext while encoding, including the expansion of JSON escapes.
use super::{journal_too_large, AppError, PersistentJournal, MAX_DECRYPTED_JOURNAL_BYTES};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

// Version 2 is a storage envelope only. The records, retention policy,
// IPC payloads and plaintext limit are identical to version 1. Older readers
// recognize the version and preserve the journal instead of quarantining it.
const PACKED_VERSION: u32 = 2;
const MIN_PACKED_BYTES: usize = 32 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Packed<'a> {
    schema_version: u32,
    json_bytes: usize,
    zlib: &'a str,
}

pub(super) fn serialize_journal(journal: &PersistentJournal) -> Result<Vec<u8>, AppError> {
    // A typical row or attempt is about 450 bytes. Use a power of two so
    // doubling the buffer cannot grow past the 32 MiB plaintext limit.
    let records = journal.queue.len() + journal.operations.len();
    let capacity = (records.max(1) * 512)
        .next_power_of_two()
        .min(MAX_DECRYPTED_JOURNAL_BYTES);
    let mut buffer = JournalBytes(Vec::with_capacity(capacity));
    serde_json::to_writer(&mut buffer, journal).map_err(|error| {
        if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
            journal_too_large()
        } else {
            AppError::internal("Could not serialize the application journal.")
        }
    })?;
    let json = buffer.0;
    Ok(pack(&json).unwrap_or(json))
}

// The existing DPAPI boundary still covers the entire document. Only use
// compression if the stream fits in half the input space, leaving room for
// base64 and a useful saving. Otherwise retain the original representation.
fn pack(json: &[u8]) -> Option<Vec<u8>> {
    if json.len() < MIN_PACKED_BYTES {
        return None;
    }
    let mut encoded = vec![0; json.len() / 2];
    // Level 2 reduces repeated paths and IDs in large active queues
    // without paying for the slower search at higher levels.
    let mut compressor = Compress::new(Compression::new(2), true);
    let status = compressor
        .compress(json, &mut encoded, FlushCompress::Finish)
        .ok()?;
    if status != Status::StreamEnd || compressor.total_in() != json.len() as u64 {
        return None;
    }
    encoded.truncate(compressor.total_out() as usize);
    serde_json::to_vec(&Packed {
        schema_version: PACKED_VERSION,
        json_bytes: json.len(),
        zlib: &BASE64_STANDARD.encode(encoded),
    })
    .ok()
}

impl Packed<'_> {
    fn unpack(&self) -> Result<Vec<u8>, AppError> {
        if self.json_bytes > MAX_DECRYPTED_JOURNAL_BYTES {
            return Err(journal_too_large());
        }
        let corrupt = || {
            AppError::new(
                "journal_corrupt",
                "The compressed application journal is corrupt.",
            )
        };
        let encoded = BASE64_STANDARD.decode(self.zlib).map_err(|_| corrupt())?;
        // One spare byte distinguishes exact output from a truncated stream.
        let mut json = vec![0; self.json_bytes + 1];
        let mut decoder = Decompress::new(true);
        let status = decoder
            .decompress(&encoded, &mut json, FlushDecompress::Finish)
            .map_err(|_| corrupt())?;
        if status != Status::StreamEnd
            || decoder.total_in() != encoded.len() as u64
            || decoder.total_out() != self.json_bytes as u64
        {
            return Err(corrupt());
        }
        json.truncate(self.json_bytes);
        Ok(json)
    }
}

pub(super) fn deserialize_journal(bytes: &[u8]) -> Result<PersistentJournal, AppError> {
    if bytes.len() > MAX_DECRYPTED_JOURNAL_BYTES {
        return Err(journal_too_large());
    }
    let unpacked;
    let json = match serde_json::from_slice::<Packed<'_>>(bytes) {
        Ok(packed) if packed.schema_version == PACKED_VERSION => {
            unpacked = packed.unpack()?;
            unpacked.as_slice()
        }
        _ => bytes,
    };
    match serde_json::from_slice(json) {
        Ok(journal) => Ok(journal),
        Err(_) => {
            super::validate_serialized_schema(json)?;
            Err(AppError::new(
                "journal_corrupt",
                "The application journal is corrupt.",
            ))
        }
    }
}

struct JournalBytes(Vec<u8>);

impl Write for JournalBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > MAX_DECRYPTED_JOURNAL_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn packed_journal_requires_one_complete_bounded_stream() {
    let input = vec![b'a'; MIN_PACKED_BYTES];
    let encoded = pack(&input).unwrap();
    let mut packed: Packed<'_> = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(packed.unpack().unwrap(), input);
    packed.json_bytes = MAX_DECRYPTED_JOURNAL_BYTES + 1;
    assert_eq!(packed.unpack().unwrap_err().code, "journal_too_large");
    for size in [input.len() - 1, input.len() + 1] {
        packed.json_bytes = size;
        assert_eq!(packed.unpack().unwrap_err().code, "journal_corrupt");
    }
    packed.json_bytes = input.len();
    let mut bytes = BASE64_STANDARD.decode(packed.zlib).unwrap();
    bytes.push(0);
    for end in [bytes.len(), bytes.len() - 2] {
        let invalid = BASE64_STANDARD.encode(&bytes[..end]);
        let bad = Packed {
            zlib: &invalid,
            ..packed
        };
        assert_eq!(bad.unpack().unwrap_err().code, "journal_corrupt");
    }
}
