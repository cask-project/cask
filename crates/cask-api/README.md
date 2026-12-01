# cask-api

Typed contract between clients and the cask manager (whitepaper section 4.9).

## Layout

- `proto/cask/v1/api.proto` is the protobuf source for package `cask.v1`.
- `build.rs` generates the Rust bindings with `prost-build`, compiling the protobuf with `protox` (pure Rust, so no system `protoc` is needed).
- Only `cask_api::v1` exposes the generated types. Other crates depend on `cask-api` rather than on `prost` for these messages.

## Versioning rules

- Within a major version (`cask.v1`), changes are additive only: new messages, new fields, and new RPCs.
- A field number is never reused, even after the field is removed.
- Removing or renaming a field or RPC, or changing a field's type, needs a new major version (`cask.v2`).
- The gRPC transport over a Unix socket is added in V3-3.
