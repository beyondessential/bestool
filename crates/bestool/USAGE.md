# Command-Line Help for `bestool`

This document contains the help content for the `bestool` command-line program.

**Command Overview:**

* [`bestool`↴](#bestool)
* [`bestool alertd`↴](#bestool-alertd)
* [`bestool alertd run`↴](#bestool-alertd-run)
* [`bestool alertd status`↴](#bestool-alertd-status)
* [`bestool alertd logs`↴](#bestool-alertd-logs)
* [`bestool alertd reload`↴](#bestool-alertd-reload)
* [`bestool alertd restart`↴](#bestool-alertd-restart)
* [`bestool audit-psql`↴](#bestool-audit-psql)
* [`bestool audit-psql export`↴](#bestool-audit-psql-export)
* [`bestool audit-psql verify`↴](#bestool-audit-psql-verify)
* [`bestool audit-psql compact`↴](#bestool-audit-psql-compact)
* [`bestool caddy`↴](#bestool-caddy)
* [`bestool caddy upgrade`↴](#bestool-caddy-upgrade)
* [`bestool canopy`↴](#bestool-canopy)
* [`bestool canopy register`↴](#bestool-canopy-register)
* [`bestool canopy export`↴](#bestool-canopy-export)
* [`bestool canopy import`↴](#bestool-canopy-import)
* [`bestool canopy certs`↴](#bestool-canopy-certs)
* [`bestool canopy certs list`↴](#bestool-canopy-certs-list)
* [`bestool canopy certs request`↴](#bestool-canopy-certs-request)
* [`bestool canopy certs collect`↴](#bestool-canopy-certs-collect)
* [`bestool canopy dns`↴](#bestool-canopy-dns)
* [`bestool canopy dns show`↴](#bestool-canopy-dns-show)
* [`bestool canopy dns register`↴](#bestool-canopy-dns-register)
* [`bestool canopy dns withdraw`↴](#bestool-canopy-dns-withdraw)
* [`bestool canopy tags`↴](#bestool-canopy-tags)
* [`bestool canopy backup`↴](#bestool-canopy-backup)
* [`bestool canopy hold`↴](#bestool-canopy-hold)
* [`bestool canopy hold create`↴](#bestool-canopy-hold-create)
* [`bestool canopy hold keep`↴](#bestool-canopy-hold-keep)
* [`bestool canopy hold list`↴](#bestool-canopy-hold-list)
* [`bestool canopy hold drop`↴](#bestool-canopy-hold-drop)
* [`bestool canopy hold reattach`↴](#bestool-canopy-hold-reattach)
* [`bestool canopy restore`↴](#bestool-canopy-restore)
* [`bestool canopy kopia`↴](#bestool-canopy-kopia)
* [`bestool canopy unregister`↴](#bestool-canopy-unregister)
* [`bestool crypto`↴](#bestool-crypto)
* [`bestool crypto decrypt`↴](#bestool-crypto-decrypt)
* [`bestool crypto encrypt`↴](#bestool-crypto-encrypt)
* [`bestool crypto hash`↴](#bestool-crypto-hash)
* [`bestool crypto keygen`↴](#bestool-crypto-keygen)
* [`bestool crypto protect`↴](#bestool-crypto-protect)
* [`bestool crypto reveal`↴](#bestool-crypto-reveal)
* [`bestool file`↴](#bestool-file)
* [`bestool file join`↴](#bestool-file-join)
* [`bestool file split`↴](#bestool-file-split)
* [`bestool iti`↴](#bestool-iti)
* [`bestool iti battery`↴](#bestool-iti-battery)
* [`bestool iti improv-wifi`↴](#bestool-iti-improv-wifi)
* [`bestool iti lcd`↴](#bestool-iti-lcd)
* [`bestool iti lcd serve`↴](#bestool-iti-lcd-serve)
* [`bestool iti lcd send`↴](#bestool-iti-lcd-send)
* [`bestool iti lcd clear`↴](#bestool-iti-lcd-clear)
* [`bestool iti lcd on`↴](#bestool-iti-lcd-on)
* [`bestool iti lcd off`↴](#bestool-iti-lcd-off)
* [`bestool iti sparks`↴](#bestool-iti-sparks)
* [`bestool iti temperature`↴](#bestool-iti-temperature)
* [`bestool kopia`↴](#bestool-kopia)
* [`bestool kopia info`↴](#bestool-kopia-info)
* [`bestool kopia list`↴](#bestool-kopia-list)
* [`bestool kopia mount`↴](#bestool-kopia-mount)
* [`bestool kopia restore`↴](#bestool-kopia-restore)
* [`bestool rdp`↴](#bestool-rdp)
* [`bestool rdp monitor`↴](#bestool-rdp-monitor)
* [`bestool rdp service`↴](#bestool-rdp-service)
* [`bestool rdp service install`↴](#bestool-rdp-service-install)
* [`bestool rdp service uninstall`↴](#bestool-rdp-service-uninstall)
* [`bestool rdp service start`↴](#bestool-rdp-service-start)
* [`bestool rdp service stop`↴](#bestool-rdp-service-stop)
* [`bestool rdp service status`↴](#bestool-rdp-service-status)
* [`bestool self-update`↴](#bestool-self-update)
* [`bestool ssh`↴](#bestool-ssh)
* [`bestool ssh add-key`↴](#bestool-ssh-add-key)
* [`bestool tamanu`↴](#bestool-tamanu)
* [`bestool tamanu alertd`↴](#bestool-tamanu-alertd)
* [`bestool tamanu alertd run`↴](#bestool-tamanu-alertd-run)
* [`bestool tamanu alertd status`↴](#bestool-tamanu-alertd-status)
* [`bestool tamanu alertd logs`↴](#bestool-tamanu-alertd-logs)
* [`bestool tamanu alertd reload`↴](#bestool-tamanu-alertd-reload)
* [`bestool tamanu alertd restart`↴](#bestool-tamanu-alertd-restart)
* [`bestool tamanu artifacts`↴](#bestool-tamanu-artifacts)
* [`bestool tamanu backup`↴](#bestool-tamanu-backup)
* [`bestool tamanu backup-configs`↴](#bestool-tamanu-backup-configs)
* [`bestool tamanu config`↴](#bestool-tamanu-config)
* [`bestool tamanu config-key-path`↴](#bestool-tamanu-config-key-path)
* [`bestool tamanu db-url`↴](#bestool-tamanu-db-url)
* [`bestool tamanu doctor`↴](#bestool-tamanu-doctor)
* [`bestool tamanu download`↴](#bestool-tamanu-download)
* [`bestool tamanu find`↴](#bestool-tamanu-find)
* [`bestool tamanu logs`↴](#bestool-tamanu-logs)
* [`bestool tamanu pre-upgrade`↴](#bestool-tamanu-pre-upgrade)
* [`bestool tamanu psql`↴](#bestool-tamanu-psql)
* [`bestool tamanu sync`↴](#bestool-tamanu-sync)
* [`bestool tamanu tags`↴](#bestool-tamanu-tags)
* [`bestool tamanu restart`↴](#bestool-tamanu-restart)
* [`bestool tamanu start`↴](#bestool-tamanu-start)
* [`bestool tamanu status`↴](#bestool-tamanu-status)
* [`bestool tamanu stop`↴](#bestool-tamanu-stop)

## `bestool`

BES Tooling

**Usage:** `bestool [OPTIONS] <COMMAND>`

Didn't expect this much output? Use the short '-h' flag to get short help.

###### **Subcommands:**

* `alertd` — Run the healthcheck daemon
* `audit-psql` — Read and maintain the bestool-psql audit log
* `caddy` — Manage Caddy
* `canopy` — Interact with Canopy
* `crypto` — Cryptographic operations
* `file` — File utilities
* `iti` — Tamanu Iti subcommands
* `kopia` — Operate on a kopia repository
* `rdp` — Windows RDP session tooling
* `self-update` — Update this bestool
* `ssh` — SSH helpers
* `tamanu` — Interact with Tamanu

###### **Options:**

* `--color <MODE>` — When to use terminal colours.

   You can also set the `NO_COLOR` environment variable to disable colours, or the `CLICOLOR_FORCE` environment variable to force colours. Defaults to `auto`, which checks whether the output is a terminal to decide.

  Default value: `auto`

  Possible values:
  - `auto`:
    Automatically detect whether to use colours
  - `always`:
    Always use colours, even if the terminal does not support them
  - `never`:
    Never use colours

* `-v`, `--verbose` — Set diagnostic log level.

   This enables diagnostic logging, which is useful for investigating bugs. Use multiple times to increase verbosity.

   You may want to use with `--log-file` to avoid polluting your terminal.

  Default value: `0`
* `--log-file <PATH>` — Write diagnostic logs to a file.

   This writes diagnostic logs to a file, instead of the terminal, in JSON format.

   If the path provided is a directory, a file will be created in that directory with daily rotation. The initial file name will be in the format `programname.YYYY-MM-DDTHH-MM-SSZ.log`, and a new file will be created each day at midnight UTC.

   If the path is a file, logs will be written to that specific file without rotation.
* `--log-file-keep <COUNT>` — Limit the number of log files to keep.

   When used with a directory in `--log-file`, this controls how many rotated log files are kept. Older files are automatically deleted when this limit is reached. Defaults to 32 days of logs. Pass 0 to disable rotation and keep all files.

  Default value: `32`
* `--log-timeless` — Omit timestamps in logs.

   This can be useful when running under service managers that capture logs, to avoid having two timestamps. When run under systemd, this is automatically enabled.

   This option is ignored if the log file is set, or when using `RUST_LOG` or equivalent (as logging is initialized before arguments are parsed in that case); you may want to use `LOG_TIMELESS` instead in the latter case.



## `bestool alertd`

Run the healthcheck daemon

Periodically runs the doctor healthcheck sweep and posts the result to
canopy. On a Tamanu host, database and device-key configuration is read from
Tamanu's config files; on other hosts the daemon still runs and posts
sweeps, with every Tamanu-dependent check skipped.

**Usage:** `bestool alertd <COMMAND>`

###### **Subcommands:**

* `run` — Run the healthcheck daemon
* `status` — Show status and health of a running daemon
* `logs` — Show the daemon's log entries
* `reload` — Reload a running daemon
* `restart` — Restart a running daemon



## `bestool alertd run`

Run the healthcheck daemon

Starts the daemon which runs the doctor healthcheck sweep on a schedule and posts the result to canopy.

**Usage:** `bestool alertd run [OPTIONS]`

###### **Options:**

* `--glob <GLOB>` — Deprecated, does nothing.

   Previously selected the alert definition files to load. The daemon no longer loads alert definitions; the option is still accepted so existing invocations keep working until they are migrated.
* `--no-server` — Disable the HTTP server
* `--server-addr <SERVER_ADDR>` — HTTP server bind address(es)

   Can be provided multiple times. The server will attempt to bind to each address in order until one succeeds. Defaults to [::1]:8271 and 127.0.0.1:8271
* `--watchdog-timeout <WATCHDOG_TIMEOUT>` — Watchdog timeout in seconds

   If no task reports activity within this many seconds, the daemon will exit so the service manager can restart it. Defaults to 600 (10 minutes).

  Default value: `600`
* `--no-watchdog` — Disable the watchdog

   By default, the daemon will exit if no task activity is detected within the watchdog timeout. This flag disables that behaviour.
* `--permit-cert-user <USER>` — User permitted to fetch a canopy-issued certificate, beyond root

   The certificate endpoint hands out a private key, so it identifies its caller. The superuser may always fetch one; this names one further user, which is the user the front end runs as (commonly `caddy`). Takes a name or a numeric uid.



## `bestool alertd status`

Show status and health of a running daemon

Connects to the running daemon's HTTP API and displays version, uptime, health, and watchdog information. Exits with code 1 if the daemon is unhealthy.

**Usage:** `bestool alertd status [OPTIONS]`

###### **Options:**

* `--server-addr <SERVER_ADDR>` — HTTP server address(es) to try

   Can be provided multiple times. Will attempt to connect to each address in order until one succeeds. Defaults to [::1]:8271 and 127.0.0.1:8271



## `bestool alertd logs`

Show the daemon's log entries

Prints the most recent entries, then follows new ones as they're written until interrupted. Reads from where the service writes its logs (the log files under %ProgramData%\bestool\logs on Windows, the journal on Linux), so it works while the daemon is down.

**Usage:** `bestool alertd logs [OPTIONS]`

###### **Options:**

* `-n`, `--lines <LINES>` — How many recent entries to print before following

  Default value: `50`
* `--no-follow` — Print the recent entries and exit, instead of following new ones



## `bestool alertd reload`

Reload a running daemon

Asks the daemon to re-register backup capabilities and pick up changes under /etc/bestool/backups, without restarting.

**Usage:** `bestool alertd reload [OPTIONS]`

###### **Options:**

* `--server-addr <SERVER_ADDR>` — HTTP server address(es) to try (defaults to [::1]:8271 and 127.0.0.1:8271)



## `bestool alertd restart`

Restart a running daemon

Asks the daemon to exit so the service manager restarts it — e.g. to pick up a freshly-installed bestool binary.

**Usage:** `bestool alertd restart [OPTIONS]`

###### **Options:**

* `--server-addr <SERVER_ADDR>` — HTTP server address(es) to try (defaults to [::1]:8271 and 127.0.0.1:8271)



## `bestool audit-psql`

Read and maintain the bestool-psql audit log

**Usage:** `bestool audit-psql [OPTIONS] [COMMAND]`

###### **Subcommands:**

* `export` — Write records to standard output, in the shape and framing they have in the store
* `verify` — Check every session's hash chain, and exit non-zero if any does not hold
* `compact` — Fold closed segments into day files and delete days past retention

###### **Options:**

* `--audit-path <PATH>` — Path to the audit directory (default: ~/.local/state/bestool-psql)



## `bestool audit-psql export`

Write records to standard output, in the shape and framing they have in the store

**Usage:** `bestool audit-psql export [OPTIONS]`

###### **Options:**

* `-n`, `--limit <LIMIT>` — Number of records to return (0 = unlimited)

  Default value: `100`
* `--first` — Take the oldest records rather than the newest
* `--since <SINCE>` — Only records at or after this time
* `--until <UNTIL>` — Only records at or before this time



## `bestool audit-psql verify`

Check every session's hash chain, and exit non-zero if any does not hold

**Usage:** `bestool audit-psql verify`



## `bestool audit-psql compact`

Fold closed segments into day files and delete days past retention

**Usage:** `bestool audit-psql compact`



## `bestool caddy`

Manage Caddy

**Usage:** `bestool caddy <COMMAND>`

###### **Subcommands:**

* `upgrade` — Upgrade (or install) Caddy



## `bestool caddy upgrade`

Upgrade (or install) Caddy.

Downloads the latest Caddy, replaces the installed binary, and restarts the `caddy` service. If Caddy isn't installed yet, it's placed in the standard location along with a basic Caddyfile.txt and registered as a service.

Windows only: on Linux, Caddy is managed through the package manager.

**Usage:** `bestool caddy upgrade [OPTIONS]`

###### **Options:**

* `--version <VERSION>` — Version to install

  Default value: `latest`
* `--target <TARGET>` — Target to download.

   Usually the auto-detected default is fine; in rare cases you may need to override it.



## `bestool canopy`

Interact with Canopy

**Usage:** `bestool canopy <COMMAND>`

###### **Subcommands:**

* `register` — Enrol this machine as a Canopy server
* `export` — Export this machine's canopy registration for transfer to another machine
* `import` — Import a canopy registration exported from another machine
* `certs` — The TLS certificates canopy holds for this server.
* `dns` — The DNS records canopy publishes for this server.
* `tags` — Fetch this device's tags from canopy.
* `backup` — Run a configured backup, driving kopia and reporting to Canopy
* `hold` — Manage captures held on this device as local rollback points
* `restore` — Restore a backup from Canopy's repository
* `kopia` — Run a kopia command against Canopy's repository
* `unregister` — Erase this machine's canopy enrolment from every place it's stored



## `bestool canopy register`

Enrol this machine as a Canopy server.

An operator first creates the server record in Canopy, which hands back an encrypted enrollment ticket plus a separate passphrase (shared out of band). This command decrypts the ticket, then claims the pre-created server over mTLS by proving the machine holds the private key behind the certificate it presents. On success the device key, server id, device id, and api url are stored in the machine-bound encrypted registration.

**Usage:** `bestool canopy register [OPTIONS] [TICKET]`

###### **Arguments:**

* `<TICKET>` — Encrypted enrollment ticket from Canopy.

   Copy-paste the whole `bestool canopy register <ticket>` line Canopy shows you. The ticket is encrypted, so it's safe to pass on the command line. If omitted, the ticket is read from stdin.

###### **Options:**

* `--config <DIR>` — Directory holding the encrypted canopy registration.

   Defaults to the platform's machine-global config directory (`/etc/bestool`, or `%ProgramData%\bestool` on Windows).
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool canopy export`

Export this machine's canopy registration for transfer to another machine.

Decrypts the local registration, re-encrypts it under a freshly generated passphrase, and prints the base64 blob and the passphrase. Carry the blob and the passphrase on *separate* channels — together they're enough to enrol the other machine.

**Usage:** `bestool canopy export [OPTIONS]`

###### **Options:**

* `--config <DIR>` — Directory holding the encrypted canopy registration.

   Defaults to the platform's machine-global config directory (`/etc/bestool`, or `%ProgramData%\bestool` on Windows).



## `bestool canopy import`

Import a canopy registration exported from another machine.

Decrypts the export blob with its passphrase and re-stores it under this machine's identity, so the registration is bound to this host going forward.

**Usage:** `bestool canopy import [OPTIONS] [BLOB]`

###### **Arguments:**

* `<BLOB>` — Base64 export blob. Read from stdin if omitted

###### **Options:**

* `--config <DIR>` — Directory to write the encrypted canopy registration to.

   Defaults to the platform's machine-global config directory (`/etc/bestool`, or `%ProgramData%\bestool` on Windows).
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool canopy certs`

The TLS certificates canopy holds for this server.

**Usage:** `bestool canopy certs [OPTIONS] [COMMAND]`

###### **Subcommands:**

* `list` — Report the certificates canopy holds and the chains this host serves
* `request` — Ask canopy to certify a DNS name, without waiting for it to be discovered
* `collect` — Run a collection now rather than waiting for the schedule

###### **Options:**

* `--server-addr <SERVER_ADDR>` — Daemon HTTP address(es) to try (defaults to [::1]:8271 and 127.0.0.1:8271)
* `--json` — Print the daemon's answer as JSON rather than as a report



## `bestool canopy certs list`

Report the certificates canopy holds and the chains this host serves

**Usage:** `bestool canopy certs list`



## `bestool canopy certs request`

Ask canopy to certify a DNS name, without waiting for it to be discovered.

The DNS name still has to be one the named application's entitlement covers; this is for pre-provisioning, not for reaching past the grant.

**Usage:** `bestool canopy certs request --type <APPLICATION_TYPE> <NAME>`

###### **Arguments:**

* `<NAME>` — The DNS name to certify

###### **Options:**

* `-t`, `--type <APPLICATION_TYPE>` — The type of the application the DNS name is for, such as `tamanu-facility` or `msupply`.

   A DNS name requested ahead of its site cannot be attributed from Caddy's configuration, so the application is named here.



## `bestool canopy certs collect`

Run a collection now rather than waiting for the schedule

**Usage:** `bestool canopy certs collect`



## `bestool canopy dns`

The DNS records canopy publishes for this server.

**Usage:** `bestool canopy dns [OPTIONS] [COMMAND]`

###### **Subcommands:**

* `show` — Report the DNS names canopy holds registrations for on this server
* `register` — Publish the addresses a DNS name resolves to
* `withdraw` — Take a DNS name's records down and free the DNS name

###### **Options:**

* `--server-addr <SERVER_ADDR>` — Daemon HTTP address(es) to try (defaults to [::1]:8271 and 127.0.0.1:8271)
* `--json` — Print the daemon's answer as JSON rather than as a report



## `bestool canopy dns show`

Report the DNS names canopy holds registrations for on this server

**Usage:** `bestool canopy dns show`



## `bestool canopy dns register`

Publish the addresses a DNS name resolves to.

Replaces whatever was registered for the DNS name before. The DNS name must sit within a domain the named application's group controls, and one another application already declares is refused.

**Usage:** `bestool canopy dns register --type <APPLICATION_TYPE> <NAME> <ADDRESSES>...`

###### **Arguments:**

* `<NAME>` — The DNS name to publish records at
* `<ADDRESSES>` — Every external address this server is reachable at

###### **Options:**

* `-t`, `--type <APPLICATION_TYPE>` — The type of the application the DNS name is for, such as `tamanu-facility` or `msupply`



## `bestool canopy dns withdraw`

Take a DNS name's records down and free the DNS name

**Usage:** `bestool canopy dns withdraw <NAME>`

###### **Arguments:**

* `<NAME>` — The DNS name to withdraw



## `bestool canopy tags`

Fetch this device's tags from canopy.

Tags are key→value labels stored server-side in canopy, identifying what
role / fleet / labels this device carries; the server's own tags are
merged over its group's. The fetch is authenticated by the canopy
client (tailscale identity, or mTLS with the device key).

On a successful fetch the result is cached to disk alongside the
`server-id` file; on a failed fetch (canopy unreachable, no auth path,
HTTP error) the cached copy — if any — is read and printed instead, with
a `cached` flag set in the JSON output and a one-line note in the
human-readable output.

**Usage:** `bestool canopy tags [OPTIONS]`

###### **Options:**

* `--json` — Emit the tags as JSON rather than a human-readable table
* `--offline` — Skip the network fetch and print whatever's in the cache, without trying canopy first. Useful for fully-offline diagnostic runs



## `bestool canopy backup`

Run a configured backup, driving kopia and reporting to Canopy

**Usage:** `bestool canopy backup [OPTIONS] --type <TYPE>`

###### **Options:**

* `--type <TYPE>` — The backup type to run.

   Must have a definition in the backups directory (a `*.toml` whose `type` matches).
* `--config <DIR>` — Override the registration directory (matching `register`/`export`)
* `--backups-dir <DIR>` — Override the backups definition directory
* `--no-daemon` — Run the backup in this process instead of delegating to the alertd daemon.

   By default, when the daemon is running, the backup is run by it and its progress is streamed here; this forces a local run.
* `--hold` — Keep the capture on this device after the run, as a local rollback point.

   The run is otherwise an ordinary backup. Restoring from the kept capture costs a local copy instead of a full download, which is what makes it useful across an upgrade window that outlasts the upload.

   A kept capture is released only by `bestool canopy hold drop`.
* `--no-upload` — Take the capture and stop there, without a repository.

   Fetches no credentials, contacts no repository, and reports no run; the definition's pre/post hooks and the capture itself are as they would be for an uploading run. Runs in this process, since it needs no daemon.



## `bestool canopy hold`

Manage captures held on this device as local rollback points

**Usage:** `bestool canopy hold <COMMAND>`

###### **Subcommands:**

* `create` — Take a capture and hold it, without touching the repository
* `keep` — Tell a backup that is already running to keep its capture
* `list` — List the captures held on this device
* `drop` — Release a held capture and forget it
* `reattach` — Expose a held capture again where its record says it lives



## `bestool canopy hold create`

Take a capture and hold it, without touching the repository.

Fetches no credentials, contacts no repository, and reports no run, so it cannot start a transfer: this is the whole point of it existing beside `bestool canopy backup --hold --no-upload`, where forgetting the second flag starts one.

The definition's pre/post hooks run and the method prepares its capture exactly as it would for an uploading run, so the hold is the same artefact either way. Release it with `bestool canopy hold drop`.

**Usage:** `bestool canopy hold create [OPTIONS] <TYPE>`

###### **Arguments:**

* `<TYPE>` — The backup type to capture, as named by a def in the backups directory

###### **Options:**

* `--backups-dir <DIR>` — Override the backups definition directory



## `bestool canopy hold keep`

Tell a backup that is already running to keep its capture.

Takes effect when the run finishes; the transfer in progress is not interrupted or restarted, so a run that has already spent hours uploading keeps that work and leaves a local rollback point behind as well.

Only reaches a run hosted by the alertd daemon.

**Usage:** `bestool canopy hold keep --type <TYPE>`

###### **Options:**

* `--type <TYPE>` — The backup type whose running backup should keep its capture



## `bestool canopy hold list`

List the captures held on this device

**Usage:** `bestool canopy hold list`



## `bestool canopy hold drop`

Release a held capture and forget it

**Usage:** `bestool canopy hold drop <ID>`

###### **Arguments:**

* `<ID>` — The hold to release, as shown by `bestool canopy hold list`



## `bestool canopy hold reattach`

Expose a held capture again where its record says it lives.

A hold's mount is made by the process that took it. The daemon that takes one runs in its own mount namespace, so the mount neither outlives the daemon nor is visible to a restore run from a shell. This puts it back.

**Usage:** `bestool canopy hold reattach <ID>`

###### **Arguments:**

* `<ID>` — The hold to expose again, as shown by `bestool canopy hold list`



## `bestool canopy restore`

Restore a backup from Canopy's repository

**Usage:** `bestool canopy restore [OPTIONS] <TYPE> [ID]`

###### **Arguments:**

* `<TYPE>` — The backup type to restore (must have a def in the backups directory)
* `<ID>` — The snapshot id to restore (a prefix is accepted)

###### **Options:**

* `--from-hold <HOLD>` — Restore from a capture held on this device instead of from the repository.

   Reads only local data, so it needs no credentials and downloads nothing. The held capture is left in place, so a restore that fails partway can be attempted again from the same rollback point.

   Takes a hold id, as shown by `bestool canopy hold list`.
* `--in-place` — Restore over the live data without staging a copy of the capture first.

   Writes only what has diverged from the capture, so it needs room for the difference rather than for a second cluster. This is what makes a rollback possible on a host whose volume cannot hold two copies.

   It gives up the atomic swap: no copy of the displaced data is kept, and part-way through, the data is neither its old state nor the captured one. The service is held unstartable until the restore finishes. The hold is untouched, so running the same command again resumes an interrupted one.

   Only a held capture is restored this way: a repository restore downloads the snapshot before it can lay anything down, so it has already spent the room a staged copy needs.
* `--target <PATH>` — Override the destination (the simple method's path); postgresql always targets its configured cluster
* `--clobber-existing-data-yes-i-am-sure` — Proceed even if the destination already contains data (non-interactive)
* `--no-followers` — Restore only the named type, skipping the defs that follow it.

   By default, restoring a type also restores each def that declares `after` on it, from the earliest snapshot of that def's type taken at or after the one being restored, never an earlier one, which could lack content the restored data references.
* `--config <DIR>` — Override the registration directory
* `--backups-dir <DIR>` — Override the backups definition directory



## `bestool canopy kopia`

Run a kopia command against Canopy's repository.

Everything after `--` is passed to kopia verbatim; its output and exit status are the kopia command's own.

**Usage:** `bestool canopy kopia [OPTIONS] --type <TYPE> [KOPIA_ARGS]...`

###### **Arguments:**

* `<KOPIA_ARGS>` — The kopia arguments to run (everything after `--`)

###### **Options:**

* `--type <TYPE>` — The backup type whose credentials to use
* `--purpose <PURPOSE>` — Credential scope: read-only `restore`, or write-without-delete `backup`

  Default value: `restore`

  Possible values:
  - `restore`:
    Read-only credentials
  - `backup`:
    Write-without-delete credentials

* `--config <DIR>` — Override the registration directory



## `bestool canopy unregister`

Erase this machine's canopy enrolment from every place it's stored.

Removes the encrypted registration, the legacy Tamanu identity files (`device-key.pem`, `server-id`), the cached tags, and — when the Tamanu database is reachable — the legacy `deviceKey` / `metaServerId` rows in `local_system_facts`. After this the host can be enrolled afresh with `bestool canopy register`.

A running alertd daemon is asked to restart afterwards so it drops the removed identity; the daemon caches the registration for its lifetime otherwise.

**Usage:** `bestool canopy unregister [OPTIONS]`

###### **Options:**

* `--config <DIR>` — Directory holding the encrypted canopy registration.

   Defaults to the platform's machine-global config directory (`/etc/bestool`, or `%ProgramData%\bestool` on Windows).
* `-y`, `--yes` — Skip the confirmation prompt



## `bestool crypto`

Cryptographic operations

**Usage:** `bestool crypto <COMMAND>`

###### **Subcommands:**

* `decrypt` — Decrypt a file using a secret key or an identity
* `encrypt` — Encrypt a file using a public key or an identity
* `hash` — Checksum files and folders
* `keygen` — Generate an identity (key pair) to encrypt and decrypt files
* `protect` — Encrypt a file using a passphrase
* `reveal` — Decrypt a file using a passphrase



## `bestool crypto decrypt`

Decrypt a file using a secret key or an identity.

Either of `--key-path` or `--key` must be provided.

For symmetric cryptography (using a passphrase), see `protect`/`reveal`.

**Usage:** `bestool crypto decrypt [OPTIONS] <INPUT>`

###### **Arguments:**

* `<INPUT>` — File to be decrypted

###### **Options:**

* `-o`, `--output <OUTPUT>` — Path or filename to write the decrypted file to.

   If the input file has a `.age` extension, this can be automatically derived (by removing the `.age`). Otherwise, this option is required.
* `-k`, `--key-path <KEY_PATH>` — Path to the key or identity file to use for encrypting/decrypting.

   The file can either be:
   - an identity file, which contains both a public and secret key, in age format;
   - a passphrase-protected identity file;
   - a secret key in Bech32 encoding (starts with `AGE-SECRET-KEY`);
   - when encrypting, a public key in Bech32 encoding (starts with `age`).

   Keys can be hybrid post-quantum (as generated by `keygen`) or X25519. Encrypting
   to an X25519 key works, but prints a warning as X25519 keys are deprecated.

   Post-quantum public keys are around two thousand characters long, and are
   shown truncated (with `…`) in the examples below.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   ## Examples

   An identity file:

   ```identity.txt
   # created: 2024-12-20T05:36:10.267871872+00:00
   # public key: age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```

   An passphrase-protected identity file:

   ```identity.txt.age
   age-encryption.org/v1
   -> scrypt BIsqC5QmFKsr4IJmVyHovQ 20
   GKscLTw0+n/z+vktrgcoW5eCh0qCfTkFnbTFLrhvXrI
   --- rFMmV2H+FgP27oaLC6SHQOLy5d5DPGSp2pktFo/AOh8
   U�`OZ�rGЕ~N}Ͷ
   MbE/2m��`aQfl&$QCx
   n:T?#�k!_�ΉIa�Y|�}j[頙߄)JJ{څ1y}cܪB���7�
   ```

   A public key file:

   ```identity.pub
   age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   A secret key file:

   ```identity.key
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-K <KEY>` — The key to use for encrypting/decrypting as a string.

   This does not support the age identity format, only single keys. Keys can be
   hybrid post-quantum or X25519, as for `--key-path`; post-quantum public keys
   are long, so passing them as a file is often more convenient.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   There is no support for password-protected secret keys.

   ## Examples

   With a public key:

   ```console
   --key age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   With a secret key:

   ```console
   --key AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool crypto encrypt`

Encrypt a file using a public key or an identity.

Either of `--key-path` or `--key` must be provided.

For symmetric cryptography (using a passphrase), see `protect`/`reveal`.

**Usage:** `bestool crypto encrypt [OPTIONS] <INPUT>`

###### **Arguments:**

* `<INPUT>` — File to be encrypted

###### **Options:**

* `-o`, `--output <OUTPUT>` — Path or filename to write the encrypted file to.

   By default this is the input file, with `.age` appended.
* `--rm` — Delete input file after encrypting
* `-k`, `--key-path <KEY_PATH>` — Path to the key or identity file to use for encrypting/decrypting.

   The file can either be:
   - an identity file, which contains both a public and secret key, in age format;
   - a passphrase-protected identity file;
   - a secret key in Bech32 encoding (starts with `AGE-SECRET-KEY`);
   - when encrypting, a public key in Bech32 encoding (starts with `age`).

   Keys can be hybrid post-quantum (as generated by `keygen`) or X25519. Encrypting
   to an X25519 key works, but prints a warning as X25519 keys are deprecated.

   Post-quantum public keys are around two thousand characters long, and are
   shown truncated (with `…`) in the examples below.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   ## Examples

   An identity file:

   ```identity.txt
   # created: 2024-12-20T05:36:10.267871872+00:00
   # public key: age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```

   An passphrase-protected identity file:

   ```identity.txt.age
   age-encryption.org/v1
   -> scrypt BIsqC5QmFKsr4IJmVyHovQ 20
   GKscLTw0+n/z+vktrgcoW5eCh0qCfTkFnbTFLrhvXrI
   --- rFMmV2H+FgP27oaLC6SHQOLy5d5DPGSp2pktFo/AOh8
   U�`OZ�rGЕ~N}Ͷ
   MbE/2m��`aQfl&$QCx
   n:T?#�k!_�ΉIa�Y|�}j[頙߄)JJ{څ1y}cܪB���7�
   ```

   A public key file:

   ```identity.pub
   age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   A secret key file:

   ```identity.key
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-K <KEY>` — The key to use for encrypting/decrypting as a string.

   This does not support the age identity format, only single keys. Keys can be
   hybrid post-quantum or X25519, as for `--key-path`; post-quantum public keys
   are long, so passing them as a file is often more convenient.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   There is no support for password-protected secret keys.

   ## Examples

   With a public key:

   ```console
   --key age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   With a secret key:

   ```console
   --key AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool crypto hash`

Checksum files and folders.

This uses the BLAKE3 algorithm and expects digests to be prefixed by `b3:` to be future-proof.

**Usage:** `bestool crypto hash [OPTIONS] <PATHS>...`

###### **Arguments:**

* `<PATHS>` — Paths to files and/or folders to compute a checksum for.

   One path will generate one checksum.

###### **Options:**

* `--check <CHECKS>` — Digests to check the generated ones against.

   Must be provided in the same order as the inputs.
* `-n`, `--no-filenames` — Print just the hashes, not the filenames



## `bestool crypto keygen`

Generate an identity (key pair) to encrypt and decrypt files

This creates a passphrase-protected identity file which contains both public
and secret keys:

```identity.txt
# created: 2024-12-20T05:36:10.267871872+00:00
# public key: age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
```

As well as a plaintext public key file which contains just the public key:

```identity.pub
age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
```

The public key is also printed to stdout.

The keys are hybrid post-quantum (ML-KEM-768 with X25519). The public key is
around two thousand characters long, and is shown truncated (with `…`) above.
Decrypting files encrypted to it needs a version of bestool, algae or age
recent enough to support post-quantum keys.

By default this command prompts for a passphrase. This can be disabled with
`--plaintext`; the default path `identity.txt` instead of `identity.txt.age`
is used if `--output` isn't given, and the contents will be in plain text
(in the format shown above).

On encrypting machines (e.g. servers uploading backups), you should always
prefer to store _just_ the public key, and only upload and use the
passphrase-protected identity file as necessary, deleting it afterwards.

Identity files (both plaintext and passphrase-protected) generated by this
command are compatible with the `age` CLI tool. Note that the reverse might
not be true (there are age-generated identities that this tool cannot handle).

**Usage:** `bestool crypto keygen [OPTIONS]`

###### **Options:**

* `-o`, `--output <OUTPUT>` — Path to write the identity file to.

   Defaults to identity.txt.age, and to identity.txt if --plaintext is given.
* `--public <PUBLIC_PATH>` — Path to write the public key file to.

   Set to a single hyphen (`-`) to disable writing this file; the public key will be printed to stdout in any case.

  Default value: `identity.pub`
* `--plaintext` — INSECURE: write a plaintext identity
* `-R`, `--random-passphrase` — Generate a random passphrase.

   Instead of entering a passphrase yourself, this will generate one with random words (from the Minilock wordlist) and print it out for you.
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool crypto protect`

Encrypt a file using a passphrase.

Whenever possible, prefer to use `encrypt` and `decrypt` with identity files (public key cryptography).

This utility may also be used to convert a plaintext identity file into a passphrase-protected one.

**Usage:** `bestool crypto protect [OPTIONS] <INPUT>`

###### **Arguments:**

* `<INPUT>` — File to be encrypted

###### **Options:**

* `-o`, `--output <OUTPUT>` — Path or filename to write the encrypted file to.

   By default this is the input file, with `.age` appended.
* `--rm` — Delete input file after encrypting
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool crypto reveal`

Decrypt a file using a passphrase.

Whenever possible, prefer to use `encrypt` and `decrypt` with identity files (public key cryptography).

This utility may also be used to convert a passphrase-protected identity file into a plaintext one.

**Usage:** `bestool crypto reveal [OPTIONS] <INPUT>`

###### **Arguments:**

* `<INPUT>` — File to be decrypted

###### **Options:**

* `-o`, `--output <OUTPUT>` — Path or filename to write the decrypted file to.

   If the input file has a `.age` extension, this can be automatically derived (by removing the `.age`). Otherwise, this option is required.
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool file`

File utilities

**Usage:** `bestool file <COMMAND>`

###### **Subcommands:**

* `join` — Join a split file
* `split` — Split a file into fixed-size chunks



## `bestool file join`

Join a split file.

This is the counter to `bestool file split`.

Chunked files can be joined very simply using `cat`. However, this will not verify integrity. This subcommand checks that all chunks are present, that each chunk matches its checksum, and that the whole file matches that checksum as well, while writing the joined file.

As a result, it is also quite a bit slower than `cat`; if you trust the input, you may want to use that instead for performance.

**Usage:** `bestool file join <INPUT> [OUTPUT]`

###### **Arguments:**

* `<INPUT>` — Path to the directory of chunks to be joined
* `<OUTPUT>` — Path to the output directory or file.

   If a directory is given, this cannot be the same directory as contains the input chunked directory; the name of the directory will be used as the output filename.

   If not provided, and stdout is NOT a terminal, the output will be streamed there. Note that in that case, you should pay attention to the exit code: if it is not success, integrity checks may have failed and you should discard the obtained output.



## `bestool file split`

Split a file into fixed-size chunks.

We sometimes deal with very large files. Uploading them in one go over an unreliable connection can be a painful experience, and in some cases not succeed. This option provides a lo-fi solution to the problem, by splitting a file into smaller chunks. It is then a lot easier to upload the chunks and retry on error or after network failures by re-uploading chunks missing on the remote; `rclone sync` can do this for example.

The file chunks are written into a directory named after the original file, including the extension. This makes the remote's job simpler: take all the chunks and re-assemble into one file, naming it the same as the containing directory.

A metadata file is also written. This is a JSON file which contains the number of chunks created, a checksum over the whole file, and a checksum for each chunk. This can be used by the re-assembler to check whether all chunks are available, and verify integrity. The `join` sibling subcommand provides such a re-assembler, or you can simply use `cat` (without integrity checks).

The checksums are compatible with the ones written and verified by the `crypto hash` subcommand.

**Usage:** `bestool file split [OPTIONS] <INPUT> <OUTPUT>`

###### **Arguments:**

* `<INPUT>` — Path to the file to be split
* `<OUTPUT>` — Path to the output directory.

   Cannot be the same directory as contains the input file.

###### **Options:**

* `-s`, `--size <SIZE>` — The chunk size in mibibytes.

   Takes a non-zero integer size in mibibytes.

   If not present, the default is to pick a chunk size between 8 MiB and 64 MiB inclusive, such that the input file is divided in 1000 chunks. The resulting size is rounded to the nearest 8 KiB, to make copying and disk usage more efficient.



## `bestool iti`

Tamanu Iti subcommands

**Usage:** `bestool iti <COMMAND>`

###### **Subcommands:**

* `battery` — Get battery information from the X1201 board
* `improv-wifi` — Run the Improv-Wi-Fi BLE peripheral so a phone or browser can provision the device's Wi-Fi
* `lcd` — Control an LCD screen
* `sparks` — Display CPU and memory usage as spark lines on the LCD
* `temperature` — Get core temperature from the Raspberry Pi



## `bestool iti battery`

Get battery information from the X1201 board

**Usage:** `bestool iti battery [OPTIONS] [ZMQ_SOCKET]`

###### **Arguments:**

* `<ZMQ_SOCKET>` — ZMQ socket to use for screen updates

  Default value: `tcp://[::1]:2009`

###### **Options:**

* `--json` — Output in JSON format
* `--update-screen <UPDATE_SCREEN>` — Update screen with battery status.

   Argument is the Y position of the battery status. The X position is always 240 (right edge).

   With --estimate, this will also print the time remaining on the left edge (X=20).
* `--watch <WATCH>` — Keep updating at an interval.

   Syntax is a number followed by a unit, such as "5s" or "1m".
* `--estimate` — With --watch, also estimate charging rate and time remaining.

   The first round will be estimate-less, as it is used to gather data. After that, the rate and time remaining (in seconds in the JSON output) are calculated on a rolling basis.



## `bestool iti improv-wifi`

Run the Improv-Wi-Fi BLE peripheral so a phone or browser can provision the device's Wi-Fi.

Uses BlueZ for BLE and NetworkManager for Wi-Fi configuration.

Default mode is a long-running daemon that advertises only on demand (a fresh device with no Wi-Fi config advertises immediately for first-boot provisioning; once provisioned, the device stays idle until a long-press on `--auth-gpio` re-enters provisioning mode). Use `--one-shot` for the legacy single-provisioning behaviour.

**Usage:** `bestool iti improv-wifi [OPTIONS]`

###### **Options:**

* `--adapter <ADAPTER>` — Bluetooth adapter to use (e.g. `hci0`). Defaults to the system's first powered adapter
* `--local-name <LOCAL_NAME>` — Local name advertised over BLE. Defaults to the system hostname
* `--device-name <DEVICE_NAME>` — Device name reported in Device Info / Device Name commands. Defaults to the system hostname
* `--auth-stdin` — Authorise when a line is received on stdin (the line content is ignored).

   When set, the device starts in `AuthorizationRequired` and only accepts credentials after the first line on stdin. Only valid with `--one-shot`.
* `--auth-gpio <AUTH_GPIO>` — Authorise on a button press on this BCM GPIO pin.

   The pin is configured as input with the internal pull-up resistor; wire a momentary switch from the pin to GND.

   In default (daemon) mode this is the long-press trigger to enter provisioning mode and the short-press trigger to authorise an in-progress session. In `--one-shot` mode any press authorises the single session.
* `--auth-gpio-debounce <AUTH_GPIO_DEBOUNCE>` — Debounce window for `--auth-gpio`

  Default value: `50ms`
* `--auth-gpio-long-press <AUTH_GPIO_LONG_PRESS>` — Hold time on `--auth-gpio` that counts as a long press (daemon mode only)

  Default value: `3s`
* `--auth-timeout <AUTH_TIMEOUT>` — How long an authorisation stays valid before the device reverts to `AuthorizationRequired`. If unset, the device stays authorised until provisioned or shut down
* `--no-auth` — Skip authorisation gating: start the advertising session in `Authorized` and accept credentials from any device in BLE range without requiring a button press or stdin input.

   SECURITY WARNING: this removes the physical-presence guarantee. Any device in BLE range during an advertising session can overwrite the device's Wi-Fi configuration. Requires `--one-shot`.
* `--always` — Run even if Wi-Fi is already connected.

   In `--one-shot` mode, the command exits cleanly when NetworkManager reports the Wi-Fi device is in the `Activated` state. Pass this flag to override that check.
* `--one-shot` — Run a single provisioning session and exit, instead of staying alive as a daemon.

   SECURITY WARNING: while running, the device advertises over BLE until it is provisioned, expanding the BLE attack surface. The default daemon mode is invisible after provisioning and only re-enters advertising on a long-press of `--auth-gpio`.



## `bestool iti lcd`

Control an LCD screen.

This is made for Waveshare's 1.69 inch LCD display, connected over SPI to a Raspberry Pi.

See more info about it here: https://www.waveshare.com/wiki/1.69inch_LCD_Module

You'll want to set up SPI's buffer size by adding `spidev.bufsiz=131072` to `/boot/firmware/cmdline.txt`, otherwise you'll get "Message too long" errors.

**Usage:** `bestool iti lcd [OPTIONS] [ZMQ_SOCKET] <COMMAND>`

###### **Subcommands:**

* `serve` — Start the LCD display server
* `send` — Send an arbitrary JSON message to the display server
* `clear` — Set all pixels to a single color
* `on` — Turn the display on
* `off` — Turn the display off

###### **Arguments:**

* `<ZMQ_SOCKET>` — ZMQ socket to use for JSON screen updates

  Default value: `tcp://[::1]:2009`

###### **Options:**

* `--spi <SPI>` — SPI port to use

  Default value: `0`
* `--backlight <BACKLIGHT>` — GPIO pin number for the display's backlight control pin

  Default value: `18`
* `--reset <RESET>` — GPIO pin number for the display's reset pin

  Default value: `27`
* `--dc <DC>` — GPIO pin number for the display's data/command pin

  Default value: `25`
* `--ce <CE>` — SPI CE number for the display's chip select pin

  Default value: `0`
* `--frequency <FREQUENCY>` — SPI frequency in Hz

  Default value: `20000000`



## `bestool iti lcd serve`

Start the LCD display server.

This will initiatialize the LCD display, listen for JSON messages on a ZMQ REP socket, and update the display based on the contents of the messages.

Note that enabling trace-level (`-vvv`) logging will considerably slow down screen updates, as it will log every command sent to the screen, which can be considerable for complex layouts and text.

**Usage:** `bestool iti lcd serve`



## `bestool iti lcd send`

Send an arbitrary JSON message to the display server.

This is useful for debugging or testing the display server, or for interacting with the screen without a ZMQ client.

The message can be provided either as the first argument, or over stdin.

The message will be validated by the client to avoid sending malformed messages to the server. The command sends the message to the display server, then waits for a reply and prints it if non-empty.

**Usage:** `bestool iti lcd send [MESSAGE]`

###### **Arguments:**

* `<MESSAGE>` — JSON message to send



## `bestool iti lcd clear`

Set all pixels to a single color.

The command sends the message to the display server, then waits for a reply and prints it if non-empty.

**Usage:** `bestool iti lcd clear [RED] [GREEN] [BLUE]`

###### **Arguments:**

* `<RED>` — Red value for the background color

  Default value: `0`
* `<GREEN>` — Green value for the background color

  Default value: `0`
* `<BLUE>` — Blue value for the background color

  Default value: `0`



## `bestool iti lcd on`

Turn the display on.

This wakes the display, turns on the backlight, and shows the current screen contents.

The LCD must then rest for 120ms before any further commands can be sent.

The command sends the message to the display server, then waits for a reply and prints it if non-empty.

**Usage:** `bestool iti lcd on`



## `bestool iti lcd off`

Turn the display off.

This turns off the backlight and puts the display to sleep, which uses less power.

The LCD must then rest for 5ms before any further commands can be sent.

The command sends the message to the display server, then waits for a reply and prints it if non-empty.

**Usage:** `bestool iti lcd off`



## `bestool iti sparks`

Display CPU and memory usage as spark lines on the LCD

**Usage:** `bestool iti sparks [OPTIONS] [ZMQ_SOCKET]`

###### **Arguments:**

* `<ZMQ_SOCKET>` — ZMQ socket to use for screen updates

  Default value: `tcp://[::1]:2009`

###### **Options:**

* `--y <Y>` — Y position of the gauges

  Default value: `30`
* `--h <H>` — Height of the gauges

  Default value: `27`
* `--interval <INTERVAL>` — Refresh interval

  Default value: `10s`



## `bestool iti temperature`

Get core temperature from the Raspberry Pi

**Usage:** `bestool iti temperature [OPTIONS] [ZMQ_SOCKET]`

###### **Arguments:**

* `<ZMQ_SOCKET>` — ZMQ socket to use for screen updates

  Default value: `tcp://[::1]:2009`

###### **Options:**

* `--json` — Output in JSON format
* `--update-screen <UPDATE_SCREEN>` — Update screen with temperature.

   Argument is the Y position of the temperature display. The X position is always 240 (right edge).
* `--watch <WATCH>` — Keep updating at an interval.

   Syntax is a number followed by a unit, such as "5s" or "1m".



## `bestool kopia`

Operate on a kopia repository.

Wraps the `kopia` CLI to add ergonomics for our deployments: defaults scoped to the current host, snapshot pickers, and on Linux a transparent re-exec under the system `kopia` user so the operator doesn't need to remember `sudo -u kopia`.

**Usage:** `bestool kopia [OPTIONS] <COMMAND>`

###### **Subcommands:**

* `info` — Show kopia repository connection status
* `list` — List kopia snapshots, defaulting to those from this host
* `mount` — Mount a kopia snapshot read-only via FUSE
* `restore` — Restore a kopia snapshot to a destination directory

###### **Options:**

* `--no-sudo` — Don't auto re-exec under the `kopia` user on Linux.

   By default, when running as a non-`kopia` user on Linux and the system kopia install is present, the command re-execs itself via `sudo -u kopia --` so it can read the system kopia config (which is owned by the `kopia` user). This flag opts out — useful when you've set up your own kopia config under your own user account.
* `--kopia-bin <PATH>` — Override the kopia binary location.

   By default the command searches for `kopia` in `PATH`, then falls back to known KopiaUI install locations on Windows.



## `bestool kopia info`

Show kopia repository connection status.

Wraps `kopia repository status`. Useful as a quick check that the configured repository is reachable and we're connected.

**Usage:** `bestool kopia info`



## `bestool kopia list`

List kopia snapshots, defaulting to those from this host

**Usage:** `bestool kopia list [OPTIONS]`

###### **Options:**

* `--all` — List snapshots from every host (otherwise: only this hostname)
* `--source-host <HOST>` — Filter by source host. Defaults to this machine's hostname
* `--tag <KEY:VALUE>` — Filter by tag. Repeatable. Format: `key:value`
* `--path <SUBSTR>` — Filter snapshots whose source path contains this substring (case-insensitive)
* `--since <DURATION>` — Only show snapshots taken within this duration (e.g. `24h`, `7d`)
* `-n`, `--limit <N>` — Cap to the N most recent matches
* `--json` — Emit machine-readable JSON instead of a table



## `bestool kopia mount`

Mount a kopia snapshot read-only via FUSE.

Snapshot selection mirrors `restore`: explicit `--snapshot ID`, `--latest` (which requires `--tag` or `--path`), or an interactive picker over the filter flags when neither is given.

**Usage:** `bestool kopia mount [OPTIONS] <MOUNTPOINT>`

###### **Arguments:**

* `<MOUNTPOINT>` — Mountpoint. The directory must exist and be empty (kopia requirement)

###### **Options:**

* `--snapshot <ID>` — Snapshot ID (full or short prefix). Without this or `--latest`, the command opens an interactive picker
* `--latest` — Use the newest matching snapshot without prompting.

   Requires at least one of `--tag` or `--path` so the "newest" is unambiguous — a kopia repo holds many kinds of snapshots and "the latest one for this host" would otherwise pick whichever ran most recently, regardless of what it was backing up.
* `--source-host <HOST>` — Filter: source host. Defaults to this host
* `--all` — Filter: list snapshots from every host
* `--tag <KEY:VALUE>` — Filter: tag. Repeatable. Format: `key:value`
* `--path <SUBSTR>` — Filter: source path substring (case-insensitive)
* `--since <DURATION>` — Filter: only snapshots within this duration (e.g. `24h`, `7d`)
* `--background` — Detach the mount process and return immediately. Unix-only; on Windows the kopia mount stays in foreground regardless



## `bestool kopia restore`

Restore a kopia snapshot to a destination directory.

Without `--snapshot` or `--latest`, opens an interactive picker over the matching snapshots (filtered by `--source-host` / `--tag` / `--path` / `--since`). `--latest` picks the newest match without prompting — required when stdout isn't a terminal, and requires `--tag` or `--path` so the chosen snapshot is unambiguous.

**Usage:** `bestool kopia restore [OPTIONS] <DESTINATION>`

###### **Arguments:**

* `<DESTINATION>` — Destination directory. Kopia creates this directory; with `--overwrite` it'll restore into an existing one

###### **Options:**

* `--snapshot <ID>` — Snapshot ID (full or short prefix). Without this or `--latest`, the command opens an interactive picker
* `--latest` — Use the newest matching snapshot without prompting.

   Requires at least one of `--tag` or `--path` so the "newest" is unambiguous — a kopia repo holds many kinds of snapshots and "the latest one for this host" would otherwise pick whichever ran most recently, regardless of what it was backing up.
* `--source-host <HOST>` — Filter: source host. Defaults to this host
* `--all` — Filter: list snapshots from every host
* `--tag <KEY:VALUE>` — Filter: tag. Repeatable. Format: `key:value`
* `--path <SUBSTR>` — Filter: source path substring (case-insensitive)
* `--since <DURATION>` — Filter: only snapshots within this duration (e.g. `24h`, `7d`)
* `--dry-run` — Resolve the snapshot to restore and print it — don't invoke `kopia snapshot restore`
* `--overwrite` — Allow restoring into a destination that already exists or already has files. Passes `--overwrite-directories --overwrite-files` to kopia
* `--no-space-check` — Skip the pre-flight free-space check.

   By default the command compares the snapshot's stated size against the available free space on the destination's filesystem and refuses to proceed if the snapshot won't fit. Pass this to skip the check — useful when the snapshot's recorded size is an over-estimate (kopia can deduplicate within and across snapshots, so the actual restored bytes may be less than the summed size).
* `--json` — Emit the resolved snapshot as JSON on stdout (works with `--dry-run`)



## `bestool rdp`

Windows RDP session tooling

**Usage:** `bestool rdp <COMMAND>`

###### **Subcommands:**

* `monitor` — Watch RDP sessions and notify on fast user-switch ("kick")
* `service` — Install, remove, start, stop, or query the `bestool-rdp-monitor` Windows Service. All subcommands except `status` require Administrator rights



## `bestool rdp monitor`

Watch RDP sessions and notify on fast user-switch ("kick").

Runs a long-lived loop that polls the TerminalServices event log for session connect/disconnect events, cross-references source IPs with Tailscale to identify users, and raises a Windows toast on the incoming session when a different user was connected moments before.

Intended to run as a Windows service or startup task with sufficient privilege to read the TerminalServices-LocalSessionManager log (typically LocalSystem or Administrators).

**Usage:** `bestool rdp monitor [OPTIONS]`

###### **Options:**

* `--audit-log <AUDIT_LOG>` — Path to append-only JSONL audit log of every RDP session event

  Default value: `C:\ProgramData\bestool\rdp-audit.jsonl`
* `--poll-interval <POLL_INTERVAL>` — Seconds between event log polls

  Default value: `3`
* `--kick-window <KICK_WINDOW>` — Max seconds between a disconnect and a new logon to count as a "kick" and raise a toast

  Default value: `60`



## `bestool rdp service`

Install, remove, start, stop, or query the `bestool-rdp-monitor` Windows Service. All subcommands except `status` require Administrator rights

**Usage:** `bestool rdp service <COMMAND>`

###### **Subcommands:**

* `install` — Register the service with the Service Control Manager (auto-start)
* `uninstall` — Remove the service from the Service Control Manager
* `start` — Start the installed service
* `stop` — Stop the running service
* `status` — Print the current service state



## `bestool rdp service install`

Register the service with the Service Control Manager (auto-start)

**Usage:** `bestool rdp service install [OPTIONS]`

###### **Options:**

* `--audit-log <AUDIT_LOG>` — Path to append-only JSONL audit log of every RDP session event
* `--poll-interval <POLL_INTERVAL>` — Seconds between event log polls
* `--kick-window <KICK_WINDOW>` — Max seconds between a disconnect and a new logon to count as a "kick"



## `bestool rdp service uninstall`

Remove the service from the Service Control Manager

**Usage:** `bestool rdp service uninstall`



## `bestool rdp service start`

Start the installed service

**Usage:** `bestool rdp service start`



## `bestool rdp service stop`

Stop the running service

**Usage:** `bestool rdp service stop`



## `bestool rdp service status`

Print the current service state

**Usage:** `bestool rdp service status`



## `bestool self-update`

Update this bestool.

Alias: self

**Usage:** `bestool self-update [OPTIONS]`

###### **Options:**

* `--version <VERSION>` — Version to update to

  Default value: `latest`
* `--target <TARGET>` — Target to download.

   Usually the auto-detected default is fine, in rare cases you may need to override it.
* `--from-file <FROM_FILE>` — Update from a local file instead of downloading a release.

   The file is copied into place over the running binary. When set, version resolution, download, and signature verification are all skipped, and the `--version`/`--target` inputs are ignored.
* `--temp-dir <TEMP_DIR>` — Temporary directory to download to.

   Defaults to the system temp directory.
* `--force` — Force reinstall, even if already on the latest version or installed via package manager



## `bestool ssh`

SSH helpers

**Usage:** `bestool ssh <COMMAND>`

###### **Subcommands:**

* `add-key` — Add a public key to the current user's authorized_keys file



## `bestool ssh add-key`

Add a public key to the current user's authorized_keys file.

On Unix, this is equivalent to `echo 'public key' >> ~/.ssh/authorized_keys`, except that this command will check public keys are well-formed and will never accidentally overwrite the file.

On Windows, this behaves differently whether the current user is a regular user or an administrator, as the file that needs to be written is different. Additionally, it will ensure that file ACLs are correct when used for administrators.

This tool will obtain an exclusive lock on the file to prevent concurrent modification, which could result in a loss of data. It will also check the validity of the file before writing it.

**Usage:** `bestool ssh add-key <KEYS>...`

###### **Arguments:**

* `<KEYS>` — SSH public key to add.

   Multiple keys may be provided, which will behave the same as calling this command multiple times with each different key.

   Keys that already exist are automatically excluded so they're not written twice.



## `bestool tamanu`

Interact with Tamanu.

Alias: t

**Usage:** `bestool tamanu [OPTIONS] <COMMAND>`

###### **Subcommands:**

* `alertd` — Run the healthcheck daemon
* `artifacts` — List available artifacts for a Tamanu version
* `backup` — Backup a local Tamanu database to a single file
* `backup-configs` — Backup local Tamanu-related config files to a zip archive
* `config` — Find and print the current Tamanu config
* `config-key-path` — Print where this host keeps the Tamanu config key
* `db-url` — Generate a DATABASE_URL connection string
* `doctor` — Gather server info + healthchecks for a Tamanu install
* `download` — Download Tamanu artifacts
* `find` — Find Tamanu installations
* `logs` — Tail logs for tamanu services and (optionally) the caddy and postgres
pseudo-services.
* `pre-upgrade` — Prepare this server for upgrading Tamanu to a new version
* `psql` — Connect to Tamanu's database
* `sync` — Trigger a manual sync on a facility server and watch it run.
* `tags` — Fetch this device's tags from canopy.
* `restart` — Rolling-restart all running tamanu services.
* `start` — Normalise tamanu services to the expected running state.
* `status` — Report on tamanu services: what's expected vs what's actually running.
* `stop` — Stop running tamanu services.

###### **Options:**

* `--root <ROOT>` — Tamanu root to operate in



## `bestool tamanu alertd`

Run the healthcheck daemon

Periodically runs the doctor healthcheck sweep and posts the result to
canopy. On a Tamanu host, database and device-key configuration is read from
Tamanu's config files; on other hosts the daemon still runs and posts
sweeps, with every Tamanu-dependent check skipped.

**Usage:** `bestool tamanu alertd <COMMAND>`

###### **Subcommands:**

* `run` — Run the healthcheck daemon
* `status` — Show status and health of a running daemon
* `logs` — Show the daemon's log entries
* `reload` — Reload a running daemon
* `restart` — Restart a running daemon



## `bestool tamanu alertd run`

Run the healthcheck daemon

Starts the daemon which runs the doctor healthcheck sweep on a schedule and posts the result to canopy.

**Usage:** `bestool tamanu alertd run [OPTIONS]`

###### **Options:**

* `--glob <GLOB>` — Deprecated, does nothing.

   Previously selected the alert definition files to load. The daemon no longer loads alert definitions; the option is still accepted so existing invocations keep working until they are migrated.
* `--no-server` — Disable the HTTP server
* `--server-addr <SERVER_ADDR>` — HTTP server bind address(es)

   Can be provided multiple times. The server will attempt to bind to each address in order until one succeeds. Defaults to [::1]:8271 and 127.0.0.1:8271
* `--watchdog-timeout <WATCHDOG_TIMEOUT>` — Watchdog timeout in seconds

   If no task reports activity within this many seconds, the daemon will exit so the service manager can restart it. Defaults to 600 (10 minutes).

  Default value: `600`
* `--no-watchdog` — Disable the watchdog

   By default, the daemon will exit if no task activity is detected within the watchdog timeout. This flag disables that behaviour.
* `--permit-cert-user <USER>` — User permitted to fetch a canopy-issued certificate, beyond root

   The certificate endpoint hands out a private key, so it identifies its caller. The superuser may always fetch one; this names one further user, which is the user the front end runs as (commonly `caddy`). Takes a name or a numeric uid.



## `bestool tamanu alertd status`

Show status and health of a running daemon

Connects to the running daemon's HTTP API and displays version, uptime, health, and watchdog information. Exits with code 1 if the daemon is unhealthy.

**Usage:** `bestool tamanu alertd status [OPTIONS]`

###### **Options:**

* `--server-addr <SERVER_ADDR>` — HTTP server address(es) to try

   Can be provided multiple times. Will attempt to connect to each address in order until one succeeds. Defaults to [::1]:8271 and 127.0.0.1:8271



## `bestool tamanu alertd logs`

Show the daemon's log entries

Prints the most recent entries, then follows new ones as they're written until interrupted. Reads from where the service writes its logs (the log files under %ProgramData%\bestool\logs on Windows, the journal on Linux), so it works while the daemon is down.

**Usage:** `bestool tamanu alertd logs [OPTIONS]`

###### **Options:**

* `-n`, `--lines <LINES>` — How many recent entries to print before following

  Default value: `50`
* `--no-follow` — Print the recent entries and exit, instead of following new ones



## `bestool tamanu alertd reload`

Reload a running daemon

Asks the daemon to re-register backup capabilities and pick up changes under /etc/bestool/backups, without restarting.

**Usage:** `bestool tamanu alertd reload [OPTIONS]`

###### **Options:**

* `--server-addr <SERVER_ADDR>` — HTTP server address(es) to try (defaults to [::1]:8271 and 127.0.0.1:8271)



## `bestool tamanu alertd restart`

Restart a running daemon

Asks the daemon to exit so the service manager restarts it — e.g. to pick up a freshly-installed bestool binary.

**Usage:** `bestool tamanu alertd restart [OPTIONS]`

###### **Options:**

* `--server-addr <SERVER_ADDR>` — HTTP server address(es) to try (defaults to [::1]:8271 and 127.0.0.1:8271)



## `bestool tamanu artifacts`

List available artifacts for a Tamanu version.

Fetches and displays the available artifacts (downloads) for a specific Tamanu version.

Alias: art

**Usage:** `bestool tamanu artifacts [OPTIONS] <VERSION>`

###### **Arguments:**

* `<VERSION>` — Version to list artifacts for

###### **Options:**

* `-p`, `--platform <PLATFORM>` — Platform to list artifacts for.

   Use `host` (default) for the auto-detected current platform, `container` for container artifacts, `os-arch` for specific targets (e.g., `linux-x86_64`), and `all` to list all platforms.

  Default value: `host`



## `bestool tamanu backup`

Backup a local Tamanu database to a single file.

This finds the database from the Tamanu's configuration. The output will be written to a file "{current_datetime}-{host_name}-{database_name}.dump".

By default, this excludes tables "sync_snapshots.*" and "fhir.jobs".

If `--key` or `--key-file` is provided, the backup file will be encrypted. Note that this is done by first writing the plaintext backup file to disk, then encrypting, and finally deleting the original. That effectively requires double the available disk space, and the plaintext file is briefly available on disk. This limitation may be lifted in the future.

Alias: b

**Usage:** `bestool tamanu backup [OPTIONS] [ARGS]...`

###### **Arguments:**

* `<ARGS>` — Additional, arbitrary arguments to pass to "pg_dump"

   If it has dashes (like "--password pass"), you need to prefix this with two dashes:

   ```plain
   bestool tamanu backup -- --password pass
   ```

###### **Options:**

* `--compression-level <COMPRESSION_LEVEL>` — The compression level to use.

   This is simply passed to the "--compress" option of "pg_dump".

  Default value: `3`
* `--write-to <WRITE_TO>` — The destination directory the output will be written to

  Default value: `/opt/tamanu-backup`
* `--then-copy-to <THEN_COPY_TO>` — The file path to copy the written backup.

   The backup will stay as is in "write_to".
* `--then-split <THEN_SPLIT>` — Split the copied file into fixed-sized chunks.

   This is the same as the subcommand `bestool file split`, and the argument is the same as its `--size` option (integer size in mibibytes), except for the special value `0` which behaves as when the upstream subcommand's `--size` option is not provided (size auto-determination).

   Splitting happens after encryption, if enabled.
* `--lean` — Take a lean backup instead.

   The lean backup excludes more tables: "logs.*", "reporting.*" and "public.attachments".

   These thus are not suitable for recovery, but can be used for analysis.

  Default value: `false`
* `--keep-days <KEEP_DAYS>` — Delete backups and copies that are older than N days.

   Only files with the `.dump` or the `.dump.age` extensions are deleted. Subfolders are not recursed into.

   If this option is not provided, a single backup is taken and no deletions are executed.

   Backup deletion always occurs after the backup is taken, so that if the process fails for some reason, existing (presumed valid) backups remain.

   If `--then-copy-to` is provided, also deletes backup files there.
* `-k`, `--key-path <KEY_PATH>` — Path to the key or identity file to use for encrypting/decrypting.

   The file can either be:
   - an identity file, which contains both a public and secret key, in age format;
   - a passphrase-protected identity file;
   - a secret key in Bech32 encoding (starts with `AGE-SECRET-KEY`);
   - when encrypting, a public key in Bech32 encoding (starts with `age`).

   Keys can be hybrid post-quantum (as generated by `keygen`) or X25519. Encrypting
   to an X25519 key works, but prints a warning as X25519 keys are deprecated.

   Post-quantum public keys are around two thousand characters long, and are
   shown truncated (with `…`) in the examples below.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   ## Examples

   An identity file:

   ```identity.txt
   # created: 2024-12-20T05:36:10.267871872+00:00
   # public key: age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```

   An passphrase-protected identity file:

   ```identity.txt.age
   age-encryption.org/v1
   -> scrypt BIsqC5QmFKsr4IJmVyHovQ 20
   GKscLTw0+n/z+vktrgcoW5eCh0qCfTkFnbTFLrhvXrI
   --- rFMmV2H+FgP27oaLC6SHQOLy5d5DPGSp2pktFo/AOh8
   U�`OZ�rGЕ~N}Ͷ
   MbE/2m��`aQfl&$QCx
   n:T?#�k!_�ΉIa�Y|�}j[頙߄)JJ{څ1y}cܪB���7�
   ```

   A public key file:

   ```identity.pub
   age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   A secret key file:

   ```identity.key
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-K <KEY>` — The key to use for encrypting/decrypting as a string.

   This does not support the age identity format, only single keys. Keys can be
   hybrid post-quantum or X25519, as for `--key-path`; post-quantum public keys
   are long, so passing them as a file is often more convenient.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   There is no support for password-protected secret keys.

   ## Examples

   With a public key:

   ```console
   --key age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   With a secret key:

   ```console
   --key AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool tamanu backup-configs`

Backup local Tamanu-related config files to a zip archive.

The output will be written to a file "{current_datetime}-{host_name}.config.zip".

If `--key` or `--key-file` is provided, the backup file will be encrypted. Note that this is done by first writing the plaintext backup file to disk, then encrypting, and finally deleting the original. That effectively requires double the available disk space, and the plaintext file is briefly available on disk. This limitation may be lifted in the future.

**Usage:** `bestool tamanu backup-configs [OPTIONS]`

###### **Options:**

* `--write-to <WRITE_TO>` — The destination directory the output will be written to

  Default value: `/opt/tamanu-backup/config`
* `--then-copy-to <THEN_COPY_TO>` — The file path to copy the written backup.

   The backup will stay as is in "write_to".
* `--keep-days <KEEP_DAYS>` — Delete backups and copies that are older than N days.

   Only files with the `.config.zip` or the `.config.zip.age` extensions are deleted. Subfolders are not recursed into.

   If this option is not provided, a single backup is taken and no deletions are executed.

   Backup deletion always occurs after the backup is taken, so that if the process fails for some reason, existing (presumed valid) backups remain.

   If `--then-copy-to` is provided, also deletes backup files there.
* `-k`, `--key-path <KEY_PATH>` — Path to the key or identity file to use for encrypting/decrypting.

   The file can either be:
   - an identity file, which contains both a public and secret key, in age format;
   - a passphrase-protected identity file;
   - a secret key in Bech32 encoding (starts with `AGE-SECRET-KEY`);
   - when encrypting, a public key in Bech32 encoding (starts with `age`).

   Keys can be hybrid post-quantum (as generated by `keygen`) or X25519. Encrypting
   to an X25519 key works, but prints a warning as X25519 keys are deprecated.

   Post-quantum public keys are around two thousand characters long, and are
   shown truncated (with `…`) in the examples below.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   ## Examples

   An identity file:

   ```identity.txt
   # created: 2024-12-20T05:36:10.267871872+00:00
   # public key: age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```

   An passphrase-protected identity file:

   ```identity.txt.age
   age-encryption.org/v1
   -> scrypt BIsqC5QmFKsr4IJmVyHovQ 20
   GKscLTw0+n/z+vktrgcoW5eCh0qCfTkFnbTFLrhvXrI
   --- rFMmV2H+FgP27oaLC6SHQOLy5d5DPGSp2pktFo/AOh8
   U�`OZ�rGЕ~N}Ͷ
   MbE/2m��`aQfl&$QCx
   n:T?#�k!_�ΉIa�Y|�}j[頙߄)JJ{څ1y}cܪB���7�
   ```

   A public key file:

   ```identity.pub
   age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   A secret key file:

   ```identity.key
   AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-K <KEY>` — The key to use for encrypting/decrypting as a string.

   This does not support the age identity format, only single keys. Keys can be
   hybrid post-quantum or X25519, as for `--key-path`; post-quantum public keys
   are long, so passing them as a file is often more convenient.

   When encrypting and provided with a secret key, the corresponding public key
   will be derived first; there is no way to encrypt with a secret key such that
   a file is decodable with the public key.

   There is no support for password-protected secret keys.

   ## Examples

   With a public key:

   ```console
   --key age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef…
   ```

   With a secret key:

   ```console
   --key AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR
   ```
* `-P`, `--passphrase-path <PASSPHRASE_PATH>` — Path to a file containing a passphrase.

   The contents of the file will be trimmed of whitespace.
* `--insecure-passphrase <INSECURE_PASSPHRASE>` — A passphrase as a string.

   This is extremely insecure, only use when there is no other option. When on an interactive terminal, make sure to wipe this command line from your history, or better yet not record it in the first place (in Bash you often can do that by prepending a space to your command).



## `bestool tamanu config`

Find and print the current Tamanu config.

Alias: c

**Usage:** `bestool tamanu config [OPTIONS]`

###### **Options:**

* `-p`, `--package <PACKAGE>` — Package to look at

   If not provided, will look first for central then facility package.
* `-c`, `--compact` — Print compact JSON instead of pretty
* `-n`, `--or-null` — Print null if key not found
* `-k`, `--key <KEY>` — Path to a subkey
* `-r`, `--raw` — If the value is a string, print it directly (without quotes)



## `bestool tamanu config-key-path`

Print where this host keeps the Tamanu config key.

The key encrypts every value in `local_system_secrets`: the settings PSK (and so every secret setting), the device key, and a facility's sync password. A database restored onto a host holding a different key reads none of them.

A bare-metal or Windows install prints its `crypto.keyFile`. A containerised install holds the key as a podman secret with no server-side path, so it prints the secret's name instead (as `podman secret <name>`). Backing either up is the `[tamanu_secret_key]` backup method's job; this is for reading by hand.

**Usage:** `bestool tamanu config-key-path [OPTIONS]`

###### **Options:**

* `-p`, `--package <PACKAGE>` — Package to read the config for (central-server or facility-server).

   Detected from the config when not given.



## `bestool tamanu db-url`

Generate a DATABASE_URL connection string

This command reads the Tamanu configuration and outputs a PostgreSQL connection string in the standard DATABASE_URL format: `postgresql://user:password@host/database`.

If the TAMANU_DATABASE_URL environment variable is set, it is used instead of the config (and printed verbatim), so no Tamanu install is required.

Aliases: db, u, url

**Usage:** `bestool tamanu db-url [OPTIONS]`

###### **Options:**

* `-U`, `--username <USERNAME>` — Database user to use in the connection string.

   If the value matches one of the report schema connection names (e.g., "raw", "reporting"), credentials will be taken from that connection.



## `bestool tamanu doctor`

Gather server info + healthchecks for a Tamanu install

If the alertd daemon is running on this host (with its HTTP server bound to
the default localhost port), the most recently computed sweep is fetched
from it and rendered, with a note saying when those checks were actually
computed. Otherwise — or with `--fresh` / `--no-daemon` — the checks are
run locally.

Exit code 0 on HEALTHY or DEGRADED, 1 on FAILING, 130 on interrupt.

**Usage:** `bestool tamanu doctor [OPTIONS]`

###### **Options:**

* `--json` — Emit the JSON wire payload instead of the human-readable render
* `--check <NAME>` — Run only the named check(s). Repeatable. Defaults to all
* `--skip <NAME>` — Skip the named check(s). Repeatable. Applied after `--check`
* `-a`, `--all` — Show every check in the result replay, including passing and skipped.

   By default the replay lists only warning, broken, and failing checks; the live progress view always shows every check regardless.
* `--fresh` — Force a fresh sweep. With alertd running, asks the daemon to recompute and streams the results back as they come in; without alertd, runs the checks locally exactly like before
* `--no-daemon` — Skip the alertd integration entirely and always compute locally.

   Combined with `--fresh` this is a no-op (a local sweep is always fresh).
* `--heal` — Run the self-heal action of every failing check in the selection.

   A heal changes the system: it restarts services and, for the reporting schema, replaces it, so it needs `--check` naming the repair intended. Implies `--no-daemon`, since a sweep the daemon computes is side-effect free by design and the daemon heals on its own schedule.



## `bestool tamanu download`

Download Tamanu artifacts.

Use the `tamanu artifacts` subcommand to list of the artifacts available for a version.

Aliases: d, down

**Usage:** `bestool tamanu download [OPTIONS] <ARTIFACT TYPE> <VERSION>`

###### **Arguments:**

* `<ARTIFACT TYPE>` — Artifact type to download.

   You can find the artifact list using the `tamanu artifacts` subcommand.

   For backward compatibility, `web` is an alias to `frontend`, and `facility-server` / `central-server` are aliases to `facility` / `central`. Prefer the literal values.
* `<VERSION>` — Version to download

###### **Options:**

* `--into <INTO>` — Where to download to

  Default value: `.`
* `--url-only` — Print the URL, don't download.

   Useful if you want to download it on a different machine, or with a different tool.
* `--no-extract` — Don't extract (if the download is an archive)
* `-p`, `--platform <PLATFORM>` — Platform to download artifacts for.

   Use `host` (default) for the auto-detected current platform, `container` for container artifacts, `os-arch` for specific targets (e.g., `linux-x86_64`), and `all` to list all platforms.

   This is mostly useful with `--url-only` or `--no-extract`.

  Default value: `host`



## `bestool tamanu find`

Find Tamanu installations

**Usage:** `bestool tamanu find [OPTIONS]`

###### **Options:**

* `-n`, `--count <COUNT>` — Return this many entries
* `--asc` — Sort ascending
* `--with-version` — With version.

   Print parsed version information for each root.



## `bestool tamanu logs`

Tail logs for tamanu services and (optionally) the caddy and postgres
pseudo-services.

Each NAME is matched as a substring against the expected-Up service
list, so `tamanu logs api` picks up `tamanu-{central,facility}-api@*`
on systemd and `tamanu-api` on pm2. Multiple names combine: `tamanu
logs api fhir` tails both. With no names at all, every expected-Up
tamanu service is tailed alongside caddy.

The literal name `caddy` is recognised as a pseudo-service that tails
caddy. Its output is split in two, so on Linux both halves are read
and interleaved: access entries from the `.log` files under
`/var/log/caddy`, and its runtime events (reloads, certificate
renewals, upstream failures) from `journalctl -u caddy.service`. A
host whose caddy logs access entries to its standard output has them
in the journal instead, and has no files to read. On Windows they come
from the `.log` files under `C:\Caddy\logs` (or `C:\Caddy`).

Caddy emits JSON-per-line logs; bestool detects these and applies
opportunistic syntax highlighting per line. It also rewrites their
`ts` field, which caddy stamps as a bare count of seconds since the
Unix epoch, into an RFC 3339 timestamp in UTC.

`postgres` is likewise a recognised pseudo-service, fuzzily matched
so any of `postgres`, `postgresql`, `postgre`, `pg`, `psql` or
`pgsql` triggers it. On Linux this tails BOTH the journald units
matching `postgresql*` AND the files under `/var/log/postgresql/*.log`;
on Windows it tails the `.log` files from the Postgres data directory.

**Usage:** `bestool tamanu logs [OPTIONS] [NAMES]...`

###### **Arguments:**

* `<NAMES>` — Service names. Each is matched as a substring against the expected service list. `caddy` and `postgres` are recognised pseudo-services. With no names, tails everything (every expected-Up tamanu service plus caddy)

###### **Options:**

* `-n`, `--lines <LINES>` — Number of trailing lines to print before tailing

  Default value: `10`
* `-f`, `--follow` — Follow: keep printing new lines as they arrive. Equivalent to `tail -f`
* `-g`, `--grep <REGEX>` — Only print lines matching this regex. On Linux this is passed to `journalctl -g`; on Windows it's applied client-side after reading from the log files
* `-v`, `--invert-match` — Invert the grep match — print lines that do NOT match. Only has an effect when combined with `--grep`. Mirrors `grep -v`.

   `journalctl` has no native inverse-match, so on Linux the filter is applied client-side when `-v` is in use; without `-v` the regex is still pushed down into `journalctl -g` for the kernel-side speedup.



## `bestool tamanu pre-upgrade`

Prepare this server for upgrading Tamanu to a new version.

Downloads the target release if it isn't installed yet and works out which of its migrations this database hasn't run. If there are any, drops the reporting schema, whose views block migrations that alter the columns they read.

A reporting schema alertd did not stamp may be hand-built, so it is only dropped with `--yes`. Once the new version has migrated, alertd applies the schema canopy publishes for it; where canopy publishes none, reinstall the schema by hand.

**Usage:** `bestool tamanu pre-upgrade [OPTIONS] <VERSION>`

###### **Arguments:**

* `<VERSION>` — Version being upgraded to

###### **Options:**

* `--into <INTO>` — Where to download the release to

  Default value: `.`
* `--yes` — Also drop a reporting schema that alertd did not apply
* `--dry-run` — Say what would be done without downloading or dropping anything



## `bestool tamanu psql`

Connect to Tamanu's database.

Aliases: p, pg, sql

**Usage:** `bestool tamanu psql [OPTIONS] [URL]`

###### **Arguments:**

* `<URL>` — Connect to postgres with a connection URL.

   This bypasses the discovery of credentials from Tamanu.

###### **Options:**

* `-U`, `--username <USERNAME>` — Connect to postgres with a different username.

   This may prompt for a password depending on your local settings and pg_hba config.
* `--ssl <SSL>` — SSL mode for the connection.

   Defaults to 'prefer' which attempts SSL but falls back to non-SSL. Use 'disable' to skip SSL entirely (useful on Windows with certificate issues). Use 'require' to enforce SSL connections.

   Ignored if a database URL is provided and it contains an sslmode parameter.

  Default value: `prefer`

  Possible values:
  - `disable`:
    Disable SSL/TLS encryption
  - `prefer`:
    Prefer SSL/TLS but allow unencrypted connections
  - `require`:
    Require SSL/TLS encryption

* `-W`, `--write` — Enable write mode for this psql.

   By default we set `TRANSACTION READ ONLY` for the session, which prevents writes. To enable writes, either pass this flag, or call `\W` within the session.

   This also disables autocommit, so you need to issue a COMMIT; command whenever you perform a write (insert, update, etc), as an extra safety measure.

   Additionally, enabling write mode will prompt for an OTS value. This should be the name of a person supervising the write operation, or a short message describing why you don't need one, such as "demo" or "emergency".
* `--theme <THEME>` — Syntax highlighting theme (light, dark, or auto)

   Controls the color scheme for SQL syntax highlighting in the input line. 'auto' attempts to detect terminal background, defaults to 'dark' if detection fails.

  Default value: `auto`

  Possible values:
  - `light`
  - `dark`
  - `auto`:
    Auto-detect terminal theme

* `--audit-path <PATH>` — Path to the audit directory (default: ~/.local/state/bestool-psql)
* `--no-redact` — Don't redact data

   This will also skip loading redactions.



## `bestool tamanu sync`

Trigger a manual sync on a facility server and watch it run.

Sends `POST /sync/run` to the local facility sync sub-process
(`http://localhost:4100` by default, bound to localhost and not
authed). If central queues the device (`{ ran: false, queued: true }`),
retries until central lets the sync run or `--start-timeout` elapses.
Once a sync runs, cross-checks `GET /sync/status` to confirm
`lastCompletedAt` actually advanced — so a `ran: true` response that
was somehow stale won't be silently accepted.

While the sync runs, the command tails the sync service's logs so
the operator can see what's happening.

Only valid on facility servers — central servers have no sync
sub-process to talk to.

**Usage:** `bestool tamanu sync [OPTIONS]`

###### **Options:**

* `-n`, `--lines <LINES>` — Number of trailing log lines to print before tailing

  Default value: `10`
* `--no-follow` — Just trigger the sync, don't tail the service logs
* `--retry-interval <RETRY_INTERVAL>` — How long to wait between retries when central has queued the device. Matches the cadence Tamanu's own facility-server CLI uses (15s)

  Default value: `15s`
* `--start-timeout <START_TIMEOUT>` — Exit non-zero if central is still queueing the device (the sync hasn't *started*) after this long. Default: no limit; keep retrying
* `--timeout <TIMEOUT>` — Exit non-zero if the sync hasn't *completed* (including all retries) within this long. Default: no limit



## `bestool tamanu tags`

Fetch this device's tags from canopy.

Tags are key→value labels stored server-side in canopy, identifying what
role / fleet / labels this device carries; the server's own tags are
merged over its group's. The fetch is authenticated by the canopy
client (tailscale identity, or mTLS with the device key).

On a successful fetch the result is cached to disk alongside the
`server-id` file; on a failed fetch (canopy unreachable, no auth path,
HTTP error) the cached copy — if any — is read and printed instead, with
a `cached` flag set in the JSON output and a one-line note in the
human-readable output.

**Usage:** `bestool tamanu tags [OPTIONS]`

###### **Options:**

* `--json` — Emit the tags as JSON rather than a human-readable table
* `--offline` — Skip the network fetch and print whatever's in the cache, without trying canopy first. Useful for fully-offline diagnostic runs



## `bestool tamanu restart`

Rolling-restart all running tamanu services.

Background services (tasks, sync, fhir-*) restart in a single bulk
supervisor call. Critical services (api, frontend) restart one
instance at a time, each followed by a readiness probe, caddy
reload, and a cooldown — so there's always at least one critical
instance up to take traffic.

Services expected up but not currently running are started first,
before any restarts, so capacity is back at full strength before
the roll begins.

**Usage:** `bestool tamanu restart [OPTIONS] [NAMES]...`

###### **Arguments:**

* `<NAMES>` — Limit to expectations whose name contains any of these substrings. No names = restart every running instance of every Up expectation

###### **Options:**

* `--ignore-unmatched` — Don't error when a NAME matches no service in this deployment's expected set; warn and skip it instead. Lets an automated caller send a fixed service list (e.g. one that includes the patient portal or the FHIR worker) without knowing whether each is enabled on this host
* `--cooldown <COOLDOWN>` — Sleep between each critical-instance roll when the HTTP probe is disabled (`--no-probe-http`). With probes enabled, the readiness probe is the signal — once a fresh instance responds, we move on to the next without waiting out the cooldown

  Default value: `30s`
* `--no-probe-http` — Skip the per-instance HTTP probe. Useful if the deployment isn't behind caddy (so the netavark IP doesn't matter) or you just want a fast best-effort restart without waiting on container readiness
* `--check-url <URL>` — After the rolling restart, hit this URL once to confirm end-to-end reachability. Bails non-zero if the probe fails



## `bestool tamanu start`

Normalise tamanu services to the expected running state.

Default mode does both halves: stops (and disables, on systemd) any
service we expect to be `Down` that's currently running or enabled,
then starts any `Up` service that's currently missing or short. With
`--up-only` it behaves like the previous `start`-only version: just
brings up missing services without touching anything else.

Idempotent: services already in the expected state are left alone.
Use `tamanu status` first to see what's drifted.

After starting, the behind-caddy HTTP services (API, frontend, patient
portal) are probed for readiness within a one-minute budget
(`--probe-timeout`); if any don't come up, `start` bails. Pass
`--no-probe-http` to skip the check. With `--logs`, the tamanu service
logs are streamed for the duration of the start so the operator can
watch startup.

**Usage:** `bestool tamanu start [OPTIONS] [NAMES]...`

###### **Arguments:**

* `<NAMES>` — Limit to expectations whose name contains any of these substrings. No names = consider every expectation

###### **Options:**

* `--ignore-unmatched` — Don't error when a NAME matches no service in this deployment's expected set; warn and skip it instead. Lets an automated caller send a fixed service list (e.g. one that includes the patient portal or the FHIR worker) without knowing whether each is enabled on this host
* `--up-only` — Skip the stop/disable phase: only bring up missing Up services, leave any drifted Down services as-is. Useful when you want to avoid touching a service that's running but shouldn't be (e.g. because you're mid-investigation)
* `--no-probe-http` — Skip the post-start HTTP readiness probe
* `--probe-timeout <PROBE_TIMEOUT>` — How long to wait for started services to pass their readiness probe before bailing

  Default value: `1m`
* `--logs` — Stream tamanu service logs while starting



## `bestool tamanu status`

Report on tamanu services: what's expected vs what's actually running.

A lighter cousin of `tamanu doctor`: discovery only, no HTTP probes.
Useful as a quick "is anything down right now?" check, or before/after a
`tamanu start` / `restart` to see the impact.

Re-execs under sudo when not already root: reading each service's running
version means inspecting its (root-owned) podman container, which an
unprivileged process can't see.

**Usage:** `bestool tamanu status [OPTIONS] [NAMES]...`

###### **Arguments:**

* `<NAMES>` — Limit to expectations whose name contains any of these substrings. No names = report on every expectation

###### **Options:**

* `--json` — Emit the wire-shape JSON instead of the human-readable render
* `--all` — Include compliant legacy expectations (e.g. `tamanu-facility`) in the output. Without this flag, legacy rows are hidden when they're in their expected state — they only show up if they fail, so the 90% of deployments that never had the leftover unit don't see a permanent OK row for it. Implied when name filters are supplied



## `bestool tamanu stop`

Stop running tamanu services.

All matched services are stopped in a single supervisor call. Caddy
is not touched: its upstreams just become unreachable, which is
usually what's intended for a maintenance window.

**Usage:** `bestool tamanu stop [NAMES]...`

###### **Arguments:**

* `<NAMES>` — Limit to expectations whose name contains any of these substrings. No names = stop every running instance of every Up expectation



<hr/>

<small><i>
    This document was generated automatically by
    <a href="https://crates.io/crates/clap-markdown"><code>clap-markdown</code></a>.
</i></small>

