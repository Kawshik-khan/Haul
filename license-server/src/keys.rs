//! Activation key format: `HAUL-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX`.
//!
//! 29 random Crockford-base32 symbols (145 bits from the OS CSPRNG) and one Luhn mod 32
//! check symbol. The check symbol only catches typos before a request is sent; it adds no
//! security. The app has a copy of `normalize` (haul-app/src-tauri/src/license.rs):
//! keep the two the same.

use hmac::{Hmac, Mac};
use rand::{rngs::OsRng, RngCore};
use sha2::Sha256;

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const BODY: usize = 29;

fn val(c: u8) -> Option<u32> {
    ALPHABET.iter().position(|&a| a == c).map(|p| p as u32)
}

/// Luhn mod N over the Crockford alphabet: catches every single wrong symbol
/// and most swaps of two neighbours.
fn check_symbol(body: &[u8]) -> u8 {
    const N: u32 = 32;
    let mut factor = 2;
    let mut sum = 0;
    for &c in body.iter().rev() {
        let mut addend = factor * val(c).unwrap_or(0);
        factor = if factor == 2 { 1 } else { 2 };
        addend = addend / N + addend % N;
        sum += addend;
    }
    ALPHABET[((N - sum % N) % N) as usize]
}

/// A new key. The plaintext is shown once and never stored.
pub fn generate() -> String {
    let mut raw = [0u8; BODY];
    OsRng.fill_bytes(&mut raw);
    // 256 is a multiple of 32, so masking each byte to 5 bits keeps every symbol uniform
    let mut s: Vec<u8> = raw.iter().map(|b| ALPHABET[(b & 31) as usize]).collect();
    s.push(check_symbol(&s));
    let groups: Vec<&str> = s.chunks(5).map(|c| std::str::from_utf8(c).unwrap()).collect();
    format!("HAUL-{}", groups.join("-"))
}

/// Why an activation key string failed local validation before hitting the database.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyParseError {
    BadLength(usize),
    BadChars,
    BadChecksum,
}

/// Validates a key and returns either its canonical 30-symbol form or the specific reason it failed.
pub fn diagnose(input: &str) -> Result<String, KeyParseError> {
    let mut s: String = input.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect();
    if s.len() != BODY + 1 && s.starts_with("HAUL") {
        s.drain(..4);
    }
    let s: String = s
        .chars()
        .map(|c| match c {
            'O' => '0',
            'I' | 'L' => '1',
            x => x,
        })
        .collect();
    if s.len() != BODY + 1 {
        return Err(KeyParseError::BadLength(s.len()));
    }
    if !s.bytes().all(|b| val(b).is_some()) {
        return Err(KeyParseError::BadChars);
    }
    let (body, chk) = s.as_bytes().split_at(BODY);
    if check_symbol(body) != chk[0] {
        return Err(KeyParseError::BadChecksum);
    }
    Ok(s)
}

/// The canonical 30-symbol form, whatever case, dashes or look-alike letters the user typed.
/// None when it is not a well-formed key (wrong length, bad symbol, failed check symbol).
pub fn normalize(input: &str) -> Option<String> {
    diagnose(input).ok()
}

/// What the database stores: HMAC-SHA256(pepper, normalized key). A dump of the
/// database alone gives neither the keys nor a way to test guesses offline.
pub fn hash(pepper: &[u8], normalized: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(pepper).expect("hmac takes any key length");
    m.update(normalized.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// Makes `count` keys and stores their hashes. Returns (plaintext key, license id) pairs:
/// the only time the plaintext exists.
pub async fn issue(st: &crate::store::Store, pepper: &[u8], plan: &str, max_devices: i64, order_ref: Option<&str>, count: usize) -> anyhow::Result<Vec<(String, i64)>> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let k = generate();
        let norm = normalize(&k).expect("generated key is valid");
        let id = st.insert_key(&hash(pepper, &norm), plan, max_devices, order_ref).await?;
        out.push((k, id));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_typos() {
        for _ in 0..200 {
            let k = generate();
            assert_eq!(k.len(), 4 + 6 * 6);
            let n = normalize(&k).expect("own key is valid");
            assert_eq!(normalize(&k.to_lowercase().replace('-', " ")), Some(n.clone()));
            // one wrong symbol is always caught
            let mut bad = n.clone().into_bytes();
            bad[7] = if bad[7] == b'0' { b'1' } else { b'0' };
            assert_eq!(normalize(std::str::from_utf8(&bad).unwrap()), None);
        }
    }

    #[test]
    fn look_alikes() {
        let k = generate();
        let typed = k.replace('0', "O").replace('1', "l");
        assert_eq!(normalize(&typed), normalize(&k));
    }

    #[test]
    fn diagnose_reports_exact_errors() {
        let k = generate();
        assert!(diagnose(&k).is_ok());
        assert_eq!(diagnose("HAUL-ABCDE"), Err(KeyParseError::BadLength(5)));
        let norm = diagnose(&k).unwrap();
        let mut with_u = norm.clone().into_bytes();
        with_u[3] = b'U';
        assert_eq!(diagnose(std::str::from_utf8(&with_u).unwrap()), Err(KeyParseError::BadChars));
        let mut bad_chk = norm.into_bytes();
        bad_chk[0] = if bad_chk[0] == b'0' { b'1' } else { b'0' };
        assert_eq!(diagnose(std::str::from_utf8(&bad_chk).unwrap()), Err(KeyParseError::BadChecksum));
    }
}
