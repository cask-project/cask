//! OCI distribution client for pulls (whitepaper section 4.4).
//!
//! Resolves a reference to a manifest digest, fetches manifests and blobs, and handles
//! the Bearer token challenge. Credentials come from the OS keyring. They are never
//! logged: `Credentials` redacts its password in `Debug`.

use std::fmt;
use std::io::Read;
use std::str::FromStr;

use base64::Engine;
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

use crate::blob::{BlobError, BlobStore};

/// Keyring service name under which registry credentials are stored.
pub const KEYRING_SERVICE: &str = "cask-registry";
/// Accept header for manifests: OCI and Docker v2 types, index and single manifest.
const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";

/// Errors from the registry client.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// The reference is not `registry/repository[:tag|@digest]`.
    #[error("invalid image reference {0:?}")]
    InvalidReference(String),
    /// The OS keyring cannot be used, so credentials cannot be read.
    #[error("keyring unavailable ({0}); registry credentials cannot be read")]
    KeyringUnavailable(String),
    /// The registry needs credentials and none are stored.
    #[error("registry {0} requires credentials, and none are stored in the keyring")]
    Unauthorized(String),
    /// A request failed before a response arrived.
    #[error("request to {url} failed: {message}")]
    Http {
        /// The URL requested.
        url: String,
        /// The transport error.
        message: String,
    },
    /// The registry answered with an error status.
    #[error("registry returned {status} for {url}")]
    Status {
        /// The URL requested.
        url: String,
        /// The HTTP status.
        status: u16,
    },
    /// Manifest content does not match the digest the reference asked for.
    #[error("manifest digest mismatch: requested {expected}, got {actual}")]
    DigestMismatch {
        /// The digest in the reference.
        expected: Sha256Digest,
        /// The digest of the fetched content.
        actual: Sha256Digest,
    },
    /// The blob could not be stored.
    #[error(transparent)]
    Blob(#[from] BlobError),
}

/// A user name and password for a registry.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    /// The user name.
    pub username: String,
    /// The password or token. Never printed.
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// A parsed image reference: `registry/repository[:tag|@digest]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The registry host, with its port if any.
    pub registry: String,
    /// The repository path, for example `library/alpine`.
    pub repository: String,
    /// A tag, or a digest such as `sha256:...`.
    pub reference: String,
}

impl FromStr for Reference {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, RegistryError> {
        let bad = || RegistryError::InvalidReference(s.to_owned());
        let (registry, rest) = s.split_once('/').ok_or_else(bad)?;
        if !(registry.contains('.') || registry.contains(':') || registry == "localhost") {
            return Err(bad());
        }
        let (repository, reference) = if let Some((repo, digest)) = rest.split_once('@') {
            (repo, digest.to_owned())
        } else if let Some((repo, tag)) = rest.rsplit_once(':') {
            (repo, tag.to_owned())
        } else {
            (rest, "latest".to_owned())
        };
        if repository.is_empty() || reference.is_empty() {
            return Err(bad());
        }
        Ok(Self {
            registry: registry.to_owned(),
            repository: repository.to_owned(),
            reference,
        })
    }
}

/// Reads registry credentials from the OS keyring. The entry for a registry stores the
/// user name on the first line and the password on the second.
///
/// Returns `Ok(None)` when no entry exists, and `KeyringUnavailable` when the keyring
/// cannot be used at all.
pub fn keyring_credentials(registry: &str) -> Result<Option<Credentials>, RegistryError> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, registry)
        .map_err(|e| RegistryError::KeyringUnavailable(e.to_string()))?;
    read_credentials(&entry)
}

/// Reads the credentials stored in one keyring entry. See [`keyring_credentials`].
pub fn read_credentials(entry: &keyring::Entry) -> Result<Option<Credentials>, RegistryError> {
    match entry.get_password() {
        Ok(stored) => {
            let (username, password) = stored.split_once('\n').unwrap_or(("", &stored));
            Ok(Some(Credentials {
                username: username.to_owned(),
                password: password.to_owned(),
            }))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(RegistryError::KeyringUnavailable(e.to_string())),
    }
}

/// A manifest fetched from a registry, with the digest that identifies it.
#[derive(Clone, Debug)]
pub struct PulledManifest {
    /// SHA-256 of the manifest bytes: the resolved digest.
    pub digest: Sha256Digest,
    /// The manifest JSON, as the registry sent it.
    pub bytes: Vec<u8>,
}

/// A client for one registry.
pub struct RegistryClient {
    base: String,
    creds: Option<Credentials>,
    token: Option<String>,
    agent: ureq::Agent,
}

fn http_err(url: &str, e: ureq::Error) -> RegistryError {
    match e {
        ureq::Error::Status(status, _) => RegistryError::Status {
            url: url.to_owned(),
            status,
        },
        ureq::Error::Transport(t) => RegistryError::Http {
            url: url.to_owned(),
            message: t.to_string(),
        },
    }
}

/// Parses `Bearer realm="...",service="...",scope="..."` into its parameters.
fn parse_challenge(header: &str) -> Vec<(String, String)> {
    let params = header.strip_prefix("Bearer ").unwrap_or(header);
    params
        .split(',')
        .filter_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            Some((k.trim().to_owned(), v.trim().trim_matches('"').to_owned()))
        })
        .collect()
}

