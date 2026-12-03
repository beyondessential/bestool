---
id: WAL
---

# Barman-layout WAL archive

A library shared by bestool, pgro and Canopy that reads and writes a postgres WAL archive in object storage in barman-cloud's layout, encrypting what it writes and decrypting what it reads, given a destination, credentials and keys by its caller.

## Destination and credentials

A destination is a bucket and a key prefix, with the bucket's region, matching barman-cloud's destination URL `s3://<bucket>/<prefix>`.
The caller also names the server, which is the next path segment beneath the prefix; everything the library reads or writes sits under `<prefix>/<server>/`.
A server name is one non-empty path segment, without `/`.
The prefix is joined to the server name with a single `/`, a trailing `/` on the prefix being ignored, and an empty prefix puts servers at the bucket's root.

Requests are signed with AWS Signature Version 4 for the `s3` service.
Credentials come from a pluggable provider of the same kind the [S3P](s3-sigv4-proxy.md) proxy takes, which yields current credentials and refreshes them ahead of expiry, so a caller can back both with one implementation.
As in S3P, the address connected to is a setting separate from the signed host and region.

The library lists, reads and writes objects under `<prefix>/<server>/`, and never deletes one.
Credentials that allow reading also allow listing there, because without list permission the store answers a request for a missing object with a denial rather than not-found.
A denial is always reported as a failure, never as a file being absent.

## Layout

The layout is barman-cloud's, so that this library reads the archives barman-cloud writes.

