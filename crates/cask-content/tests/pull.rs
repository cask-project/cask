//! Pulls against an in-process fake registry: a plain manifest, and an index that resolves to
//! this host's platform. Plain HTTP on 127.0.0.1, so no network is needed.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

use cask_content::registry::Reference;
use cask_content::{BlobStore, RegistryClient, pull_image};
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

fn sha(data: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(data).into())
}

/// Serves each path in `routes` with its body, and 404 for anything else.
fn serve(routes: HashMap<String, Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let (status, body) = match routes.get(&path) {
                Some(body) => ("200 OK", body.clone()),
                None => ("404 Not Found", Vec::new()),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    addr
}

/// A gzipped layer tar holding one file.
fn layer() -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    let data = b"pulled";
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "srv/app.txt", &data[..])
        .unwrap();
    let tar = tar.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

/// A platform manifest that points at a config and one gzipped layer.
fn manifest(config: &[u8], layer: &[u8]) -> Vec<u8> {
    format!(
        r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"{}","size":{}}},"layers":[{{"mediaType":"application/vnd.oci.image.layer.v1.tar+gzip","digest":"{}","size":{}}}]}}"#,
        sha(config),
        config.len(),
        sha(layer),
        layer.len()
    )
    .into_bytes()
}

fn host_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    }
}

#[test]
fn a_plain_manifest_pulls_its_config_and_layers() {
    let config = br#"{"config":{"Env":["MODE=pulled"]}}"#.to_vec();
    let layer = layer();
    let manifest = manifest(&config, &layer);
    let mut routes = HashMap::new();
    routes.insert("/v2/app/manifests/1".to_string(), manifest.clone());
    routes.insert(format!("/v2/app/blobs/{}", sha(&config)), config.clone());
    routes.insert(format!("/v2/app/blobs/{}", sha(&layer)), layer.clone());
    let addr = serve(routes);

    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path().join("blobs")).unwrap();
    let mut client = RegistryClient::new(format!("http://{addr}"), None);
    let reference = Reference {
        registry: addr.clone(),
        repository: "app".into(),
        reference: "1".into(),
    };
    let digest = pull_image(&mut client, &reference, &store).expect("pull");

    assert_eq!(digest, sha(&manifest));
    assert!(store.contains(&digest), "the manifest must be stored");
    assert!(store.contains(&sha(&config)), "the config must be stored");
    assert!(store.contains(&sha(&layer)), "the layer must be stored");
}

#[test]
fn an_index_resolves_to_the_host_platform_manifest() {
    let config = br#"{"config":{}}"#.to_vec();
    let layer = layer();
    let manifest = manifest(&config, &layer);
    let index = format!(
        r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[{{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"{}","size":{},"platform":{{"architecture":"{}","os":"linux"}}}}]}}"#,
        sha(&manifest),
        manifest.len(),
        host_arch()
    )
    .into_bytes();
    let mut routes = HashMap::new();
    routes.insert("/v2/app/manifests/1".to_string(), index);
    routes.insert(
        format!("/v2/app/manifests/{}", sha(&manifest)),
        manifest.clone(),
    );
    routes.insert(format!("/v2/app/blobs/{}", sha(&config)), config.clone());
    routes.insert(format!("/v2/app/blobs/{}", sha(&layer)), layer.clone());
    let addr = serve(routes);

    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path().join("blobs")).unwrap();
    let mut client = RegistryClient::new(format!("http://{addr}"), None);
    let reference = Reference {
        registry: addr.clone(),
        repository: "app".into(),
        reference: "1".into(),
    };
    let digest = pull_image(&mut client, &reference, &store).expect("pull via index");
    assert_eq!(
        digest,
        sha(&manifest),
        "the platform manifest, not the index"
    );
    assert!(store.contains(&sha(&layer)));
}
