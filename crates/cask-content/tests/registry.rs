//! Registry client tests against an in-process fake registry. The fake serves the
//! Bearer challenge, a token endpoint, manifests and blobs, all over plain HTTP on
//! 127.0.0.1, so the tests need no network and no external registry.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;

use base64::Engine;
use cask_content::registry::Reference;
use cask_content::registry::{RegistryError, read_credentials};
use cask_content::{BlobStore, Credentials, RegistryClient};
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

const MANIFEST: &[u8] = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000","size":1},"layers":[]}"#;
const USER: &str = "alice";
const PASS: &str = "s3cret-value";
const TOKEN: &str = "tok-42";

fn sha(data: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(data).into())
}

struct Fake {
    addr: String,
    blob: Vec<u8>,
}

/// Starts a fake registry. `auth` decides whether /v2/ needs a Bearer token.
fn start(auth: bool) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let blob = b"layer bytes".to_vec();
    let blob_digest = sha(&blob);
    let fake_addr = addr.clone();
    let blob_for_thread = blob.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let mut headers = HashMap::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                }
            }
            let bearer_ok = headers.get("authorization").map(String::as_str)
                == Some(&format!("Bearer {TOKEN}"));
            let basic = format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASS}"))
            );
            let (status, extra, body): (&str, String, Vec<u8>) = if path.starts_with("/token") {
                if headers.get("authorization") == Some(&basic) {
                    (
                        "200 OK",
                        String::new(),
                        format!(r#"{{"token":"{TOKEN}"}}"#).into_bytes(),
                    )
                } else {
                    ("401 Unauthorized", String::new(), Vec::new())
                }
            } else if auth && !bearer_ok {
                (
                    "401 Unauthorized",
                    format!(
                        "WWW-Authenticate: Bearer realm=\"http://{fake_addr}/token\",service=\"fake\",scope=\"repository:app:pull\"\r\n"
                    ),
                    Vec::new(),
                )
            } else if path == "/v2/app/manifests/latest"
                || path.starts_with("/v2/app/manifests/sha256:")
            {
                (
                    "200 OK",
                    "Content-Type: application/vnd.oci.image.manifest.v1+json\r\n".into(),
                    MANIFEST.to_vec(),
                )
            } else if path == format!("/v2/app/blobs/{blob_digest}") {
                ("200 OK", String::new(), blob_for_thread.clone())
            } else {
                ("404 Not Found", String::new(), Vec::new())
            };
            let head = format!(
                "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    Fake { addr, blob }
}

#[test]
fn public_pull_by_tag_resolves_the_manifest_digest() {
    let fake = start(false);
    let mut client = RegistryClient::new(format!("http://{}", fake.addr), None);
    let reference: Reference = format!("{}/app:latest", fake.addr).parse().unwrap();
    let pulled = client.pull_manifest(&reference).unwrap();
    assert_eq!(pulled.digest, sha(MANIFEST));
    assert_eq!(pulled.bytes, MANIFEST);
}

#[test]
fn pull_by_digest_checks_the_content() {
    let fake = start(false);
    let mut client = RegistryClient::new(format!("http://{}", fake.addr), None);
    let good: Reference = format!("{}/app@{}", fake.addr, sha(MANIFEST))
        .parse()
        .unwrap();
    assert!(client.pull_manifest(&good).is_ok());
    let wrong: Reference = format!("{}/app@{}", fake.addr, sha(b"other"))
        .parse()
        .unwrap();
    assert!(matches!(
        client.pull_manifest(&wrong),
        Err(RegistryError::DigestMismatch { .. })
    ));
}

#[test]
fn authenticated_pull_needs_credentials_from_the_keyring() {
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    let fake = start(true);

    // Without credentials, the registry refuses.
    let mut anon = RegistryClient::new(format!("http://{}", fake.addr), None);
    let reference: Reference = format!("{}/app:latest", fake.addr).parse().unwrap();
    let err = anon.pull_manifest(&reference).unwrap_err();
    assert!(matches!(err, RegistryError::Unauthorized(_)), "{err:?}");

    // Store credentials in the keyring entry, read them back, and pull.
    let entry = keyring::Entry::new("cask-registry", &fake.addr).unwrap();
    entry.set_password(&format!("{USER}\n{PASS}")).unwrap();
    let creds: Credentials = read_credentials(&entry)
        .unwrap()
        .expect("stored credentials");
    assert_eq!(creds.username, USER);
    let mut client = RegistryClient::new(format!("http://{}", fake.addr), Some(creds));
    let pulled = client.pull_manifest(&reference).unwrap();
    assert_eq!(pulled.digest, sha(MANIFEST));

    // The password must not appear in an error message.
    let mut wrong = RegistryClient::new(
        format!("http://{}", fake.addr),
        Some(Credentials {
            username: USER.into(),
            password: "wrong-pass".into(),
        }),
    );
    let msg = wrong.pull_manifest(&reference).unwrap_err().to_string();
    assert!(!msg.contains("wrong-pass") && !msg.contains(PASS), "{msg}");
}

#[test]
fn blob_fetch_stores_verified_content() {
    let fake = start(false);
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path()).unwrap();
    let mut client = RegistryClient::new(format!("http://{}", fake.addr), None);
    let digest = sha(&fake.blob);
    let got = client.fetch_blob("app", &digest, &store).unwrap();
    assert_eq!(got, digest);
    let mut back = Vec::new();
    store
        .open_blob(&digest)
        .unwrap()
        .read_to_end(&mut back)
        .unwrap();
    assert_eq!(back, fake.blob);
}
