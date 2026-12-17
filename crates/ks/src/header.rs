//! Pre-decryption check of an entry's `age` header: the file must be a binary
//! (non-armored) age v1 file with exactly one recipient stanza of a known
//! type. The vault format is a single `mlkem768x25519` (hybrid ML-KEM-768 +
//! X25519) stanza; a single `X25519` stanza is the legacy pre-migration
//! format, accepted only as `ks rekey` input.
//!
//! Unknown stanza tags (e.g. grease stanzas that `age` itself emits) are
//! tolerated, but every other native recipient tag — `scrypt`, `ssh-*`,
//! `p256tag*`, `mlkem768p256tag*` — is rejected outright so a planted
//! passphrase or foreign-recipient file can never reach decryption logic.
//! Armored text, malformed headers, stanza floods, duplicates and mixed
//! recipient sets are [`Error::Corrupt`].

use std::path::Path;

use crate::{Error, Result};

const MAGIC: &[u8] = b"age-encryption.org/v1";

/// The single recipient type a header check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// One `mlkem768x25519` stanza — the current vault format.
    Pq,
    /// One `X25519` stanza — the legacy format, `ks rekey` input only.
    Legacy,
}

/// Native recipient tags that are never vault content.
const REJECTED: &[&[u8]] = &[
    b"scrypt",
    b"ssh-rsa",
    b"ssh-ed25519",
    b"p256tag",
    b"p256tagv2",
    b"mlkem768p256tag",
    b"mlkem768p256tagv2",
];

/// Checks the header of `bytes` (a whole file already size-checked).
///
/// # Errors
///
/// [`Error::Corrupt`] for anything that is not a binary v1 file with exactly
/// one `mlkem768x25519` or `X25519` stanza.
pub(crate) fn check_entry_header(bytes: &[u8], path: &Path) -> Result<Format> {
    let corrupt = || Error::Corrupt {
        path: path.to_path_buf(),
        reason: "not a single-recipient age file",
    };
    let rest = bytes.strip_prefix(MAGIC).ok_or_else(corrupt)?;
    let rest = rest.strip_prefix(b"\n").ok_or_else(corrupt)?;

    let mut stanzas = 0u32;
    let mut known = 0u32;
    let mut known_body = 0u32;
    let mut format = None;
    let mut in_known = false;
    let mut empty_terminated = false;
    let mut footer_seen = false;
    for line in rest.split(|&b| b == b'\n') {
        if line.starts_with(b"---") {
            footer_seen = true;
            break;
        }
        if let Some(header) = line.strip_prefix(b"-> ") {
            stanzas += 1;
            if stanzas > 64 {
                return Err(corrupt());
            }
            let tag = header.split(|&b| b == b' ').next().unwrap_or_default();
            if REJECTED.contains(&tag) {
                return Err(corrupt());
            }
            let fmt = if tag == b"mlkem768x25519" {
                Some(Format::Pq)
            } else if tag == b"X25519" {
                Some(Format::Legacy)
            } else {
                None
            };
            in_known = fmt.is_some();
            if let Some(fmt) = fmt {
                known += 1;
                format = Some(fmt);
            }
            empty_terminated = false;
        } else if line.is_empty() {
            // One empty line may terminate a stanza's body (age emits grease
            // stanzas with empty bodies and trailing empty lines).
            if stanzas == 0 || empty_terminated {
                return Err(corrupt());
            }
            empty_terminated = true;
        } else {
            // Stanza body lines are base64 and come after a stanza header.
            if stanzas == 0
                || empty_terminated
                || line.len() > 64
                || !line
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/' || *b == b'=')
            {
                return Err(corrupt());
            }
            if in_known {
                known_body += 1;
            }
        }
    }
    if !footer_seen || known != 1 || known_body == 0 {
        return Err(corrupt());
    }
    format.ok_or_else(corrupt)
}

