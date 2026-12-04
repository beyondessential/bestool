---
id: KEYS
---

# Encryption keys

Applies to the keys that keypair encryption in `bestool crypto`, the standalone `algae` tool, and the encrypted output of `bestool tamanu backup` and `bestool tamanu backup-configs` generate, encrypt to, and decrypt with.

## Key kinds

Keypair encryption uses two of age's native key kinds: MLKEM768-X25519 hybrid post-quantum keys, and X25519 keys.
Wherever a key is accepted, as a path or as a string, either kind is accepted, and its kind is recognised from its encoding.
An identity file, plain or passphrase-protected, holds a key of either kind.

> [!NOTE]
> A post-quantum public key is far longer than an X25519 one, so it is easier to pass as a file than as a string on the command line, though both work.

## Generating a key

`keygen` generates a hybrid post-quantum identity, and no other kind.
The identity file and the public key file it writes keep their format, holding the new key.

> [!NOTE]
> Decrypting a file encrypted to a post-quantum key needs a tool recent enough to support them, so whoever holds an identity from `keygen` decrypts with a current bestool, `algae`, or `age`.

## Encrypting

A file is encrypted to the public key of the key given, which may be of either kind.
Encrypting to an X25519 key succeeds, and warns on standard error that X25519 keys are deprecated and that `keygen` makes a post-quantum replacement.

> [!NOTE]
> Hosts already hold X25519 public keys for their backups, so refusing them would stop those backups until every host was given a new key.
> The warning appears in the output of scheduled backups, so a host still on an X25519 key is noticed and rotated.

## Decrypting

A file encrypted to either kind is decrypted with an identity of that kind, without warning.

> [!NOTE]
> Backups encrypted to X25519 keys stay restorable for as long as they are retained, which outlasts any rotation to post-quantum keys.

## Borrowed terms

- [age](https://age-encryption.org/v1): a file encryption format that encrypts to one or more recipients, each able to decrypt with its identity.
- [MLKEM768-X25519](https://github.com/C2SP/C2SP/blob/main/age.md#the-mlkem768-x25519-ie-x-wing-hybrid-post-quantum-recipient-type): age's hybrid post-quantum key kind, combining ML-KEM-768 with X25519 key agreement.
- [X25519](https://github.com/C2SP/C2SP/blob/main/age.md#the-x25519-recipient-type): age's original elliptic-curve key kind.
