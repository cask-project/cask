//! Tags: named references to image manifests in the content store (whitepaper section 4.8).
//!
//! A reference is `name[:tag]`. Each tag is a small file under `refs/` in the store root,
//! holding the digest of the image's manifest. Writes go through a temp file and a rename,
//! so a reader sees the old digest or the new one, never a partial file.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use cask_core::Sha256Digest;

/// Errors from tag operations.
#[derive(Debug, thiserror::Error)]
pub enum RefError {
    /// The reference does not match the name and tag rules.
    #[error(
        "invalid reference {0:?}: the name is lowercase letters, digits, '.', '_', '-' and '/'; the tag is letters, digits, '.', '_', '-'"
    )]
    Invalid(String),
    /// A tag file could not be read or written.
    #[error("{op} {path}: {source}")]
    Io {
        /// The operation that failed.
        op: &'static str,
        /// The file involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// A tag file does not hold a digest.
    #[error("tag file {0} is corrupt")]
    Corrupt(PathBuf),
}

/// A parsed `name:tag` reference. A missing tag means `latest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The repository name, such as `app` or `team/app`.
    pub name: String,
    /// The tag, such as `latest`.
    pub tag: String,
}

impl Reference {
    /// Parses `name` or `name:tag`.
    pub fn parse(text: &str) -> Result<Self, RefError> {
        let invalid = || RefError::Invalid(text.to_string());
        let (name, tag) = match text.rsplit_once(':') {
            Some((name, tag)) if !name.is_empty() => (name, tag),
            Some(_) => return Err(invalid()),
            None => (text, "latest"),
        };
        let name_ok = !name.is_empty()
            && !name.starts_with('/')
            && !name.ends_with('/')
            && !name.contains("//")
            && name
                .split('/')
                .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-/".contains(&b));
        let tag_ok = !tag.is_empty()
            && tag.len() <= 128
            && !tag.starts_with('.')
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if !name_ok || !tag_ok {
            return Err(invalid());
        }
        Ok(Self {
            name: name.to_string(),
            tag: tag.to_string(),
        })
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, self.tag)
    }
}

/// The tags of a content store.
#[derive(Clone, Debug)]
pub struct RefStore {
    dir: PathBuf,
}

impl RefStore {
    /// Opens the tags under a store root, creating `refs/` if needed.
    pub fn open(store_root: &Path) -> Result<Self, RefError> {
        let dir = store_root.join("refs");
        fs::create_dir_all(&dir).map_err(|source| RefError::Io {
            op: "create",
            path: dir.clone(),
            source,
        })?;
        Ok(Self { dir })
    }

    fn path(&self, reference: &Reference) -> PathBuf {
        // Slashes in names would make subdirectories, so each one is written as %2F.
        self.dir.join(format!(
            "{}:{}",
            reference.name.replace('/', "%2F"),
            reference.tag
        ))
    }

    /// Points a reference at a manifest digest, replacing any earlier value.
    pub fn set(&self, reference: &Reference, manifest: &Sha256Digest) -> Result<(), RefError> {
        let path = self.path(reference);
        let temp = path.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&temp, manifest.to_string()).map_err(|source| RefError::Io {
            op: "write",
            path: temp.clone(),
            source,
        })?;
        fs::rename(&temp, &path).map_err(|source| RefError::Io {
            op: "rename",
            path,
            source,
        })
    }

    /// The manifest digest a reference points at, if it exists.
    pub fn get(&self, reference: &Reference) -> Result<Option<Sha256Digest>, RefError> {
        let path = self.path(reference);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(RefError::Io {
                    op: "read",
                    path,
                    source,
                });
            }
        };
        Sha256Digest::from_str(text.trim())
            .map(Some)
            .map_err(|_| RefError::Corrupt(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_and_defaults_the_tag() {
        assert_eq!(Reference::parse("app").unwrap().tag, "latest");
        let r = Reference::parse("team/app:1.2-rc").unwrap();
        assert_eq!((r.name.as_str(), r.tag.as_str()), ("team/app", "1.2-rc"));
        assert_eq!(r.to_string(), "team/app:1.2-rc");
    }

    #[test]
    fn rejects_bad_references() {
        for bad in [
            "",
            ":x",
            "App",
            "a//b",
            "../x",
            "a:",
            "a:.hidden",
            "a:b c",
            "/a",
        ] {
            assert!(Reference::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn a_tag_resolves_after_it_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let refs = RefStore::open(dir.path()).unwrap();
        let r = Reference::parse("team/app:v1").unwrap();
        assert_eq!(refs.get(&r).unwrap(), None);
        let first = Sha256Digest::from_bytes([1; 32]);
        let second = Sha256Digest::from_bytes([2; 32]);
        refs.set(&r, &first).unwrap();
        assert_eq!(refs.get(&r).unwrap(), Some(first));
        refs.set(&r, &second).unwrap();
        assert_eq!(
            refs.get(&r).unwrap(),
            Some(second),
            "a tag moves when re-set"
        );
    }
}