#[cfg(test)]
mod tests {
    #![allow(
        deprecated,
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        clippy::missing_assert_message,
        clippy::let_underscore_must_use,
        clippy::items_after_statements,
        clippy::shadow_unrelated,
        clippy::indexing_slicing,
        clippy::needless_collect,
        reason = "unit tests may panic on fixture setup, use terse assertions and generate legacy X25519 recipients"
    )]
    use super::*;

    const P: &str = "x.age";

    fn check(bytes: &[u8]) -> Result<Format> {
        check_entry_header(bytes, Path::new(P))
    }

    fn encrypt_to(recipient: &dyn age::Recipient) -> Vec<u8> {
        let encryptor = age::Encryptor::with_recipients(core::iter::once(recipient)).unwrap();
        let mut out = Vec::new();
        let mut w = encryptor.wrap_output(&mut out).unwrap();
        use std::io::Write as _;
        w.write_all(b"hi").unwrap();
        w.finish().unwrap();
        out
    }

    #[test]
    fn grease_stanzas_are_tolerated() {
        assert_eq!(
            check(b"age-encryption.org/v1\n-> mlkem768x25519 arg\nYWJj\n-> CXP4-grease x\nYWJj\n--- m\n").unwrap(),
            Format::Pq
        );
    }

    #[test]
    fn single_pq_ok() {
        // Real file produced by age to a random pq recipient.
        let id = age::pq::Identity::generate();
        let recipient = id.to_public();
        assert_eq!(check(&encrypt_to(&recipient)).unwrap(), Format::Pq);
    }

    #[test]
    fn single_x25519_is_legacy() {
        // Real legacy file produced by age to a random X25519 recipient.
        let id = age::x25519::Identity::generate();
        let recipient = id.to_public();
        assert_eq!(check(&encrypt_to(&recipient)).unwrap(), Format::Legacy);
    }

    #[test]
    fn rejects_stanza_overflow_and_terminated() {
        // >64 stanzas -> corrupt
        let mut many = b"age-encryption.org/v1\n".to_vec();
        for _ in 0..65 {
            many.extend_from_slice(b"-> grease x\nQQ\n");
        }
        many.extend_from_slice(b"-> mlkem768x25519 a\nYWJj\n--- m\n");
        assert!(check(&many).is_err());
        // a body line followed by a blank line terminates the header;
        // anything after it must reject
        let terminated =
            b"age-encryption.org/v1\n-> mlkem768x25519 a\nYWJj\n\n-> mlkem768x25519 b\n--- m\n"
                .to_vec();
        assert!(check(&terminated).is_err());
    }

    #[test]
    fn rejects_everything_else() {
        let base =
            b"age-encryption.org/v1\n-> mlkem768x25519 abcdef\nYWJj\n--- mac\npayload".to_vec();
        assert_eq!(check(&base).unwrap(), Format::Pq);
        for bytes in [
            b"-----BEGIN AGE ENCRYPTED FILE-----\nage-encryption.org/v1\n".to_vec(),
            b"age-encryption.org/v1\n--- mac\n".to_vec(),
            b"age-encryption.org/v1\n-> scrypt abc\nYWJj\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> ssh-ed25519 a b\nYWJj\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> ssh-rsa a\nYWJj\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> p256tagv2 a\nYWJj\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> mlkem768p256tagv2 a\nYWJj\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> mlkem768x25519 a\nYWJj\n-> mlkem768x25519 b\nYWJj\n--- m\n"
                .to_vec(),
            b"age-encryption.org/v1\n-> mlkem768x25519 a\nYWJj\n-> X25519 b\nYWJj\n--- m\n"
                .to_vec(),
            b"age-encryption.org/v1\n-> mlkem768x25519 a\nnot base64!\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> mlkem768x25519 a\n--- m\n".to_vec(),
            b"age-encryption.org/v1\n-> mlkem768x25519 a\nYWJj".to_vec(),
            b"age-encryption.org/v1\n-> scrypt a\nYWJj\n-> mlkem768x25519 b\nYWJj\n--- m\n"
                .to_vec(),
            b"garbage".to_vec(),
            Vec::new(),
        ] {
            assert!(check(&bytes).is_err(), "{bytes:?}");
        }
    }
}
