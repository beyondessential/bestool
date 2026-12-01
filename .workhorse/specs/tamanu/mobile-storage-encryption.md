---
id: CHK-MSE
---

# Mobile storage encryption

The `mobile_storage_encryption` healthcheck grades whether each device's storage is encrypted, from what the devices report to central.
It is one of the doctor's healthchecks; see [CHK](healthchecks.md) for the framework it runs in and for how a check reports instances.

## What it measures

A device reports Android's storage encryption status when it starts a sync, and central records it in the session's debug info.
A device is a mobile client, identified by the device id recorded on its sync sessions.
Facility servers are not measured.

The check reads each device's most recent report among the sessions it started in the last seven days.
A session without a report is passed over, so a device's latest report stands until it reports again.

A status of `ACTIVE` or `ACTIVE_PER_USER` is encrypted.
A status of `UNSUPPORTED` means the device cannot encrypt its storage.
Any other status, `ACTIVE_DEFAULT_KEY` and `UNKNOWN` included, is not encrypted.

> [!NOTE]
> `ACTIVE_DEFAULT_KEY` storage is encrypted with a key that is not the user's, so it protects nothing a lost device holds. The app applies the same rule when it warns its user.

## Reporting

The check reports one instance per device with a report in the window, keyed by the device's id.
A device with none, such as one on an app version that does not send it, is not reported.

An instance's result is:

- passed when its storage is encrypted.
- warning, saying the device cannot encrypt, when its status is `UNSUPPORTED`.
- warning, naming the status, when its storage is not encrypted for any other reason.

An instance's label is the names of the facilities named by the session that carried the report, joined with a comma, named by id where central has no record of the facility.
Its detail carries the reported status.

The check's detail carries how many devices cannot encrypt and how many are not encrypted, and it declares a gauge of each ([MET](metrics.md)).

The check does not read the `security.mobile.allowUnencryptedStorage` setting: whether an unencrypted device matters at a deployment is decided by the check's policy in Canopy.

## Applicability

The check only applies to a central server.

- It skips on a facility server.
- It skips on a central older than 2.71, which records no status, so it never reads sync sessions there. Before 2.61 that read would cover the whole table.
- It skips when the database cannot be reached.
- It skips when the sync sessions table is not present.
- It reports broken when its query is faulty, and failed when its query fails for any other reason, in either case with no instances.
