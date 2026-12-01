---
id: CHK-DTR
---

# Distrusted root certificates

The `distrusted_roots` healthcheck grades whether the machine's trust store still trusts a root certificate authority that has been distrusted.
It is one of the [host checks](host-checks.md) and reports for the machine, as described in [SUBJ](subjects.md).

> [!NOTE]
> The host's trust store is not checked against revocation information, so a root whose intermediates have been compromised stays trusted until it is removed from the store.
> Root programs remove such a root in an emergency, but a host only follows once it is updated.
> This check shows which machines still trust one, so attention goes where it is needed.
>
> An application that verifies TLS against a trust store shipped in its own build, such as a container image, carries that store unchanged from where the build was made, so it is vetted once there rather than on every machine running it.

## Distrusted roots

The check carries a fixed list of distrusted roots, each identified by the SHA-256 fingerprint of its certificate and named for display.
The list is:

- emSign ECC Root CA - G3, fingerprint `86:A1:EC:BA:08:9C:4A:8D:3B:BE:27:34:C6:12:BA:34:1D:81:3E:04:3C:F9:E8:A8:62:CD:5C:57:A3:6B:BE:6B`.

> [!NOTE]
> emSign ECC Root CA - G3 is distrusted because the private keys of TLS intermediates under it can be recovered by anyone (Mozilla bug 2083449).

## The host's trust store

The check reads the host's own trust store.
On Windows, a root counts as trusted unless it is in the machine's untrusted certificates store, because Windows fetches roots from its root program as they are needed, so a root missing from the local store may still be trusted.

A trust store that could only be read in part counts as unreadable, unless what was read already trusts a distrusted root.

## Outcome

- Failed when the trust store trusts a distrusted root.
  The reason names each distrusted root that is trusted.
- Warning when the trust store was read and holds no certificates at all, since nothing on the host can then verify a TLS peer.
- Broken when the trust store could not be read, as for any [host check that cannot determine its result](host-checks.md#undetermined-results).
  The reason says why.
- Passed otherwise.

The check's details list the distrusted roots the trust store trusts, whether it is empty, or why it could not be read.
