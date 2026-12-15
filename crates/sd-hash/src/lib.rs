//! File hashing exactly as the subtitle services define it.
//!
//! * OpenSubtitles **moviehash**: `file_size + sum of the little-endian u64
//!   words of the first 64 KiB + sum of the last 64 KiB`, wrapping, printed
//!   as 16 lowercase hex chars. File must be at least 128 KiB.
//! * TheSubDB hash: MD5 of `first 64 KiB ++ last 64 KiB`, hex.

use md5::{Digest, Md5};
use sd_core::{SdError, SdResult};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const CHUNK: u64 = 64 * 1024;
pub const MIN_SIZE: u64 = 2 * CHUNK;

fn read_head_tail(path: &Path) -> SdResult<(u64, Vec<u8>, Vec<u8>)> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size < MIN_SIZE {
        return Err(SdError::TooSmall {
            size,
            needed: MIN_SIZE,
        });
    }
    let mut head = vec![0u8; CHUNK as usize];
    file.read_exact(&mut head)?;
    file.seek(SeekFrom::Start(size - CHUNK))?;
    let mut tail = vec![0u8; CHUNK as usize];
    file.read_exact(&mut tail)?;
    Ok((size, head, tail))
}

/// moviehash from raw head/tail chunks (each exactly 64 KiB).
pub fn moviehash_from_chunks(size: u64, head: &[u8], tail: &[u8]) -> String {
    let mut hash: u64 = size;
    for chunk in [head, tail] {
        for word in chunk.chunks_exact(8) {
            hash = hash.wrapping_add(u64::from_le_bytes(word.try_into().unwrap()));
        }
    }
    format!("{hash:016x}")
}

/// TheSubDB hash from raw head/tail chunks.
pub fn thesubdb_hash_from_chunks(head: &[u8], tail: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(head);
    hasher.update(tail);
    format!("{:x}", hasher.finalize())
}

pub fn moviehash(path: &Path) -> SdResult<String> {
    let (size, head, tail) = read_head_tail(path)?;
    Ok(moviehash_from_chunks(size, &head, &tail))
}

pub fn thesubdb_hash(path: &Path) -> SdResult<String> {
    let (_size, head, tail) = read_head_tail(path)?;
    Ok(thesubdb_hash_from_chunks(&head, &tail))
}

/// Both hashes with a single pair of reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHashes {
    pub moviehash: String,
    pub thesubdb: String,
}

pub fn hash_file(path: &Path) -> SdResult<FileHashes> {
    let (size, head, tail) = read_head_tail(path)?;
    Ok(FileHashes {
        moviehash: moviehash_from_chunks(size, &head, &tail),
        thesubdb: thesubdb_hash_from_chunks(&head, &tail),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moviehash_known_vector_zero_file() {
        // 128 KiB of zeros: hash = file size only = 131072 = 0x20000.
        let zeros = vec![0u8; CHUNK as usize];
        assert_eq!(
            moviehash_from_chunks(MIN_SIZE, &zeros, &zeros),
            "0000000000020000"
        );
    }

    #[test]
    fn moviehash_known_vector_ones() {
        // Every u64 word = 1: 8192 words per chunk, two chunks.
        let mut chunk = vec![0u8; CHUNK as usize];
        for word in chunk.chunks_exact_mut(8) {
            word[0] = 1;
        }
        let expected = MIN_SIZE + 2 * 8192;
        assert_eq!(
            moviehash_from_chunks(MIN_SIZE, &chunk, &chunk),
            format!("{expected:016x}")
        );
    }

    #[test]
    fn thesubdb_hash_known_vector() {
        // MD5 of 128 KiB of zeros, computed independently.
        let zeros = vec![0u8; CHUNK as usize];
        let h = thesubdb_hash_from_chunks(&zeros, &zeros);
        assert_eq!(h.len(), 32);
        // MD5("") sanity via empty chunks.
        assert_eq!(
            thesubdb_hash_from_chunks(&[], &[]),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
        // MD5("abc") split across head/tail.
        assert_eq!(
            thesubdb_hash_from_chunks(b"a", b"bc"),
            "900150983cd24fb0d6963f7d28e17f72"
        );
    }

    #[test]
    fn hash_file_and_too_small() {
        let dir = std::env::temp_dir().join(format!("sd-hash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.mkv");
        std::fs::write(&small, b"tiny").unwrap();
        assert!(matches!(hash_file(&small), Err(SdError::TooSmall { .. })));
        let big = dir.join("big.mkv");
        std::fs::write(&big, vec![7u8; (MIN_SIZE + 1000) as usize]).unwrap();
        let hashes = hash_file(&big).unwrap();
        assert_eq!(hashes.moviehash.len(), 16);
        assert_eq!(hashes.thesubdb.len(), 32);
        assert_eq!(moviehash(&big).unwrap(), hashes.moviehash);
        assert_eq!(thesubdb_hash(&big).unwrap(), hashes.thesubdb);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
