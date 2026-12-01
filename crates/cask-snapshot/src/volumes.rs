//! Named volumes (whitepaper section 4.6). A volume lives independently of any container.
//! Removing one is refused while a container still uses it. The runtime binds a volume's
//! data directory into a container as an ordinary bind mount.

use std::fs;
use std::path::{Path, PathBuf};

use crate::SnapshotError;

/// Errors from volume operations.
#[derive(Debug, thiserror::Error)]
pub enum VolumeError {
    /// The name is not a valid volume name.
    #[error(
        "invalid volume name {0:?}: use letters, digits, '.', '_' or '-', starting with a letter or digit"
    )]
    InvalidName(String),
    /// No volume with this name exists.
    #[error("volume {0} does not exist")]
    NotFound(String),
    /// A volume with this name already exists.
    #[error("volume {0} already exists")]
    Exists(String),
    /// The volume is in use by containers, so it cannot be removed.
    #[error("volume {name} is in use by: {users}")]
    InUse {
        /// The volume name.
        name: String,
        /// The container IDs using it.
        users: String,
    },
    /// A file operation failed.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    /// A file operation failed.
    #[error("{op} {path}: {source}")]
    Io {
        /// The operation that failed.
        op: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

fn io_err(op: &'static str, path: &Path, source: std::io::Error) -> VolumeError {
    VolumeError::Io {
        op,
        path: path.to_path_buf(),
        source,
    }
}

/// Checks a volume name: letters, digits, '.', '_' and '-', starting with a letter or digit.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    name.len() <= 255 && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The volume store, under a root directory. Each volume is `<root>/<name>/data`, and each
/// container that uses it leaves a marker file `<root>/<name>/users/<container-id>`.
#[derive(Clone, Debug)]
pub struct VolumeStore {
    root: PathBuf,
}

impl VolumeStore {
    /// Opens a volume store under `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, VolumeError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|e| io_err("create", &root, e))?;
        Ok(Self { root })
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The data directory of a volume, to bind-mount into a container.
    pub fn data_path(&self, name: &str) -> Result<PathBuf, VolumeError> {
        if !valid_name(name) {
            return Err(VolumeError::InvalidName(name.to_owned()));
        }
        let data = self.dir(name).join("data");
        if !data.is_dir() {
            return Err(VolumeError::NotFound(name.to_owned()));
        }
        Ok(data)
    }

    /// Creates a volume.
    pub fn create(&self, name: &str) -> Result<PathBuf, VolumeError> {
        if !valid_name(name) {
            return Err(VolumeError::InvalidName(name.to_owned()));
        }
        let dir = self.dir(name);
        if dir.exists() {
            return Err(VolumeError::Exists(name.to_owned()));
        }
        let data = dir.join("data");
        fs::create_dir_all(dir.join("users")).map_err(|e| io_err("create", &dir, e))?;
        fs::create_dir_all(&data).map_err(|e| io_err("create", &data, e))?;
        Ok(data)
    }

    /// Lists the volume names, sorted.
    pub fn list(&self) -> Result<Vec<String>, VolumeError> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(|e| io_err("read", &self.root, e))? {
            let entry = entry.map_err(|e| io_err("read", &self.root, e))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid_name(&name) && entry.path().join("data").is_dir() {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// Records that a container uses the volume.
    pub fn attach(&self, name: &str, container: &str) -> Result<(), VolumeError> {
        self.data_path(name)?;
        let marker = self.dir(name).join("users").join(container);
        fs::write(&marker, b"").map_err(|e| io_err("attach", &marker, e))
    }

    /// Records that a container no longer uses the volume. The data is kept.
    pub fn detach(&self, name: &str, container: &str) -> Result<(), VolumeError> {
        let marker = self.dir(name).join("users").join(container);
        match fs::remove_file(&marker) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_err("detach", &marker, e)),
        }
    }

    /// The containers currently using a volume.
    pub fn users(&self, name: &str) -> Result<Vec<String>, VolumeError> {
        let dir = self.dir(name).join("users");
        let mut users = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| io_err("read", &dir, e))? {
            let entry = entry.map_err(|e| io_err("read", &dir, e))?;
            users.push(entry.file_name().to_string_lossy().into_owned());
        }
        users.sort();
        Ok(users)
    }

    /// Removes a volume. Refused while any container uses it.
    pub fn remove(&self, name: &str) -> Result<(), VolumeError> {
        self.data_path(name)?;
        let users = self.users(name)?;
        if !users.is_empty() {
            return Err(VolumeError::InUse {
                name: name.to_owned(),
                users: users.join(", "),
            });
        }
        let dir = self.dir(name);
        fs::remove_dir_all(&dir).map_err(|e| io_err("remove", &dir, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_validated() {
        assert!(valid_name("data-1.v2_x"));
        assert!(!valid_name(""));
        assert!(!valid_name("-lead"));
        assert!(!valid_name("has/slash"));
        assert!(!valid_name(".."));
    }

    #[test]
    fn create_list_and_data_path() {
        let dir = tempfile::tempdir().unwrap();
        let store = VolumeStore::open(dir.path()).unwrap();
        let data = store.create("db").unwrap();
        assert!(data.is_dir());
        assert_eq!(store.list().unwrap(), vec!["db".to_string()]);
        assert_eq!(store.data_path("db").unwrap(), data);
        assert!(matches!(store.create("db"), Err(VolumeError::Exists(_))));
        assert!(matches!(
            store.data_path("nope"),
            Err(VolumeError::NotFound(_))
        ));
    }

    #[test]
    fn volume_data_survives_a_container_that_used_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = VolumeStore::open(dir.path()).unwrap();
        let data = store.create("cache").unwrap();
        store.attach("cache", "c1").unwrap();
        std::fs::write(data.join("kept.txt"), "written by c1").unwrap();
        store.detach("cache", "c1").unwrap();
        assert_eq!(
            std::fs::read_to_string(store.data_path("cache").unwrap().join("kept.txt")).unwrap(),
            "written by c1"
        );
    }

    #[test]
    fn remove_is_refused_while_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let store = VolumeStore::open(dir.path()).unwrap();
        store.create("busy").unwrap();
        store.attach("busy", "c9").unwrap();
        match store.remove("busy") {
            Err(VolumeError::InUse { users, .. }) => assert_eq!(users, "c9"),
            other => panic!("expected InUse, got {other:?}"),
        }
        store.detach("busy", "c9").unwrap();
        store.remove("busy").unwrap();
        assert!(store.list().unwrap().is_empty());
    }
}
