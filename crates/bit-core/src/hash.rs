pub fn sha1_hex(data: &[u8]) -> String {
    sha1_smol::Sha1::from(data).digest().to_string()
}

/// A fresh random hash, the way Bit mints Version and Lane hashes: sha1 of a uuid v4 string.
pub fn random_hash() -> String {
    sha1_hex(uuid::Uuid::new_v4().to_string().as_bytes())
}

pub fn is_hash(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
