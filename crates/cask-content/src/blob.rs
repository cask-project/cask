//! The content-addressed blob store (whitepaper section 4.4).
//!
//! Blobs live at `<root>/blobs/sha256/<hex>`. A write streams into a temp file under
//! `<root>/tmp/`, hashes it as it goes, and renames it into place only when the digest
//! matches. A blob is never visible under its final name until it is verified, and a
//! failed or interrupted write leaves nothing at the final path. Blobs are immutable.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

/// Errors from the blob store.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// The content does not hash to the digest it was expected to have.
    #[error("digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch {
        /// The digest the caller expected.
        expected: Sha256Digest,
        /// The digest of the content that was written.
        actual: Sha256Digest,
    },
    /// No blob with this digest is stored.
    #[error("blob {0} not found")]
    NotFound(Sha256Digest),
    /// A file operation failed.
    #[error("{op} {path}: {source}")]
    Io {
        /// The operation that failed.
        op: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

fn io_err(op: &'static str, path: &Path, source: io::Error) -> BlobError {
    BlobError::Io {
        op,
        path: path.to_path_buf(),
        source,
    }
}

/// A content-addressed store rooted at a directory.
#[derive(Clone, Debug)]
pub struct BlobStore {
    root: PathBuf,
}

/// Temp-file names are unique per process and call, so concurrent writers never collide.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl BlobStore {
    /// Opens (creating if needed) a store under `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, BlobError> {
        let root = root.into();
        for dir in [root.join("blobs/sha256"), root.join("tmp")] {
            fs::create_dir_all(&dir).map_err(|e| io_err("create", &dir, e))?;
        }
        Ok(Self { root })
    }

    /// The store's root directory. Blobs live under it, and so can other data, such as the build cache.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The final path of a blob, whether or not it exists.
    pub fn blob_path(&self, digest: &Sha256Digest) -> PathBuf {
        let hex: String = digest
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        self.root.join("blobs/sha256").join(hex)
    }

    /// Whether a blob with this digest is stored.
    pub fn contains(&self, digest: &Sha256Digest) -> bool {
        self.blob_path(digest).is_file()
    }

    /// Streams `reader` into the store, and returns its digest. The content is stored
    /// only if `expected` matches it. Pass `None` to accept any content.
    pub fn write_verified(
        &self,
        mut reader: impl Read,
        expected: Option<&Sha256Digest>,
    ) -> Result<Sha256Digest, BlobError> {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = self
            .root
            .join("tmp")
            .join(format!("write-{}-{n}", std::process::id()));
        let mut file = File::create(&temp).map_err(|e| io_err("create", &temp, e))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let copy = (|| -> Result<(), BlobError> {
            loop {
                let read = reader
                    .read(&mut buf)
                    .map_err(|e| io_err("read", &temp, e))?;
                if read == 0 {
                    break;
                }
                hasher.update(&buf[..read]);
                file.write_all(&buf[..read])
                    .map_err(|e| io_err("write", &temp, e))?;
            }
            file.sync_all().map_err(|e| io_err("sync", &temp, e))
        })();
        drop(file);
        if let Err(e) = copy {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }

        let actual = Sha256Digest::from_bytes(hasher.finalize().into());
        if let Some(expected) = expected {
            if *expected != actual {
                let _ = fs::remove_file(&temp);
                return Err(BlobError::DigestMismatch {
                    expected: *expected,
                    actual,
                });
            }
        }

        let dest = self.blob_path(&actual);
        // Renaming over an existing blob replaces it with identical content, so this is safe.
        fs::rename(&temp, &dest).map_err(|e| {
            let _ = fs::remove_file(&temp);
            io_err("rename", &dest, e)
        })?;
        Ok(actual)
    }

    /// Opens a stored blob for reading.
    pub fn open_blob(&self, digest: &Sha256Digest) -> Result<File, BlobError> {
        let path = self.blob_path(digest);
        File::open(&path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => BlobError::NotFound(*digest),
            _ => io_err("open", &path, e),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn digest_of(data: &[u8]) -> Sha256Digest {
        Sha256Digest::from_bytes(Sha256::digest(data).into())
    }

    #[test]
    fn verified_write_is_visible_and_readable() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path()).unwrap();
        let data = b"hello blob";
        let want = digest_of(data);
        let got = store.write_verified(&data[..], Some(&want)).unwrap();
        assert_eq!(got, want);
        assert!(store.contains(&want));
        let mut back = Vec::new();
        store
            .open_blob(&want)
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn mismatch_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path()).unwrap();
        let wrong = digest_of(b"something else");
        let err = store
            .write_verified(&b"actual content"[..], Some(&wrong))
            .unwrap_err();
        assert!(matches!(err, BlobError::DigestMismatch { .. }), "{err:?}");
        assert!(!store.contains(&wrong));
        assert!(!store.blob_path(&digest_of(b"actual content")).exists());
        let leftovers = fs::read_dir(dir.path().join("tmp")).unwrap().count();
        assert_eq!(leftovers, 0, "the temp file must be removed");
    }

    #[test]
    fn missing_blob_reports_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path()).unwrap();
        let err = store.open_blob(&digest_of(b"absent")).unwrap_err();
        assert!(matches!(err, BlobError::NotFound(_)), "{err:?}");
    }

    #[test]
    fn concurrent_writers_of_the_same_digest_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(BlobStore::open(dir.path()).unwrap());
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let want = digest_of(&data);
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let store = Arc::clone(&store);
                let data = data.clone();
                thread::spawn(move || store.write_verified(&data[..], Some(&want)))
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap().unwrap(), want);
        }
        assert!(store.contains(&want));
    }

    #[test]
    fn unverified_write_takes_its_own_digest() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path()).unwrap();
        let got = store.write_verified(&b"no expectation"[..], None).unwrap();
        assert_eq!(got, digest_of(b"no expectation"));
    }
}
