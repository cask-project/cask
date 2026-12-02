//! `cask pull IMAGE`: fetches an image from its registry into the content store and tags it
//! (whitepaper sections 4.4 and 4.6). The tag is local, and `cask run --image` takes it.

use std::path::PathBuf;
use std::process::ExitCode;

use cask_content::registry::{Credentials, Reference as RemoteReference};
use cask_content::{BlobStore, RefStore, Reference, RegistryClient, pull_image};

use crate::build::store_root;

const USAGE: &str = "usage: cask pull IMAGE [--as NAME[:TAG]] [--store DIR]";

/// Runs `cask pull` with the arguments after the verb.
pub fn run(args: &[String]) -> ExitCode {
    match pull(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => {
            eprintln!("cask pull: {message}\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Failed(message)) => {
            eprintln!("cask pull: {message}");
            ExitCode::FAILURE
        }
    }
}

enum Failure {
    Usage(String),
    Failed(String),
}

fn failed(e: impl std::fmt::Display) -> Failure {
    Failure::Failed(e.to_string())
}

/// Names a bare image the way Docker Hub does: `alpine` is `docker.io/library/alpine`.
fn qualify(image: &str) -> String {
    let first = image.split('/').next().unwrap_or("");
    let has_registry =
        image.contains('/') && (first.contains('.') || first.contains(':') || first == "localhost");
    if has_registry {
        image.to_owned()
    } else if image.contains('/') {
        format!("docker.io/{image}")
    } else {
        format!("docker.io/library/{image}")
    }
}

/// The host that serves the registry API. Docker Hub's name, `docker.io`, serves a web page, and
/// its API is on `registry-1.docker.io`. Other registries serve the API on their own name.
fn api_host(registry: &str) -> &str {
    match registry {
        "docker.io" => "registry-1.docker.io",
        other => other,
    }
}

fn pull(args: &[String]) -> Result<(), Failure> {
    let mut image: Option<String> = None;
    let mut local: Option<String> = None;
    let mut store_dir: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--as" => {
                local = Some(
                    it.next()
                        .cloned()
                        .ok_or_else(|| Failure::Usage("--as needs a name".into()))?,
                )
            }
            "--store" => {
                store_dir = Some(
                    it.next()
                        .cloned()
                        .ok_or_else(|| Failure::Usage("--store needs a directory".into()))?
                        .into(),
                )
            }
            flag if flag.starts_with('-') => {
                return Err(Failure::Usage(format!("unknown option {flag}")));
            }
            name => {
                if image.replace(name.to_owned()).is_some() {
                    return Err(Failure::Usage("only one image".into()));
                }
            }
        }
    }
    let image = image.ok_or_else(|| Failure::Usage("an image is required".into()))?;
    let remote: RemoteReference = qualify(&image).parse().map_err(failed)?;
    let local_text = local.unwrap_or_else(|| image.clone());
    let local = Reference::parse(&local_text).map_err(|e| Failure::Usage(e.to_string()))?;

    let root = store_root(store_dir);
    let store = BlobStore::open(&root).map_err(failed)?;
    let refs = RefStore::open(&root).map_err(failed)?;
    let scheme =
        if remote.registry.starts_with("localhost") || remote.registry.starts_with("127.0.0.1") {
            "http"
        } else {
            "https"
        };
    let creds: Option<Credentials> =
        match cask_content::registry::keyring_credentials(&remote.registry) {
            Ok(creds) => creds,
            Err(e) => {
                eprintln!(
                    "cask pull: no stored credentials for {}: {e}; pulling anonymously",
                    remote.registry
                );
                None
            }
        };
    let mut client =
        RegistryClient::new(format!("{scheme}://{}", api_host(&remote.registry)), creds);
    let digest = pull_image(&mut client, &remote, &store).map_err(failed)?;
    refs.set(&local, &digest).map_err(failed)?;
    eprintln!("Pulled {image} as {local}");
    println!("{digest}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_hub_is_pulled_from_its_api_host() {
        assert_eq!(api_host("docker.io"), "registry-1.docker.io");
        assert_eq!(api_host("ghcr.io"), "ghcr.io");
        assert_eq!(api_host("localhost:5000"), "localhost:5000");
    }

    #[test]
    fn bare_names_are_qualified_for_docker_hub() {
        assert_eq!(qualify("alpine"), "docker.io/library/alpine");
        assert_eq!(qualify("team/app"), "docker.io/team/app");
        assert_eq!(qualify("ghcr.io/team/app"), "ghcr.io/team/app");
    }
}
