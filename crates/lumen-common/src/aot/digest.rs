//! SHA-256 identities of native blobs and of the source set an app was built from.

use crate::sha::{Digest, Sha256};

pub fn hash(blob: &[u8]) -> [u8; 32] {
    Sha256::digest(blob).into()
}

/// Hash the complete source set used to build an installable app.
/// Names are paths relative to the source root, with `/` separators.
pub fn hash_sources(sources: &[(&str, &[u8])]) -> Result<[u8; 32], &'static str> {
    if sources
        .iter()
        .any(|(name, _)| !super::normalized_source_path(name))
    {
        return Err("source names must be relative, normalized slash paths");
    }
    let mut sorted = sources.to_vec();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    if sorted.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err("duplicate source name");
    }
    let mut digest = Sha256::new();
    digest.update(b"LUMEN-AOT-SOURCE-SET-1");
    digest.update(&(sorted.len() as u64).to_le_bytes());
    for (name, bytes) in sorted {
        digest.update(&(name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
        digest.update(&(bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    Ok(digest.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_cache_keys_use_the_complete_input() {
        assert_eq!(
            crate::codec::hex_encode(&hash(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let a = ("src/a.cs", b"one".as_slice());
        let b = ("src/b.cs", b"two".as_slice());
        let key = hash_sources(&[a, b]).unwrap();
        assert_eq!(key, hash_sources(&[b, a]).unwrap());
        assert_ne!(key, hash_sources(&[a, (b.0, b"two\0")]).unwrap());
        assert_ne!(key, hash_sources(&[a, ("src/c.cs", b.1)]).unwrap());
        assert!(hash_sources(&[a, a]).is_err());
        assert!(hash_sources(&[("../a.cs", a.1)]).is_err());
    }
}
