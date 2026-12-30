// Shared by build-time packaging validation and runtime authentication so an
// accepted artifact contract cannot become unusable after installation.
use base64::prelude::{Engine as _, BASE64_STANDARD};
use minisign_verify::PublicKey;

#[cfg(test)]
pub(crate) const TEST_MINISIGN_PUBLIC_KEY: &[u8] = b"untrusted comment: minisign public key E7620F1842B4E81F\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
#[cfg(test)]
pub(crate) const TEST_TAURI_UPDATE_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkgRTc2MjBGMTg0MkI0RTgxRgpSV1FmNkxSQ0dBOWk1M21sWWVjTzRJelQ1MVRHUHB2V3VjTlNDaDFDQk0wUVRhTG43M1k3R0ZPMw==";

pub(crate) fn is_canonical_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn is_canonical_update_key_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(crate) fn parse_tauri_update_public_key(input: &str) -> Result<PublicKey, String> {
    let decoded_key = decode_tauri_base64_wrapper(input.as_bytes(), 8 * 1024)
        .map_err(|_| "The embedded Tauri update public key wrapper is invalid.".to_string())?;
    let public_key_text = std::str::from_utf8(&decoded_key)
        .map_err(|_| "The embedded update public key is not valid UTF-8.".to_string())?;
    PublicKey::decode(public_key_text)
        .map_err(|_| "The embedded update public key is invalid.".to_string())
}

pub(crate) fn decode_tauri_base64_wrapper(
    input: &[u8],
    decoded_limit: usize,
) -> Result<Vec<u8>, ()> {
    let input = input
        .strip_suffix(b"\r\n")
        .or_else(|| input.strip_suffix(b"\n"))
        .unwrap_or(input);
    if input.is_empty() || !input.len().is_multiple_of(4) {
        return Err(());
    }
    // Every complete quartet contributes three bytes, less up to two
    // padding bytes at the end. Bound the allocation before decoding.
    let padding = usize::from(input.ends_with(b"=")) + usize::from(input.ends_with(b"=="));
    let size = input.len() / 4 * 3 - padding;
    if size > decoded_limit {
        return Err(());
    }
    // STANDARD requires canonical padding and rejects nonzero trailing bits.
    let mut output = vec![0; size];
    let written = BASE64_STANDARD
        .decode_slice(input, &mut output)
        .map_err(|_| ())?;
    (written == size).then_some(output).ok_or(())
}

#[cfg(test)]
mod tests {
    use super::{decode_tauri_base64_wrapper as decode, is_canonical_sha256};

    #[test]
    fn tauri_wrapper_requires_canonical_padding_and_bounded_output() {
        for (encoded, raw) in [("Zg==", "f"), ("Zm8=", "fo"), ("Zm9v", "foo")] {
            for ending in ["", "\n", "\r\n"] {
                let wrapped = format!("{encoded}{ending}");
                assert_eq!(
                    decode(wrapped.as_bytes(), raw.len()).unwrap(),
                    raw.as_bytes()
                );
                assert!(decode(wrapped.as_bytes(), raw.len() - 1).is_err());
            }
        }
        for invalid in [
            "", "\n", "Zg", "Zg=", "Zg===", "Zh==", "Zm9=", "Zg==\n\n", "Zg==\r", "Zm 8",
            "Zg==Zg==", "____",
        ] {
            assert!(decode(invalid.as_bytes(), 100).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn sidecar_digest_policy_rejects_noncanonical_case() {
        assert!(is_canonical_sha256(&"a".repeat(64)));
        assert!(!is_canonical_sha256(&"A".repeat(64)));
    }
}
