//! Detect incomplete media bodies even when the stream index is intact.
//! Leave unrecognized layouts and streaming sizes to the normal probe.
use super::{simple_error, DownloadErrorInfo};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Mp4,
    Webm,
    Other,
    Incomplete,
}

pub(super) fn native_container(path: &Path, format: &str) -> Result<bool, DownloadErrorInfo> {
    let kind = File::open(path)
        .and_then(|file| {
            let size = file.metadata()?.len();
            identify(file, size)
        })
        .map_err(|error| {
            simple_error(
                "staging_failed",
                format!("Could not read the downloaded file: {error}"),
            )
        })?;
    if kind == Container::Incomplete {
        return Err(simple_error(
            "invalid_media",
            "The downloaded file is incomplete. Check the source and retry.",
        ));
    }
    Ok(matches!(
        (kind, format),
        (Container::Mp4, "mp4") | (Container::Webm, "webm")
    ) && path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(format)))
}

fn identify(file: impl Read + Seek, size: u64) -> io::Result<Container> {
    let mut reader = BufReader::with_capacity(1_024, file);
    let header = reader.fill_buf()?;
    if header.get(4..8) == Some(b"ftyp") {
        inspect_mp4(reader, size)
    } else if let Some(ebml) = header.strip_prefix(b"\x1a\x45\xdf\xa3") {
        Ok(inspect_ebml(ebml, size))
    } else {
        Ok(Container::Other)
    }
}

// MP4 box sizes include their own header. Inspect only top-level boxes
// and cap seeks even for a movie containing thousands of fragments.
fn inspect_mp4(
    mut reader: BufReader<impl Read + Seek>,
    mut remaining: u64,
) -> io::Result<Container> {
    let mut found_media = false;
    for _ in 0..16 {
        if remaining < 8 {
            break;
        }
        let mut size = [0; 4];
        let mut kind = [0; 4];
        reader.read_exact(&mut size)?;
        reader.read_exact(&mut kind)?;
        let (size, header) = match u32::from_be_bytes(size) {
            0 => (remaining, 8),
            1 if remaining < 16 => return Ok(Container::Incomplete),
            1 => {
                let mut wide = [0; 8];
                reader.read_exact(&mut wide)?;
                (u64::from_be_bytes(wide), 16)
            }
            n => (u64::from(n), 8),
        };
        if size < header || size > remaining {
            // Other trailing bytes may be tags or padding.
            if matches!(&kind, b"ftyp" | b"moov" | b"moof" | b"mdat") {
                return Ok(Container::Incomplete);
            }
            break;
        }
        found_media |= &kind == b"mdat" && size > header;
        remaining -= size;
        if remaining == 0 {
            return Ok(if found_media {
                Container::Mp4
            } else {
                Container::Incomplete
            });
        }
        let Ok(skip) = i64::try_from(size - header) else {
            break;
        };
        reader.seek_relative(skip)?;
    }
    Ok(Container::Mp4)
}

// EBML sizes exclude the marker bit. All remaining bits set means
// "unknown length" (RFC 8794 sections 4 and 6), common on live sources.
fn ebml_size(bytes: &[u8]) -> Option<(usize, u64)> {
    let width = bytes.first()?.leading_zeros() as usize + 1;
    let mut encoded = [0; 8];
    let start = encoded.len().checked_sub(width)?;
    encoded[start..].copy_from_slice(bytes.get(..width)?);
    let mask = (1u64 << (7 * width)) - 1;
    let size = u64::from_be_bytes(encoded) & mask;
    (size != mask).then_some((width, size))
}

fn inspect_ebml(bytes: &[u8], size: u64) -> Container {
    let Some((width, length)) = ebml_size(bytes) else {
        return Container::Other;
    };
    let header_end = width as u64 + length;
    if 4 + header_end > size {
        return Container::Incomplete;
    }
    let Ok(end) = usize::try_from(header_end) else {
        return Container::Other;
    };
    let Some(header) = bytes.get(width..end) else {
        return Container::Other;
    };
    // Matroska Segment immediately after the EBML header (RFC 9559 5.1).
    if let Some((n, length)) = bytes[end..]
        .strip_prefix(b"\x18\x53\x80\x67")
        .and_then(ebml_size)
    {
        if 4 + header_end + 4 + n as u64 + length > size {
            return Container::Incomplete;
        }
    }
    // The demuxer reports the same name for Matroska and WebM.
    if header.windows(7).any(|entry| entry == b"\x42\x82\x84webm") {
        Container::Webm
    } else {
        Container::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_declared_media_lengths_without_rejecting_streaming_files() {
        let inspect = |data: &[u8]| identify(io::Cursor::new(data), data.len() as u64).unwrap();
        let lead = b"\0\0\0\x0cftypisom";
        for (tail, expected) in [
            (&b"\0\0\0\x0cmdatdata"[..], Container::Mp4),
            (b"\0\0\0\0mdatdata", Container::Mp4),
            (b"\0\0\0\x0cmdatda", Container::Incomplete),
            (b"\0\0\0\x01mdat\0\0\0\0\0\0\0\x11x", Container::Mp4),
            (
                b"\0\0\0\x01mdat\0\0\0\x01\0\0\0\x11x",
                Container::Incomplete,
            ),
            (b"\0\0\0\x09mdatx\0\0\0\x12moof", Container::Incomplete),
            (b"\0\0\0\x08moov", Container::Incomplete),
        ] {
            assert_eq!(inspect(&[lead.as_slice(), tail].concat()), expected);
        }
        let webm = b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67";
        for (segment, expected) in [
            (&b"\x81x"[..], Container::Webm),
            (b"\x82x", Container::Incomplete),
            (b"\x01\xff\xff\xff\xff\xff\xff\xffx", Container::Webm),
            (b"\x01\0\0\0\0\0\0\x02x", Container::Incomplete),
        ] {
            assert_eq!(inspect(&[webm.as_slice(), segment].concat()), expected);
        }
        assert_eq!(
            inspect(b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska"),
            Container::Other
        );
        assert_eq!(inspect(b"\x1a\x45\xdf\xa3\0"), Container::Other);
    }
}