impl RegistryClient {
    /// A client for the registry at `base`, such as `https://registry.example.com`.
    pub fn new(base: impl Into<String>, creds: Option<Credentials>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            creds,
            token: None,
            agent: ureq::AgentBuilder::new().build(),
        }
    }

    fn basic_auth(&self) -> Option<String> {
        self.creds.as_ref().map(|c| {
            let raw = format!("{}:{}", c.username, c.password);
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(raw)
            )
        })
    }

    /// Fetches a Bearer token for the realm in a challenge.
    fn fetch_token(&self, challenge: &str) -> Result<String, RegistryError> {
        let params = parse_challenge(challenge);
        let get = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        };
        let realm = get("realm").ok_or_else(|| RegistryError::Unauthorized(self.base.clone()))?;
        let mut url = realm.clone();
        let mut sep = if realm.contains('?') { '&' } else { '?' };
        for name in ["service", "scope"] {
            if let Some(v) = get(name) {
                url.push_str(&format!("{sep}{name}={v}"));
                sep = '&';
            }
        }
        let mut req = self.agent.get(&url);
        if let Some(auth) = self.basic_auth() {
            req = req.set("Authorization", &auth);
        }
        let body = req.call().map_err(|e| match e {
            ureq::Error::Status(401, _) => RegistryError::Unauthorized(self.base.clone()),
            other => http_err(&url, other),
        })?;
        let text = body.into_string().map_err(|e| RegistryError::Http {
            url: url.clone(),
            message: e.to_string(),
        })?;
        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| RegistryError::Http {
                url: url.clone(),
                message: e.to_string(),
            })?;
        json.get("token")
            .or_else(|| json.get("access_token"))
            .and_then(|t| t.as_str())
            .map(str::to_owned)
            .ok_or_else(|| RegistryError::Unauthorized(self.base.clone()))
    }

    /// GET with the Bearer challenge handled: on a 401, fetch a token and retry once.
    fn get(&mut self, url: &str, accept: Option<&str>) -> Result<ureq::Response, RegistryError> {
        for attempt in 0..2 {
            let mut req = self.agent.get(url);
            if let Some(accept) = accept {
                req = req.set("Accept", accept);
            }
            if let Some(token) = &self.token {
                req = req.set("Authorization", &format!("Bearer {token}"));
            }
            match req.call() {
                Ok(resp) => return Ok(resp),
                Err(ureq::Error::Status(401, resp)) if attempt == 0 => {
                    let challenge = resp
                        .header("WWW-Authenticate")
                        .ok_or_else(|| RegistryError::Unauthorized(self.base.clone()))?
                        .to_owned();
                    self.token = Some(self.fetch_token(&challenge)?);
                }
                Err(ureq::Error::Status(401, _)) => {
                    return Err(RegistryError::Unauthorized(self.base.clone()));
                }
                Err(e) => return Err(http_err(url, e)),
            }
        }
        Err(RegistryError::Unauthorized(self.base.clone()))
    }

    /// Fetches the manifest for a reference. A digest reference must match the content.
    pub fn pull_manifest(
        &mut self,
        reference: &Reference,
    ) -> Result<PulledManifest, RegistryError> {
        let url = format!(
            "{}/v2/{}/manifests/{}",
            self.base, reference.repository, reference.reference
        );
        let resp = self.get(&url, Some(MANIFEST_ACCEPT))?;
        let mut bytes = Vec::new();
        resp.into_reader()
            .read_to_end(&mut bytes)
            .map_err(|e| RegistryError::Http {
                url: url.clone(),
                message: e.to_string(),
            })?;
        let actual = Sha256Digest::from_bytes(Sha256::digest(&bytes).into());
        if let Ok(expected) = reference.reference.parse::<Sha256Digest>() {
            if expected != actual {
                return Err(RegistryError::DigestMismatch { expected, actual });
            }
        }
        Ok(PulledManifest {
            digest: actual,
            bytes,
        })
    }

    /// Fetches a blob into the store. The content is kept only if it matches `digest`.
    pub fn fetch_blob(
        &mut self,
        repository: &str,
        digest: &Sha256Digest,
        store: &BlobStore,
    ) -> Result<Sha256Digest, RegistryError> {
        let url = format!("{}/v2/{}/blobs/{}", self.base, repository, digest);
        let resp = self.get(&url, None)?;
        Ok(store.write_verified(resp.into_reader(), Some(digest))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tag_digest_and_default_references() {
        let r: Reference = "registry.example.com/team/app:1.2".parse().unwrap();
        assert_eq!(
            (
                r.registry.as_str(),
                r.repository.as_str(),
                r.reference.as_str()
            ),
            ("registry.example.com", "team/app", "1.2")
        );
        let d: Reference = "localhost:5000/app@sha256:aa".parse().unwrap();
        assert_eq!(d.reference, "sha256:aa");
        let latest: Reference = "reg.example.com/app".parse().unwrap();
        assert_eq!(latest.reference, "latest");
    }

    #[test]
    fn rejects_a_reference_without_a_registry() {
        assert!("alpine".parse::<Reference>().is_err());
        assert!("alpine:3".parse::<Reference>().is_err());
    }

    #[test]
    fn credentials_never_show_the_password() {
        let c = Credentials {
            username: "alice".into(),
            password: "hunter2".into(),
        };
        let shown = format!("{c:?}");
        assert!(shown.contains("alice"));
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[test]
    fn challenge_parameters_are_parsed() {
        let p = parse_challenge(
            r#"Bearer realm="https://auth.example/token",service="reg",scope="repository:app:pull""#,
        );
        assert!(p.contains(&("realm".into(), "https://auth.example/token".into())));
        assert!(p.contains(&("scope".into(), "repository:app:pull".into())));
    }
}
