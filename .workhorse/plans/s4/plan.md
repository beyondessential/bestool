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

## Risks

- RustFS support for `If-None-Match` on PUT and for `x-amz-checksum-sha256` is unconfirmed. If either is missing, the job needs a gate or the test needs another path; check this before building on it.

## Checklist

- [ ] `barman` feature on bestool-kopia, with the layout layer and its unit tests (key round-trips, classification, history parsing, reachability across timelines and log-id rollovers at 16 MiB and larger segment sizes)
- [ ] Signed client: conditional put, head, get, list, with tests against RustFS
- [ ] Two-pass archiving with outcome reporting
- [ ] Fetch to path with ambiguity, corruption and not-found results
- [ ] Interoperability CI job reading barman-cloud archives