A WAL segment's 24-character name is three groups of eight hex digits: its timeline, its log id (the high 32 bits of the WAL positions it holds), and its position within that log id.
A segment is stored at `<prefix>/<server>/wals/<dir>/<name><suffix>`, where `<dir>` is the first 16 characters of its name (timeline and log id) and `<suffix>` names its compression, followed by `.age` where the object is [encrypted](#encryption).
A backup history file (`<segment>.<offset>.backup`) and a partial segment (`<segment>.partial`) are stored in the directory of the segment they name.
A timeline history file (`<timeline>.history`) is stored directly under `wals/`.

Names are uppercase hex, as postgres writes them, and a timeline is never zero.
Archiving and fetching accept only names of these four kinds, and refuse any other name with an error.

## Compression

The library writes every file zstd-compressed, with the `.zst` suffix, before [encrypting](#encryption) it.
It reads `.zst`, `.gz` and unsuffixed (uncompressed) objects.
An object with any other compression suffix that barman-cloud writes (`.bz2`, `.xz`, `.snappy`, `.lz4`) is reported as an unsupported compression, naming it.

> [!NOTE]
> gzip is read because CloudNativePG deployments commonly configure it, and uncompressed because it is barman-cloud's default.

## Encryption

Every object the library writes is compressed, then encrypted in the age format to one or more X25519 recipients the caller passes in, and stored at the key of its file with `.zst.age` as the suffix.
Archiving requires at least one recipient, so the library never writes an object in the clear.
A recipient given more than once counts once.
A recipient other than an X25519 public key is refused.

> [!NOTE]
> With full-page writes, WAL carries whole data pages as well as every row change, so an unencrypted archive is a plaintext copy of the database.
> Encryption follows compression because ciphertext does not compress.

### Keyed checksums

A recipient's key id is the first 16 lowercase hex characters of the SHA-256 of its 32-byte public key.
A recipient's checksum key is derived from the same public key by HKDF-SHA-256 with no salt and the info string `canopy-wal-checksum-v1`.
Each object records, for each recipient it is encrypted to, the HMAC-SHA-256 of its uncompressed content under that recipient's checksum key, as lowercase hex, in its `checksum-<key id>` user metadata.
An encrypted object records no checksum that needs no key to produce.

> [!NOTE]
> An age header does not name its recipients and the public keys are never in the bucket, so nobody holding only the bucket can use a checksum to confirm a guessed segment.
> The writer derives the checksum key from the recipient it was given, and a reader derives it from the public half of the identity that opens the object, so no further secret is passed around.

## Archiving a file

Archiving a file writes only at the file's `.zst.age` key, and only where no object exists at that key, so it never replaces an object already in the archive.
The store holding the archive honours conditional writes, which this relies on.
Every upload carries an integrity checksum that the store verifies, so an object whose body was damaged in transit is rejected rather than stored.
Every object the library writes records the SHA-256 of the file's uncompressed content, as lowercase hex, in its `uncompressed-sha256` user metadata.

Archiving a file reports one of three outcomes:

- **Archived**: no object existed at the key, and the file is now stored there.
- **Already archived**: an object exists at the key and its content is identical, as happens when a retry follows an upload whose response was lost.
- **Conflict**: an object exists at the key with different content. The archive is left as it was, and the outcome carries both checksums.

An existing object is compared by its checksum under the key id of a recipient the caller passed in, against the file's own checksum under that key id.
An existing object with no checksum under any such key id is a conflict, its checksum unknown, and is not downloaded, since the library cannot decrypt it.

Archiving reads the file where it lies and writes nothing to local disk, and its memory use does not grow with the size of the file.

> [!NOTE]
> Archiving falls behind exactly when the disk holding the WAL is filling, so it cannot depend on free space there.

> [!NOTE]
> barman-cloud overwrites unconditionally.
> A differing object under the same name for the same server and timeline means a second history has written that name, such as a restore that carried on its source's timeline or a clone of a live host.
> Overwriting would interleave the two histories under one timeline, leaving an archive that looks complete but cannot be replayed past the first mismatch, so the conflict is reported for the caller to fail loudly on instead.

## Fetching a file

Fetching a file by name returns its decompressed content, or reports that the archive holds no such file.
Not found is distinct from every failure, because a restore asks for files that may not exist yet (the next segment, a later timeline's history file) and treats their absence as the end of the archive.
Fetching returns only the file named: asking for a segment never returns its `.partial` counterpart.
Where a file is stored under more than one compression suffix, fetching returns it if their decompressed contents are identical, and otherwise reports it as ambiguous, naming the objects.
Where any of those copies uses an unsupported compression, fetching reports the unsupported compression, because the copies cannot be compared.
Where the object records a checksum, the decompressed content is checked against it, and a mismatch is reported as corruption.
An object that does not decompress is also reported as corruption.
Fetching to a path leaves either the complete, verified file there or nothing: a fetch that fails, including one reported as corrupt, ambiguous or using an unsupported compression, leaves nothing.
Its memory use does not grow with the size of the file.

> [!NOTE]
> barman-cloud's restore falls back to a `.partial` segment when the full one is missing, which suits archives fed by a streaming receiver.
> In an archive fed by `archive_command`, a `.partial` segment is the unfinished end of a timeline that a promotion left behind, and replaying it as complete would be wrong.

> [!NOTE]
> A file stored under two suffixes means barman-cloud and this library have both archived the same cluster, since the server name is per cluster.

## Reading an archive

### Classifying keys

Any key under a server is classified, without a request to the store, as a WAL segment, a timeline history file, a backup history file, a partial segment, or foreign.
A classified key yields its kind, timeline, compression and whether it is encrypted, and for the segment kinds its log id and its position within that log id.
A key that does not follow the [layout](#layout), or carries a compression suffix barman-cloud does not write, is foreign.

> [!NOTE]
> Classification needs no request so that Canopy can apply it to its own listing, which it takes with its own client to see object versions.

### Listing

Listing a server's archive returns every object under it, classified, with its size and upload time.
Listing a destination returns the server names beneath it.

### Timeline history

A timeline history file is parsed into its switch points: for each ancestor timeline, the position at which the next timeline branched from it.
Each line names an ancestor timeline in decimal, the switch point as a WAL position, and a free-text reason; blank lines and lines starting with `#` are skipped.
A history file that does not parse is reported as an error naming it.
The path to a timeline is the sequence of timelines from the first to it, each with the position where replay leaves it for the next.
The latest timeline in a listing is the highest one with a timeline history file or a segment there.

### Reachability

Given a listing, a start (a timeline and a WAL position), a target timeline with its parsed history where it differs from the start's, and the cluster's WAL segment size, the library reports how far the archive replays without a break.
Reachability makes no request to the store; the caller fetches the target timeline's history file, and a target that needs one the archive does not hold is reported as an error.
Replay follows the path to the target timeline.
On each timeline it leaves, it needs every segment from where it entered that timeline up to the one before the segment holding the switch point.
The segment holding the switch point comes from the next timeline, or, where the next timeline has no copy of it, from the full copy on the timeline being left.
Only full segments the library reads count: a `.partial` segment, or a segment stored only under an unsupported compression, never fills a gap.
The report gives the last segment reachable without a break and its upload time, and every gap beyond it as a range of missing segments on a named timeline.

A start that is not on the path to the target, by its timeline or by a position past where the path leaves that timeline, is reported as an error.
The segment size is always given by the caller, who takes it from the base backup the start belongs to, and is a power of two from 1 MiB to 1 GiB; any other size is reported as an error.

> [!NOTE]
> Postgres reads the segment holding a switch point from the newer timeline first, and after a promotion the older timeline's copy of it is archived only as a `.partial` segment.

> [!NOTE]
> A segment name alone does not say how many segments make up one log id, so a rollover to the next log id cannot be told from a gap without the segment size.

> [!NOTE]
> The last reachable segment's upload time approximates the latest time the archive can restore to.
> A segment uploaded late, for example after an outage, looks newer than the commits it holds, so a target time checked against it can still fail in replay.

## Failures and security

A failure is reported as one of three kinds, so that a caller can tell lost credentials from an unreachable store and from a request the store refused:

- **Credentials**: current credentials could not be obtained or refreshed.
- **Transport**: the store could not be reached, or the connection failed partway.
- **Store**: the store refused or failed the request, with its status, and its error code where the response carries one.

Not found, conflict, ambiguity, corruption and unsupported compression are outcomes of their own, apart from these.

Credential material is never logged or written to disk.
Connections to the store use TLS, unless the caller explicitly names a plaintext endpoint.

## Interoperability

An archive written by barman-cloud's WAL archive with zstd, gzip or no compression reads with this library.

## Borrowed terms

- [WAL segment](https://www.postgresql.org/docs/current/wal-internals.html): one fixed-size file of postgres's write-ahead log, named for its timeline and position.
- [Timeline and timeline history file](https://www.postgresql.org/docs/current/continuous-archiving.html#BACKUP-TIMELINES): the numbered WAL history a cluster starts on each recovery that ends, and the file recording where each timeline branched from its parent.
- [barman-cloud](https://github.com/EnterpriseDB/barman): barman's command-line tools that archive WAL and base backups straight to object storage, whose object layout this archive follows.
