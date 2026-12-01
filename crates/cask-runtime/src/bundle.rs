//! OCI runtime bundle loading and validation (whitepaper section 4.1).
//!
//! A bundle is a directory holding `config.json` and a `rootfs/` directory. This
//! module makes no syscalls. It parses the spec and checks the fields the runtime
//! relies on.

use std::fs;
use std::path::{Path, PathBuf};

use oci_spec::runtime::Spec;

/// File name of the runtime spec inside a bundle directory.
pub const CONFIG_FILE: &str = "config.json";

/// Namespace type names accepted in `linux.namespaces[].type` (OCI runtime spec).
pub const KNOWN_NAMESPACES: [&str; 8] = [
    "pid", "network", "mount", "ipc", "uts", "user", "cgroup", "time",
];

/// Errors from loading a bundle.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The bundle path is not a directory.
    #[error("bundle directory {0} does not exist or is not a directory")]
    NotADirectory(PathBuf),
    /// `config.json` is missing from the bundle.
    #[error("bundle is missing {0}")]
    MissingConfig(PathBuf),
    /// `config.json` could not be parsed.
    #[error("cannot parse {path}: {reason}")]
    Parse {
        /// The file that failed to parse.
        path: PathBuf,
        /// The parser's message.
        reason: String,
    },
    /// A namespace type is not one the OCI runtime spec defines.
    #[error(
        "unknown namespace type {0:?}; expected one of pid, network, mount, ipc, uts, user, cgroup, time"
    )]
    UnknownNamespace(String),
    /// The spec has no `root` object.
    #[error("config.json has no root object")]
    MissingRoot,
    /// The rootfs path does not exist or is not a directory.
    #[error("rootfs {0} does not exist or is not a directory")]
    RootfsNotADirectory(PathBuf),
    /// The spec has no `process` object.
    #[error("config.json has no process object")]
    MissingProcess,
    /// `process.args` is missing or empty.
    #[error("process.args must contain at least one entry")]
    EmptyArgs,
}

/// A validated OCI runtime bundle.
#[derive(Debug, Clone)]
pub struct Bundle {
    dir: PathBuf,
    spec: Spec,
}

/// Checks each `linux.namespaces[].type` against [`KNOWN_NAMESPACES`] before typed parsing,
/// so the error names the bad value.
fn check_namespace_names(config: &Path, text: &str) -> Result<(), BundleError> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| BundleError::Parse {
        path: config.to_path_buf(),
        reason: e.to_string(),
    })?;
    let namespaces = value
        .pointer("/linux/namespaces")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten();
    for ns in namespaces {
        if let Some(name) = ns.get("type").and_then(|t| t.as_str()) {
            if !KNOWN_NAMESPACES.contains(&name) {
                return Err(BundleError::UnknownNamespace(name.to_owned()));
            }
        }
    }
    Ok(())
}

impl Bundle {
    /// Loads and validates the bundle in `dir`.
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, BundleError> {
        let dir = dir.as_ref();
        if !dir.is_dir() {
            return Err(BundleError::NotADirectory(dir.to_path_buf()));
        }

        let config = dir.join(CONFIG_FILE);
        if !config.is_file() {
            return Err(BundleError::MissingConfig(config));
        }

        let text = fs::read_to_string(&config).map_err(|e| BundleError::Parse {
            path: config.clone(),
            reason: e.to_string(),
        })?;
        check_namespace_names(&config, &text)?;

        let spec = Spec::load(&config).map_err(|e| BundleError::Parse {
            path: config.clone(),
            reason: e.to_string(),
        })?;

        let root = spec.root().as_ref().ok_or(BundleError::MissingRoot)?;
        let rootfs = dir.join(root.path());
        if !rootfs.is_dir() {
            return Err(BundleError::RootfsNotADirectory(rootfs));
        }

        let process = spec.process().as_ref().ok_or(BundleError::MissingProcess)?;
        match process.args() {
            Some(args) if !args.is_empty() => {}
            _ => return Err(BundleError::EmptyArgs),
        }

        Ok(Self {
            dir: dir.to_path_buf(),
            spec,
        })
    }

    /// The bundle directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The parsed runtime spec.
    pub fn spec(&self) -> &Spec {
        &self.spec
    }

    /// The resolved rootfs directory.
    pub fn rootfs(&self) -> PathBuf {
        match self.spec.root().as_ref() {
            Some(root) => self.dir.join(root.path()),
            None => self.dir.join("rootfs"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"{
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": { "uid": 0, "gid": 0 },
            "args": ["sh"],
            "env": ["PATH=/usr/bin:/bin"],
            "cwd": "/"
        },
        "root": { "path": "rootfs", "readonly": true },
        "hostname": "cask",
        "linux": {
            "namespaces": [
                { "type": "pid" },
                { "type": "network" },
                { "type": "ipc" },
                { "type": "uts" },
                { "type": "mount" }
            ]
        }
    }"#;

    /// Writes a bundle into a fresh temp dir. The caller keeps the returned dir alive.
    fn make_bundle(config: Option<&str>, with_rootfs: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        if let Some(c) = config {
            fs::write(dir.path().join(CONFIG_FILE), c).unwrap();
        }
        if with_rootfs {
            fs::create_dir(dir.path().join("rootfs")).unwrap();
        }
        dir
    }

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/example-bundle")
    }

    #[test]
    fn loads_example_bundle_fixture() {
        let bundle = Bundle::load(fixture_dir()).unwrap();
        assert_eq!(bundle.rootfs(), fixture_dir().join("rootfs"));
        let args = bundle
            .spec()
            .process()
            .as_ref()
            .unwrap()
            .args()
            .as_ref()
            .unwrap();
        assert_eq!(args, &vec!["sh".to_owned()]);
    }

    #[test]
    fn rejects_missing_directory() {
        let err = Bundle::load("/nonexistent/cask-bundle").unwrap_err();
        assert!(matches!(err, BundleError::NotADirectory(_)));
    }

    #[test]
    fn rejects_missing_config() {
        let dir = make_bundle(None, true);
        let err = Bundle::load(dir.path()).unwrap_err();
        assert!(matches!(err, BundleError::MissingConfig(_)));
    }

    #[test]
    fn rejects_missing_rootfs() {
        let dir = make_bundle(Some(VALID), false);
        let err = Bundle::load(dir.path()).unwrap_err();
        assert!(matches!(err, BundleError::RootfsNotADirectory(_)));
    }

    #[test]
    fn rejects_empty_args() {
        let config = VALID.replace(r#""args": ["sh"]"#, r#""args": []"#);
        let dir = make_bundle(Some(&config), true);
        let err = Bundle::load(dir.path()).unwrap_err();
        assert!(matches!(err, BundleError::EmptyArgs), "got {err:?}");
    }

    #[test]
    fn rejects_unknown_namespace_type_by_name() {
        let config = VALID.replace(r#"{ "type": "mount" }"#, r#"{ "type": "bogus" }"#);
        let dir = make_bundle(Some(&config), true);
        match Bundle::load(dir.path()).unwrap_err() {
            BundleError::UnknownNamespace(name) => assert_eq!(name, "bogus"),
            other => panic!("expected UnknownNamespace, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_json() {
        let dir = make_bundle(Some("{ not json"), true);
        let err = Bundle::load(dir.path()).unwrap_err();
        assert!(matches!(err, BundleError::Parse { .. }), "got {err:?}");
    }
}
