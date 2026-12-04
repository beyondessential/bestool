# Post-quantum age keys

Specs: KEYS (new), WAL (keys and keyed checksums).

## Tech notes

- age 0.13 gates X25519 behind feature flags: `legacy-decrypt` (the `x25519` module, decryption) and `legacy` (X25519 generation, `FromStr` and `Recipient` for `x25519::Recipient`).
  Both are on by default in 0.13 but upstream intends to turn them off by default later, so algae-cli names `legacy` explicitly.
  kopia needs neither: it is post-quantum only.
- age 0.13 raises the MSRV to 1.87; algae-cli declares `rust-version = "1.81.0"` and needs bumping.
- age refuses to encrypt one file to post-quantum and classical recipients together.
  algae encrypts to a single recipient, so it is unaffected; the WAL archive takes one kind only.
- algae's `keys.rs` tells keys apart by prefix (`age`, `AGE-SECRET-KEY`), which post-quantum keys share (`age1pq1`, `AGE-SECRET-KEY-PQ-1`).
  Parse post-quantum first, then X25519, rather than matching on prefix.
  `IdentityFile` already parses post-quantum identities in 0.13.
- The X25519 deprecation warning fires where algae resolves a public key, so `crypto encrypt`, `tamanu backup` and `backup-configs` all get it from one place.
  Uses of deprecated items in that path get `#[expect(deprecated, reason = ...)]`.
- kopia's `Recipient` wraps `x25519::Recipient` and stores a `[u8; 32]` public key; it becomes `pq::Recipient` with the public key bytes as a `Vec<u8>`/boxed slice, decoded from the bech32 encoding as now.
  Regenerate the published key id and checksum test vectors.
- Update algae's doc comments and `lib.rs` profile notes, which show X25519 examples.

## Steps

- [ ] Bump age to 0.13.0 and age-core to match in algae-cli and kopia; bump algae-cli's MSRV.
- [ ] algae: `keygen` generates `pq::Identity`.
- [ ] algae: key parsing accepts both kinds for `--key`, bare key files and identity files.
- [ ] algae: warn on encrypting to an X25519 key.
- [ ] algae: tests for each key kind through encrypt and decrypt, and for the warning.
- [ ] kopia: WAL archive keys post-quantum only; refuse X25519; regenerate test vectors.
