#![forbid(unsafe_code)]
//! Typed protocol messages for the cask API.
//!
//! The bindings are generated at build time from `proto/cask/v1/api.proto`.
//! This crate is the only place where those generated types are exposed.
//! The gRPC transport is added in V3-3.

/// Generated bindings for package `cask.v1`.
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/cask.v1.rs"));
}

#[cfg(test)]
mod tests {
    use super::v1::{VersionRequest, VersionResponse};
    use prost::Message;

    #[test]
    fn version_response_round_trips() {
        let original = VersionResponse {
            api_version: "cask.v1".to_owned(),
            cask_version: "0.1.0".to_owned(),
        };
        let bytes = original.encode_to_vec();
        let decoded = VersionResponse::decode(bytes.as_slice()).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn version_request_is_empty_on_the_wire() {
        assert!(VersionRequest {}.encode_to_vec().is_empty());
    }
}
