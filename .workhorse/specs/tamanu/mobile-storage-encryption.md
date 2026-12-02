---
id: CHK-MSE
---

# Mobile storage encryption

The `mobile_storage_encryption` healthcheck grades whether each device's storage is encrypted, from what the devices report to central.
It is one of the doctor's healthchecks; see [CHK](healthchecks.md) for the framework it runs in and for how a check reports instances.

## What it measures

A device reports Android's storage encryption status when it signs in, and central keeps the latest against the device.
A device is a mobile client, identified by its device id.
Facility servers report no status, so they are not measured.

> [!NOTE]
> A server reports its own storage encryption, among the facts about its machine's filesystems.
> A mobile device runs no agent and has no connection to Canopy, so what it tells central is the only reading there is.

The check reads the status of each device last seen in the last seven days.
A device is seen when it signs in, and a sign-in without a status leaves the last one standing.

A status of `ACTIVE` or `ACTIVE_PER_USER` is encrypted.
A status of `UNSUPPORTED` means the device cannot encrypt its storage.
Any other status, `ACTIVE_DEFAULT_KEY` and `UNKNOWN` included, is not encrypted.

> [!NOTE]
> `ACTIVE_DEFAULT_KEY` storage is encrypted with a key that is not the user's, so it protects nothing a lost device holds. The app applies the same rule when it warns its user.

## Reporting

The check reports one instance per device seen in the window with a status, keyed by the device's id.
A device that has never reported one, such as one on an app version that does not send it, is not reported, and neither is a deleted device.

An instance's result is:

- passed when its storage is encrypted.
- warning, saying the device cannot encrypt, when its status is `UNSUPPORTED`.
- warning, naming the status, when its storage is not encrypted for any other reason.

An instance's label is the device's name, where it has one.
Its detail carries the reported status.

The check's detail carries how many devices cannot encrypt and how many are not encrypted, and it declares a gauge of each ([MET](metrics.md)).

The check does not read the `security.mobile.allowUnencryptedStorage` setting: whether an unencrypted device matters at a deployment is decided by the check's policy in Canopy.

## Applicability

The check only applies to a central server.

- It skips on a facility server.
- It skips when the database cannot be reached.
- It skips when central does not record storage encryption, on a Tamanu version older than the one that added it.
- It reports broken when its query is faulty, and failed when its query fails for any other reason, in either case with no instances.
