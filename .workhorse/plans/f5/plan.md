# Encrypt WAL archive objects

The WAL archive library ([WAL](../../specs/canopy/wal-archive.md)) writes and reads one object format: zstd, then age to X25519 recipients, at `<name>.zst.age`, with a keyed checksum per recipient as Canopy's BAK spec pins it (Canopy card W7).

## Decisions

### One format only

The library reads only what it writes.
Reading barman-cloud's and CloudNativePG's objects (gzip, uncompressed, the unsupported-compression report, the ambiguous outcome for a file under two suffixes, the unkeyed `uncompressed-sha256` metadata) is removed.
Nothing has archived in the clear yet, so there is no plaintext WAL to keep reading.
CNPG clusters are expected to reach Canopy through a CNPG plugin of our own, which writes this format, so pgro reads one format whatever the source.
The layout (`wals/<dir>/<name>`) and the `barman/<machine id>/` prefix Canopy issues stay as they are.

### Every upload is multipart

age encrypts under a fresh file key each time, so the ciphertext differs on every pass and its length and SHA-256 can't be worked out ahead of a single PUT, as zstd's deterministic output allowed.

- First pass: read the file, computing the HMAC under each recipient's checksum key. These go on `CreateMultipartUpload` as `x-amz-meta-checksum-<key id>`, since metadata is fixed when the upload starts.
- Before starting, `HEAD` the key: an existing object is compared there and then, which skips the upload on the common repeat (a retry after a lost response).
- Second pass: compress, encrypt and cut into fixed-size parts (at least the 5 MiB S3 minimum), buffering one part at a time to send its `x-amz-checksum-sha256`. Memory is bounded by the part size, not the file. The HMACs are computed again on this pass, and a mismatch with the first aborts the upload as a read failure, so a file that changed underfoot is never stored under the wrong checksum.
- `CompleteMultipartUpload` carries `If-None-Match: *`. A 412 means an object appeared since the `HEAD`: abort the upload and compare as above. A 409 `ConditionalRequestConflict` (a concurrent completion) is retried once from the `HEAD`.
- Any failure after `CreateMultipartUpload` aborts the upload, best effort.

A single buffered PUT for objects under one part (a possible optimisation) can be added later if the request count matters; multipart for everything keeps one code path.

Assumes of Canopy (W7's repo): the archive credentials allow `s3:AbortMultipartUpload` under the archive prefix, and the bucket has an `AbortIncompleteMultipartUpload` lifecycle rule for uploads a crash left behind.

### Test vectors behind an unstable feature

A cargo feature `unstable-test-vectors` on `bestool-kopia` exposes constants: a fixed X25519 identity and its recipient, the recipient's key id, its checksum key, a fixed input and its checksum.
`cargo-semver-checks`'s default feature heuristic skips features prefixed `unstable-`, so release-plz's semver check leaves the constants out of the versioned interface.
The crate's own tests use them through `#[cfg(any(test, feature = "unstable-test-vectors"))]`; Canopy's tests take the feature as a dev-dependency.

### Smaller choices

- Reachability counts a listed `.zst.age` segment as present without fetching it.
- An existing object is already archived when it has a checksum under at least one held key id and all such checksums match; otherwise it is a conflict, and no download is attempted.
- Fetching reports an object no identity opens as unopenable, apart from corrupt (doesn't decrypt to its end, doesn't decompress, missing or wrong checksum under the opening identity's key id).
- Identities never reach `Debug` output or logs.
- Removing public items (`Compression::Gzip`, `FetchOutcome::Ambiguous` and so on) is a breaking change; release-plz bumps the 0.x minor.

## Explicitly rejected

- Reading barman-cloud's or CNPG's own WAL objects, or any unencrypted object.

## Build steps

- [ ] Add `age` (matching the workspace's existing `age` version) and `hkdf` with `cargo add`, checking `hkdf` agrees with the `hmac`/`sha2` versions already in the crate.
- [ ] Key module: recipient and identity wrappers (X25519 only, deduplicated), key id, checksum key, HMAC; test vectors under `unstable-test-vectors`.
- [ ] Layout: the single `.zst.age` suffix; classification drops compression; any other suffix is foreign.
- [ ] Codec: zstd then age encryption on write; age decryption then zstd on read; drop gzip and the unsupported-compression types.
- [ ] Client: multipart create (with checksum metadata), upload part (with part checksum), conditional complete, abort; `ObjectMeta` reads `checksum-*` metadata by key id; drop `uncompressed-sha256`.
- [ ] Archive: recipients required; `HEAD`-then-multipart flow; compare by held key ids; conflict outcome carries the checksums by key id.
- [ ] Fetch: identities required; single candidate key; unopenable and corrupt causes; drop ambiguity and unsupported handling.
- [ ] Reachability and listing: follow the classification change.
- [ ] Remove the barman-cloud interop test (`tests/barman_interop.rs`, its scripts) and its CI job, and the `flate2` dependency if nothing else uses it.
- [ ] End-to-end tests against the S3 test store: round trips to one and two recipients; repeat and conflict under shared, disjoint and partly shared recipient sets; wrong and missing identity; missing and wrong checksum; a truncated object; a multipart upload aborted partway leaving nothing visible.
- [ ] Update callers on other branches that use the library (alertd's archiving on V4) when they rebase: they pass recipients to archive and identities to fetch.
