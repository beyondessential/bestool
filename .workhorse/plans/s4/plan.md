# Barman-layout WAL archive

Builds the [WAL](../../specs/canopy/wal-archive.md) spec.

## Technical decisions

### Placement

A `barman` feature on bestool-kopia, beside `proxy`.

- It reuses the SigV4 primitives (`proxy/sigv4.rs`), the `CredentialProvider` trait and the rustls hyper client in place, with no new crate to publish.
- Canopy and pgro already depend on bestool-kopia with `proxy`, so the feature adds no new dependency edge for either.

### Layering

- **Layout layer**, with no I/O: key building and classification, segment and timeline arithmetic, timeline history parsing, reachability, and the zstd/gzip codecs. Canopy uses only this, over its own versioned `aws-sdk-s3` listing, and does deletes and Object Lock extension through that SDK.
- **Signed client**: conditional put, get, head and list. It is used by bestool (archiving, restore) and pgro (restore, exports, standbys).

### Archiving

- Two passes over the source file, with no spool. Pass 1 computes the uncompressed SHA-256, the compressed length and the compressed upload checksum, discarding the output. Pass 2 recompresses and streams into the PUT. zstd at a fixed level and parameters is deterministic, so the headers match the body. Keep the encoder parameters (level, window, checksum flag, single-threaded) fixed across the two passes.
- The PUT carries `If-None-Match: *`, `x-amz-checksum-sha256` (which also satisfies Object Lock's integrity-header requirement) and the uncompressed SHA-256 as user metadata.
- On 412: HEAD the existing key and compare metadata checksums. Without metadata, GET, decompress and hash.
- A put checks only its own `.zst` key. A same-named `.gz` written by barman-cloud is not seen at put time; fetch returns the file if the copies match and reports ambiguity if they differ.

### Fetching

- Name to key: list `wals/<dir>/<name>` as a prefix and pick the exact-name objects with accepted suffixes, which detects ambiguity in the same request. For a history file, list `wals/<name>`.
- Stream decompression into a temp file in the destination's directory, verify the checksum when the metadata has one, then rename.
- Not found is a distinct result.

### Codecs

- zstd at level 1: the `zstd` crate, already used by the psql crate.
- gzip read: `flate2`, already in the lockfile transitively.

### Interoperability tests

A CI job beside the existing RustFS job (`ci.yml`, kopia proxy end-to-end) installs barman-cloud, runs postgres archiving with barman-cloud's WAL archive under each of zstd, gzip and no compression, and reads those archives with the library. Only that direction is tested: barman-cloud reading the library's archives is not a requirement.

### Signing a PUT

The client signs PUTs with the payload hash in `x-amz-content-sha256` (hex SHA-256 of the compressed body, from pass 1) and the same hash base64-encoded in `x-amz-checksum-sha256`, both signed. No streaming payload signature and no trailers: pass 1 already knows the hash, so the body streams with a plain `Content-Length`.

### Errors

Typed with `thiserror`, no miette in the new module. One error enum for failures (credentials, transport, store with status and S3 error code), and the non-failure outcomes (not found, conflict, ambiguous, corrupt, unsupported compression) as variants of each operation's result type rather than errors, so a caller matches on them without string inspection.

### TLS

The client builds its own hyper-rustls connector with `https_only()`, and `https_or_http()` only when the destination's endpoint is explicitly `http://`. The proxy's `https_or_http()` is not reused, since its loopback leg is plaintext by design.

## Risks

- RustFS 1.0.0 (the CI store) is confirmed to honour `If-None-Match: *` on PUT (412 `PreconditionFailed`), a signed `x-amz-checksum-sha256` header (a wrong value is rejected with `BadDigest` and nothing stored), and user metadata on HEAD.

## Checklist

### Feature and layout layer (no I/O)

- [x] `barman` feature in `crates/kopia/Cargo.toml`, enabling `proxy` plus `zstd`, `flate2` and `thiserror`, each added with `cargo add --optional` at a pinned version; `#[cfg(feature = "barman")] pub mod barman;` in `lib.rs`
- [x] `src/barman.rs` declaring the submodules and re-exporting the public types
- [x] `barman/destination.rs`: `Destination { bucket, prefix, region, endpoint, host }` (endpoint connected to, host signed) and a validated `ServerName` (non-empty, no `/`); prefix joining (trailing `/` ignored, empty prefix at bucket root)
- [x] `barman/name.rs`: `Timeline` (non-zero), `SegmentName { timeline, log, seg }`, `WalFile` (segment, timeline history, backup history with offset, partial), parsing from and formatting to postgres's uppercase-hex names, refusing anything else; `SegmentSize` (power of two, 1 MiB to 1 GiB) with segments-per-log-id and next/previous segment across log-id rollover
- [x] `barman/layout.rs`: `Compression` (`Zstd`, `Gzip`, `None`, and the unsupported barman-cloud suffixes), key building for each `WalFile` kind, and `classify(key)` returning kind, timeline, compression and segment position, or foreign
- [x] `barman/history.rs`: winnow parser for timeline history files (decimal timeline, `X/Y` WAL position, free-text reason, `#` comments and blank lines skipped), the path to a timeline, and latest timeline from a listing
- [x] `barman/reach.rs`: reachability over a listing, start, target history and segment size, per the spec: switch-point segment from the next timeline with fallback to the old timeline's full copy, `.partial` never counts, last reachable segment with upload time, gaps per timeline; errors for a start off the path and a missing history
- [x] `barman/codec.rs`: zstd level-1 encoder with fixed parameters (single-threaded, checksum flag set) usable as a hashing sink and as a body stream; zstd, gzip and identity streaming decoders. `zstd` and `flate2` are synchronous, so the I/O-facing steps drive them from `spawn_blocking` through a bounded channel to and from the hyper body
- [x] Unit tests for each: name and key round-trips, classification of every kind and of foreign keys (wrong case, zero timeline, unsupported suffix, stray paths), history parsing including malformed input, reachability across timeline switches, `.partial`-only switch points, and log-id rollovers at 16 MiB and 1 GiB; zstd determinism (two encodes of the same input give identical bytes)

### Signed client

- [x] `barman/client.rs`: `Client::new(Destination, Arc<dyn CredentialProvider>)` over the hyper-rustls connector described under TLS; per-request SigV4 with `proxy::sigv4` (`canonical_request`, `canonical_headers`, `signing_key`, `signature`), adding `x-amz-security-token` when present
- [x] `quick-xml` and `base64` added to the `barman` feature (`cargo add --optional`, pinned) with their first use, since cargo warns on unused dependencies
- [x] Operations: conditional PUT (`If-None-Match: *`, checksum header, `x-amz-meta-uncompressed-sha256`, streamed body of known length), HEAD (metadata, size), GET (streamed body), ListObjectsV2 with continuation and with `delimiter=/` for server names
- [x] S3 error responses parsed with quick-xml into the store failure (status and `<Code>`); 403 never mapped to not found; credential-provider errors mapped to the credentials kind; connection errors to transport
- [x] Credentials never reach `Debug`, `Display` or tracing fields; a test asserting the error and request `Debug` output carries no key material

### Archiving and fetching

- [x] `barman/archive.rs`: `archive(client, server, path) -> Archived | AlreadyArchived | Conflict { ours, theirs }`; pass 1 reads the file through the encoder into hashers only (uncompressed SHA-256, compressed SHA-256, compressed length), pass 2 streams the encoder into the PUT; on 412, HEAD and compare metadata, else GET, decompress and hash
- [x] `barman/fetch.rs`: `fetch(client, server, name, dest) -> Fetched | NotFound | Ambiguous(keys) | Corrupt | Unsupported(suffix)`; list the name's prefix, keep exact-name keys with accepted suffixes (never `.partial` for a segment), compare duplicates by metadata or by decompressed hash, stream into a temp file beside `dest` while hashing, verify, then rename; any failure removes the temp file
- [x] `list(client, server)` returning classified objects with size and upload time, and `servers(client)` returning server names under the prefix

### End-to-end tests

- [ ] `crates/kopia/tests/barman_e2e.rs`, `#[ignore]` and gated on the `KOPIA_PROXY_TEST_*` env vars like `proxy_e2e.rs`: archive then fetch round-trip; re-archive of identical content gives already archived; differing content gives conflict and leaves the object; a `.gz` and an uncompressed copy written directly read back; differing duplicates give ambiguous; a tampered `uncompressed-sha256` gives corrupt and leaves no file; missing name gives not found; listing and server names
- [ ] Extend the `kopia-proxy` job in `.github/workflows/ci.yml` to run `--features barman --test barman_e2e` against the same RustFS service

### Interoperability

- [ ] New CI job beside `kopia-proxy`: RustFS service, postgres, `pip install 'barman[cloud,zstandard]'` at a pinned version; a throwaway cluster whose `archive_command` runs `barman-cloud-wal-archive` to three server names (`--zstd`, `--gzip`, none) and also copies to a local directory; generate WAL, force a timeline switch with a promote of a restored copy, archive its history file; then an ignored test (`barman_interop.rs`, gated on its own env vars) lists, classifies, checks reachability across the switch and fetches every file from each server, comparing against the local copies
- [ ] `cargo clippy --features barman` and `cargo fmt` clean
