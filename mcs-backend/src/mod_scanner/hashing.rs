use std::path::Path;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Hashing (canonical implementation, reused by `api_mods`)
// ---------------------------------------------------------------------------

/// Every hash a provider may index, computed in a single pass over the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModHashes {
    pub sha1: String,
    pub sha256: String,
    pub sha512: String,
    pub murmur2: u32,
}

impl ModHashes {
    /// Whether the row carries a real (non-default) hash. A failed hash read is
    /// stored as the default value and must never be used as an identity.
    pub fn is_valid(&self) -> bool {
        !self.sha512.is_empty()
    }
}

/// Stream only SHA-512 over a file using a fixed 64 KiB buffer (zero large
/// heap allocations). Used to verify already-cached mods and during diagnosis.
pub fn hash_file_sha512(path: &Path) -> std::io::Result<String> {
    use sha2::Digest as _;
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() { return Err(std::io::Error::other("not a regular mod file")); }
    let mut hasher = sha2::Sha512::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Hash a file on disk with every algorithm a provider can look up.
pub fn hash_file(path: &Path) -> std::io::Result<ModHashes> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() { return Err(std::io::Error::other("not a regular mod file")); }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(hash_bytes(&bytes))
}

/// Hash bytes already held in memory (used by the asset store and tests).
pub fn hash_bytes(bytes: &[u8]) -> ModHashes {
    use sha1::Digest as _;
    ModHashes {
        sha1: hex(&sha1::Sha1::digest(bytes)),
        sha256: hex(&sha2::Sha256::digest(bytes)),
        sha512: hex(&sha2::Sha512::digest(bytes)),
        murmur2: curseforge_fingerprint(bytes),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit((byte >> 4) as u32, 16).unwrap());
        out.push(char::from_digit((byte & 0x0f) as u32, 16).unwrap());
    }
    out
}

/// The CurseForge fingerprint: MurmurHash2 (32-bit, seed 1) over the file bytes
/// after removing the UTF-8 BOM and every ASCII whitespace byte.
pub fn curseforge_fingerprint(bytes: &[u8]) -> u32 {
    let start = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
    let filtered: Vec<u8> = bytes[start..]
        .iter()
        .copied()
        .filter(|byte| !matches!(byte, 0x09 | 0x0A | 0x0D | 0x20))
        .collect();
    murmur2_32(&filtered)
}

/// MurmurHash2 32-bit (seed 1), the exact function CurseForge fingerprints with.
pub fn murmur2_32(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1_e995;
    const R: u32 = 24;
    const SEED: u32 = 1;
    let len = data.len();
    let mut hash: u32 = SEED ^ (len as u32);
    let mut index = 0;
    while index + 4 <= len {
        let mut k = u32::from_le_bytes([
            data[index],
            data[index + 1],
            data[index + 2],
            data[index + 3],
        ]);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        hash = hash.wrapping_mul(M);
        hash ^= k;
        index += 4;
    }
    let remainder = len - index;
    if remainder == 3 {
        hash ^= (data[index + 2] as u32) << 16;
    }
    if remainder >= 2 {
        hash ^= (data[index + 1] as u32) << 8;
    }
    if remainder >= 1 {
        hash ^= data[index] as u32;
        hash = hash.wrapping_mul(M);
    }
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(M);
    hash ^= hash >> 15;
    hash
}

