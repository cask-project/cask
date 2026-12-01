//! Layer download tests: mirror retry, digest verification, and the store contents
//! after failure. Each mirror is an in-process HTTP server with a fixed route table.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

use cask_content::layers::{Compression, LayerError, fetch_layer};
use cask_content::{BlobStore, RegistryClient};
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

fn sha(data: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(data).into())
}

/// Starts a mirror that serves `routes` (path to body). Unknown paths get 404.
fn mirror(routes: HashMap<String, Vec<u8>>) -> String {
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
                Some(b) => ("200 OK", b.clone()),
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

fn layer_path(digest: &Sha256Digest) -> String {
    format!("/v2/app/blobs/{digest}")
}

#[test]
fn a_corrupt_mirror_is_skipped_and_the_next_one_serves_the_layer() {
    let good = b"the real layer".to_vec();
    let digest = sha(&good);
    let bad = mirror(HashMap::from([(
        layer_path(&digest),
        b"corrupted bytes".to_vec(),
    )]));
    let ok = mirror(HashMap::from([(layer_path(&digest), good.clone())]));

    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path()).unwrap();
    let mut mirrors = vec![
        RegistryClient::new(format!("http://{bad}"), None),
        RegistryClient::new(format!("http://{ok}"), None),
    ];
    let record = fetch_layer(&mut mirrors, "app", &digest, Compression::None, &store).unwrap();
    assert_eq!(record.digest, digest);
    assert_eq!(record.size, good.len() as u64);
    assert_eq!(
        record.diff_id, digest,
        "uncompressed layer: diff ID is its digest"
    );
    assert!(store.contains(&digest));
}

#[test]
fn when_every_mirror_is_corrupt_nothing_is_stored() {
    let real = b"real layer content".to_vec();
    let digest = sha(&real);
    let bad1 = mirror(HashMap::from([(layer_path(&digest), b"bad one".to_vec())]));
    let bad2 = mirror(HashMap::from([(layer_path(&digest), b"bad two".to_vec())]));

    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path()).unwrap();
    let mut mirrors = vec![
        RegistryClient::new(format!("http://{bad1}"), None),
        RegistryClient::new(format!("http://{bad2}"), None),
    ];
    let err = fetch_layer(&mut mirrors, "app", &digest, Compression::None, &store).unwrap_err();
    match err {
        LayerError::AllMirrorsFailed { errors, .. } => assert_eq!(errors.len(), 2),
        other => panic!("expected AllMirrorsFailed, got {other:?}"),
    }
    assert!(
        !store.contains(&digest),
        "no bad content may become visible"
    );
    let leftovers = std::fs::read_dir(dir.path().join("tmp")).unwrap().count();
    assert_eq!(leftovers, 0, "temp files must be removed");
}

#[test]
fn gzip_layer_reports_its_diff_id_and_size() {
    use std::fs::File;
    let plain = b"tar contents, compressed with gzip".repeat(50);
    let mut gz = Vec::new();
    {
        let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
        enc.write_all(&plain).unwrap();
        enc.finish().unwrap();
    }
    let digest = sha(&gz);
    let server = mirror(HashMap::from([(layer_path(&digest), gz.clone())]));

    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path()).unwrap();
    let mut mirrors = vec![RegistryClient::new(format!("http://{server}"), None)];
    let record = fetch_layer(&mut mirrors, "app", &digest, Compression::Gzip, &store).unwrap();
    assert_eq!(
        record.diff_id,
        sha(&plain),
        "diff ID is the uncompressed digest"
    );
    assert_eq!(record.size, gz.len() as u64);
    let _ = File::open(store.blob_path(&digest)).unwrap();
}
