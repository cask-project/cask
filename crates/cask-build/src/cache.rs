//! The build cache and layer application (whitepaper section 4.5).
//!
//! Each COPY and RUN step has a key: the digest of everything built before it, its
//! instruction text, and an extra input. For COPY the extra input is the digest of the source
//! files. For RUN it is the environment. The cache maps a key to what the step produced: a
//! stored layer, or nothing if the step changed no files. On a hit the layer is applied to the
//! working tree and the step does not run. Whiteouts in a layer delete the entries they name.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

/// What a cached step produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheEntry {
    /// The step wrote this layer.
    Layer(Sha256Digest),
    /// The step changed no files, so it has no layer.
    NoChange,
}

/// The cache key for a step: the digest of the parent state, the instruction text and the
/// extra input.
pub fn step_key(parent: &Sha256Digest, instruction: &str, extra: &str) -> Sha256Digest {
    let input = format!("{parent}\n{instruction}\n{extra}");
    Sha256Digest::from_bytes(Sha256::digest(input.as_bytes()).into())
}

/// A file-backed map from step keys to cache entries, under a directory.
#[derive(Clone, Debug)]
pub struct LayerCache {
    dir: PathBuf,
}

impl LayerCache {
    /// Opens (creating if needed) the cache under `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self, key: &Sha256Digest) -> PathBuf {
        self.dir.join(key.to_string().replace(':', "-"))
    }

    /// The entry stored for a key, if any.
    pub fn get(&self, key: &Sha256Digest) -> Option<CacheEntry> {
        let text = fs::read_to_string(self.path(key)).ok()?;
        let text = text.trim();
        if text == "none" {
            return Some(CacheEntry::NoChange);
        }
        text.parse().ok().map(CacheEntry::Layer)
    }

    /// Records the entry for a key.
    pub fn put(&self, key: &Sha256Digest, entry: &CacheEntry) -> io::Result<()> {
        let text = match entry {
            CacheEntry::Layer(digest) => digest.to_string(),
            CacheEntry::NoChange => "none".to_string(),
        };
        fs::write(self.path(key), text)
    }
}

/// Applies an uncompressed layer tar to a directory. A `.wh.<name>` entry removes `<name>`,
/// and every other entry is extracted over what is there.
pub fn apply_layer(mut tar_bytes: impl Read, root: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(&mut tar_bytes);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(hidden) = name.strip_prefix(".wh.") {
            let target = root
                .join(path.parent().unwrap_or(Path::new("")))
                .join(hidden);
            if target.is_dir() && !target.is_symlink() {
                fs::remove_dir_all(&target)?;
            } else if target.exists() || target.is_symlink() {
                fs::remove_file(&target)?;
            }
            continue;
        }
        entry.unpack_in(root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_depend_on_all_three_inputs() {
        let p = Sha256Digest::from_bytes([1; 32]);
        let q = Sha256Digest::from_bytes([2; 32]);
        assert_ne!(step_key(&p, "COPY a b", ""), step_key(&q, "COPY a b", ""));
        assert_ne!(step_key(&p, "COPY a b", ""), step_key(&p, "COPY a c", ""));
        assert_ne!(step_key(&p, "COPY a b", "x"), step_key(&p, "COPY a b", "y"));
        assert_eq!(step_key(&p, "RUN x", ""), step_key(&p, "RUN x", ""));
    }

    #[test]
    fn cache_round_trips_a_layer_and_a_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let cache = LayerCache::open(dir.path()).unwrap();
        let key = Sha256Digest::from_bytes([3; 32]);
        let other = Sha256Digest::from_bytes([5; 32]);
        let layer = Sha256Digest::from_bytes([4; 32]);
        assert_eq!(cache.get(&key), None);
        cache.put(&key, &CacheEntry::Layer(layer)).unwrap();
        assert_eq!(cache.get(&key), Some(CacheEntry::Layer(layer)));
        cache.put(&other, &CacheEntry::NoChange).unwrap();
        assert_eq!(cache.get(&other), Some(CacheEntry::NoChange));
    }

    #[test]
    fn apply_layer_extracts_files_and_honours_whiteouts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("gone.txt"), "old").unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        let data = b"new";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "sub/file.txt", &data[..])
            .unwrap();
        let mut wh = tar::Header::new_gnu();
        wh.set_size(0);
        wh.set_mode(0o644);
        wh.set_cksum();
        builder
            .append_data(&mut wh, ".wh.gone.txt", std::io::empty())
            .unwrap();
        let tar = builder.into_inner().unwrap();

        apply_layer(&tar[..], root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("sub/file.txt")).unwrap(),
            "new"
        );
        assert!(
            !root.join("gone.txt").exists(),
            "the whiteout must delete the file"
        );
    }
}
