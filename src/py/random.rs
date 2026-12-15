//! uuid and tempfile name randomness, on the system's random source (`getrandom`, as `os.urandom`).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// tempfile's `_RandomNameSequence.characters`.
const NAME_CHARACTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";

/// Fills `buf` with random bytes. The system's source is used; should it fail (no such source on the
/// system), the bytes come from std's randomly keyed hasher with a counter, so a name is still unlikely
/// to repeat.
fn fill_random(buf: &mut [u8]) {
    if getrandom::fill(buf).is_ok() {
        return;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for chunk in buf.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        let bytes = hasher.finish().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

/// The 16 bytes of a version 4 UUID (RFC 4122 variant).
fn uuid4_bytes() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes
}

/// str(uuid.uuid4()): 8-4-4-4-12 lower-case hex
pub fn uuid4() -> String {
    let hex = hex_of(&uuid4_bytes());
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// uuid.uuid4().hex: 32 hex digits
pub fn uuid4_hex() -> String {
    hex_of(&uuid4_bytes())
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// tempfile's name part: a-z, 0-9, `_` (each character drawn evenly from the 37)
pub fn random_name(len: usize) -> String {
    // The largest multiple of 37 a byte can hold: bytes at or above it are drawn again, so that every
    // character is as likely as the others (as `random.choice`).
    let limit = (256 / NAME_CHARACTERS.len() * NAME_CHARACTERS.len()) as u8;
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        fill_random(&mut buf);
        for &b in buf.iter().filter(|&&b| b < limit) {
            if out.len() == len {
                break;
            }
            out.push(char::from(
                NAME_CHARACTERS[usize::from(b) % NAME_CHARACTERS.len()],
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid4_has_python_shape() {
        let id = uuid4();
        assert_eq!(id.len(), 36);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
        assert!(id
            .chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c)));
        assert_ne!(uuid4(), uuid4());
    }

    #[test]
    fn uuid4_hex_is_32_digits() {
        let hex = uuid4_hex();
        assert_eq!(hex.len(), 32);
        assert_eq!(&hex[12..13], "4");
        assert!(hex
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn random_name_uses_tempfile_characters() {
        let name = random_name(200);
        assert_eq!(name.len(), 200);
        assert!(name.bytes().all(|b| NAME_CHARACTERS.contains(&b)));
        assert_eq!(random_name(0), "");
        assert_ne!(random_name(8), random_name(8));
    }
}
