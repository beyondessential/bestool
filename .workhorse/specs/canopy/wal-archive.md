---
id: WAL
---

# Barman-layout WAL archive

A library shared by bestool, pgro and Canopy that reads and writes a postgres WAL archive in object storage in barman-cloud's layout, given a destination and credentials by its caller.

## Destination and credentials

A destination is a bucket and a key prefix, with the bucket's region, matching barman-cloud's destination URL `s3://<bucket>/<prefix>`.
The caller also names the server, which is the next path segment beneath the prefix; everything the library reads or writes sits under `<prefix>/<server>/`.
The library knows nothing of who issued the destination or what the server name means.

Requests are signed with AWS Signature Version 4 for the `s3` service.
Credentials come from the same pluggable, self-refreshing provider the [S3P](s3-sigv4-proxy.md) proxy uses, so a long-lived caller shares one provider between the two.
As in S3P, the address connected to is a setting separate from the signed host and region.

## Layout

The layout is barman-cloud's, so that barman-cloud and this library read and write each other's archives.

A WAL segment is stored at `<prefix>/<server>/wals/<dir>/<name><suffix>`, where `<name>` is the segment's 24-character file name, `<dir>` is its first 16 characters (the timeline and the high half of the segment number), and `<suffix>` names its compression.
A backup history file (`<segment>.<offset>.backup`) and a partial segment (`<segment>.partial`) are stored in the directory of the segment they name.
A timeline history file (`<timeline>.history`) is stored directly under `wals/`.

## Compression

The library writes every file zstd-compressed at level 1, with the `.zst` suffix.
It reads `.zst`, `.gz` and unsuffixed (uncompressed) objects.
An object with any other compression suffix that barman-cloud writes (`.bz2`, `.xz`, `.snappy`, `.lz4`) is reported as an unsupported compression, naming it.

> [!NOTE]
> gzip is read because it is barman-cloud's and CloudNativePG's usual choice, and uncompressed because it is barman-cloud's default.

## Archiving a file

Archiving a file never replaces an object already in the archive.
Every upload carries an integrity checksum that the store verifies, so an object whose body was damaged in transit is rejected rather than stored.
Every object the library writes records the SHA-256 of the file's uncompressed content in its user metadata.

Archiving a file reports one of three outcomes:

- **Archived**: no object existed for the file, and it is now stored.
- **Already archived**: an object for the file exists and its content is identical, as happens when a retry follows an upload whose response was lost.
- **Conflict**: an object for the file exists with different content. The archive is left as it was, and the outcome carries both checksums.

An existing object is compared by the checksum in its metadata, or, where it has none (an object written by barman-cloud), by downloading and decompressing it.

> [!NOTE]
> barman-cloud overwrites unconditionally.
> A differing object under the same name for the same server and timeline means a second history has written that name, such as a restore that carried on its source's timeline or a clone of a live host.
> Overwriting would interleave the two histories under one timeline, leaving an archive that looks complete but cannot be replayed past the first mismatch, so the conflict is reported for the caller to fail loudly on instead.

## Fetching a file

Fetching a file by name returns its decompressed content, or reports that the archive holds no such file.
Not found is distinct from every failure, because a restore asks for files that may not exist yet (the next segment, a later timeline's history file) and treats their absence as the end of the archive.
Fetching returns only the file named: asking for a segment never returns its `.partial` counterpart.
A file stored under more than one compression suffix is reported as ambiguous, naming the objects, rather than one being chosen.

> [!NOTE]
> barman-cloud's restore falls back to a `.partial` segment when the full one is missing, which suits archives fed by a streaming receiver.
> In an archive fed by `archive_command`, a `.partial` segment is the unfinished end of a timeline that a promotion left behind, and replaying it as complete would be wrong.

## Interoperability

An archive written by this library restores with barman-cloud's WAL restore.
An archive written by barman-cloud's WAL archive with gzip or no compression reads with this library.
