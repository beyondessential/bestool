//! How the storage beneath a filesystem is encrypted at rest, for the
//! machine's filesystems fact.
//!
//! spec: SUBJ#reported-facts

#[cfg(target_os = "linux")]
pub(crate) use linux::{crypttab, of_mount};
#[cfg(windows)]
pub(crate) use windows::{drives, of_mountpoint};

/// How a filesystem's storage is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
	/// A LUKS volume beneath every device the filesystem is on.
	Luks(Unlock),
	/// A LUKS volume beneath some of the devices the filesystem is on, and
	/// none beneath the rest.
	Partial,
	BitLocker,
	None,
}

impl Encryption {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Luks(_) => "luks",
			Self::Partial => "partial",
			Self::BitLocker => "bitlocker",
			Self::None => "none",
		}
	}

	pub fn unlock(self) -> Option<&'static str> {
		match self {
			Self::Luks(unlock) => Some(unlock.as_str()),
			Self::Partial | Self::BitLocker | Self::None => None,
		}
	}
}

/// How a LUKS volume is unlocked at boot, from its `/etc/crypttab` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlock {
	Tpm,
	/// A key file, which sits on the machine's own disk.
	Keyfile,
	/// An empty passphrase, which anyone holding the disk can supply.
	Empty,
	/// No entry names the volume, the table could not be read, or the entry
	/// leaves the unlock to a script, a token or a prompt, which it cannot tell
	/// apart.
	Unknown,
}

impl Unlock {
	fn as_str(self) -> &'static str {
		match self {
			Self::Tpm => "tpm",
			Self::Keyfile => "keyfile",
			Self::Empty => "empty",
			Self::Unknown => "unknown",
		}
	}
}

#[cfg(any(target_os = "linux", test))]
mod linux {
	use std::{fs, io, path::Path};

	#[cfg(target_os = "linux")]
	use super::Encryption;
	use super::Unlock;
	#[cfg(any(target_os = "linux", all(test, unix)))]
	use crate::host::mountinfo::Mount;

	/// The machine's crypttab, empty where it has none.
	#[cfg(target_os = "linux")]
	pub(crate) fn crypttab() -> String {
		fs::read_to_string("/etc/crypttab").unwrap_or_default()
	}

	/// How the filesystem `mount` shows is encrypted.
	#[cfg(target_os = "linux")]
	pub(crate) fn of_mount(mount: &Mount, crypttab: &str) -> Result<Encryption, String> {
		let sys = Path::new("/sys");
		Ok(match crypt_beneath_all(sys, block_names(sys, mount)?)? {
			Beneath::Luks(volume) => Encryption::Luks(unlock_of(crypttab, &volume)),
			Beneath::Partial => Encryption::Partial,
			Beneath::Plain => Encryption::None,
		})
	}

	/// What a block device, or several, sit on.
	#[derive(Debug, PartialEq, Eq)]
	pub(super) enum Beneath {
		/// A LUKS volume beneath every one, the first of them named.
		Luks(String),
		/// A LUKS volume beneath some and none beneath the rest.
		Partial,
		Plain,
	}

	/// The block devices a mount's filesystem is on, as sysfs names them. BTRFS
	/// gives its mounts an anonymous device number, and a source such as
	/// `/dev/root` has no device node, so the number is tried and then the
	/// source. A BTRFS mount names one member as its source, so the rest are
	/// read from the filesystem's own list.
	#[cfg(any(target_os = "linux", all(test, unix)))]
	pub(super) fn block_names(sys: &Path, mount: &Mount) -> Result<Vec<String>, String> {
		if let Ok(target) = fs::read_link(sys.join("dev/block").join(&mount.device))
			&& let Some(name) = target.file_name()
		{
			return Ok(vec![name.to_string_lossy().into_owned()]);
		}
		let source = &mount.source;
		if !source.starts_with("/dev/") {
			return Err(format!("mounted from {source}, not a block device"));
		}
		let device =
			fs::canonicalize(source).map_err(|err| format!("could not resolve {source}: {err}"))?;
		let name = device
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.ok_or_else(|| format!("{source} resolves to {}", device.display()))?;
		if mount.fs_type == "btrfs" {
			return btrfs_members(sys, &name)
				.ok_or_else(|| format!("no BTRFS filesystem lists {name} as a member"));
		}
		Ok(vec![name])
	}

	/// Every member device of the BTRFS filesystem `name` belongs to.
	#[cfg(any(target_os = "linux", all(test, unix)))]
	fn btrfs_members(sys: &Path, name: &str) -> Option<Vec<String>> {
		fs::read_dir(sys.join("fs/btrfs"))
			.ok()?
			.flatten()
			.filter_map(|filesystem| entry_names(&filesystem.path().join("devices")).ok())
			.find(|members| members.iter().any(|m| m == name))
	}

	fn entry_names(dir: &Path) -> io::Result<Vec<String>> {
		let mut names = fs::read_dir(dir)?
			.map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
			.collect::<io::Result<Vec<_>>>()?;
		names.sort();
		Ok(names)
	}

	/// What `names` sit on, taken together: a filesystem spanning an encrypted
	/// and a plain device keeps data in the clear.
	pub(super) fn crypt_beneath_all(
		sys: &Path,
		names: impl IntoIterator<Item = String>,
	) -> Result<Beneath, String> {
		let (mut first, mut plain) = (None, false);
		for name in names {
			match crypt_beneath(sys, &name)? {
				Beneath::Luks(volume) => {
					first.get_or_insert(volume);
				}
				Beneath::Partial => return Ok(Beneath::Partial),
				Beneath::Plain => plain = true,
			}
		}
		Ok(match first {
			Some(_) if plain => Beneath::Partial,
			Some(volume) => Beneath::Luks(volume),
			None => Beneath::Plain,
		})
	}

	/// What block device `name` sits on, following the devices each
	/// device-mapper device is built on, so a filesystem on LVM on LUKS is
	/// found encrypted too.
	pub(super) fn crypt_beneath(sys: &Path, name: &str) -> Result<Beneath, String> {
		let block = sys.join("class/block").join(name);
		if !block.exists() {
			return Err(format!("block device {name} not found in sysfs"));
		}
		if fs::read_to_string(block.join("dm/uuid"))
			.is_ok_and(|uuid| uuid.starts_with("CRYPT-LUKS"))
		{
			let volume = fs::read_to_string(block.join("dm/name"))
				.map(|n| n.trim().to_string())
				.unwrap_or_else(|_| name.to_string());
			return Ok(Beneath::Luks(volume));
		}
		match entry_names(&block.join("slaves")) {
			Ok(lower) => crypt_beneath_all(sys, lower),
			Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Beneath::Plain),
			Err(err) => Err(format!("could not list the devices beneath {name}: {err}")),
		}
	}

	pub(super) fn unlock_of(crypttab: &str, volume: &str) -> Unlock {
		for line in crypttab.lines().map(str::trim) {
			if line.starts_with('#') {
				continue;
			}
			let mut fields = line.split_whitespace();
			if fields.next() != Some(volume) {
				continue;
			}
			let _device = fields.next();
			let key = fields.next().unwrap_or("none");
			let options = fields.next().unwrap_or("");
			if options.split(',').any(|o| {
				matches!(
					o,
					"try-empty-password"
						| "try-empty-password=true"
						| "try-empty-password=yes"
						| "try-empty-password=1"
				)
			}) {
				return Unlock::Empty;
			}
			if options.split(',').any(|o| o.starts_with("tpm2-device")) {
				return Unlock::Tpm;
			}
			if options.split(',').any(|o| {
				o.starts_with("keyscript=")
					|| o.starts_with("fido2-device")
					|| o.starts_with("pkcs11-uri")
			}) {
				return Unlock::Unknown;
			}
			return match key {
				"none" | "-" => Unlock::Unknown,
				_ => Unlock::Keyfile,
			};
		}
		Unlock::Unknown
	}
}

#[cfg(any(windows, test))]
mod windows {
	use super::Encryption;

	#[cfg(windows)]
	pub(super) const NAMESPACE: &str = "root/cimv2/security/microsoftvolumeencryption";

	/// Prints `absent` when `namespace` does not exist, which is BitLocker not
	/// installed, else `<drive>=<status>` per volume, the status being
	/// `Win32_EncryptableVolume.ProtectionStatus`. Any other failure to read
	/// it exits non-zero, so a machine whose WMI cannot answer is not taken
	/// for one without BitLocker.
	#[cfg(windows)]
	pub(super) fn script(namespace: &str) -> String {
		format!(
			"$ErrorActionPreference = 'Stop'; \
			try {{ $volumes = Get-CimInstance -Namespace {namespace} -ClassName Win32_EncryptableVolume }} \
			catch {{ if ($_.Exception.NativeErrorCode -eq 'InvalidNamespace') {{ 'absent'; exit 0 }}; throw }}; \
			$volumes | ForEach-Object {{ \"$($_.DriveLetter)=$($_.ProtectionStatus)\" }}"
		)
	}

	#[cfg(windows)]
	pub(super) async fn probe(namespace: &str) -> Result<String, String> {
		let mut cmd = tokio::process::Command::new("powershell");
		cmd.args([
			"-NoProfile",
			"-NonInteractive",
			"-Command",
			&script(namespace),
		]);
		match crate::host::output(cmd).await {
			Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
			Ok(o) => Err(format!(
				"powershell exited {}: {}",
				o.status,
				String::from_utf8_lossy(&o.stderr).trim()
			)),
			Err(err) => Err(format!("could not run powershell: {err}")),
		}
	}

	/// How long a reading of the machine's drives stands. Starting PowerShell
	/// costs seconds on a loaded machine.
	#[cfg(windows)]
	const READING_STANDS: std::time::Duration = std::time::Duration::from_secs(60 * 60);

	/// How long a failed reading stands, so a machine whose WMI hangs holds up
	/// one sweep in this time and not every one.
	#[cfg(windows)]
	const FAILURE_STANDS: std::time::Duration = std::time::Duration::from_secs(10 * 60);

	#[cfg(windows)]
	type Reading = (std::time::Instant, Result<String, String>);

	#[cfg(windows)]
	static READING: std::sync::Mutex<Option<Reading>> = std::sync::Mutex::new(None);

	/// What BitLocker reports for the machine's drives, for [`of_mountpoint`]
	/// to read.
	#[cfg(windows)]
	pub(crate) async fn drives() -> Result<String, String> {
		let standing = |reading: &Option<Reading>| {
			reading
				.as_ref()
				.filter(|(at, result)| {
					at.elapsed()
						< if result.is_ok() {
							READING_STANDS
						} else {
							FAILURE_STANDS
						}
				})
				.map(|(_, result)| result.clone())
		};
		if let Some(result) = standing(&READING.lock().unwrap_or_else(|e| e.into_inner())) {
			return result;
		}
		let result = probe(NAMESPACE).await;
		*READING.lock().unwrap_or_else(|e| e.into_inner()) =
			Some((std::time::Instant::now(), result.clone()));
		result
	}

	/// How the drive mounted at `mountpoint` is encrypted.
	#[cfg(windows)]
	pub(crate) fn of_mountpoint(drives: &str, mountpoint: &str) -> Result<Encryption, String> {
		let drive =
			drive_of(mountpoint).ok_or_else(|| format!("{mountpoint} is not on a drive letter"))?;
		reading_for(drives, &drive)
	}

	/// The drive a path is on, as `C:`.
	pub(super) fn drive_of(path: &str) -> Option<String> {
		let mut chars = path.chars();
		match (chars.next(), chars.next()) {
			(Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
				Some(format!("{}:", letter.to_ascii_uppercase()))
			}
			_ => None,
		}
	}

	/// What the script printed for `drive`. Protection that is off covers both
	/// a volume never encrypted and one whose protection is suspended, whose key
	/// is then stored in the clear on the volume.
	pub(super) fn reading_for(stdout: &str, drive: &str) -> Result<Encryption, String> {
		if stdout.trim() == "absent" {
			return Ok(Encryption::None);
		}
		let status = stdout
			.lines()
			.filter_map(|line| line.trim().split_once('='))
			.find(|(letter, _)| letter.eq_ignore_ascii_case(drive))
			.map(|(_, status)| status)
			.ok_or_else(|| format!("BitLocker lists no volume for {drive}"))?;
		match status {
			"1" => Ok(Encryption::BitLocker),
			"0" => Ok(Encryption::None),
			other => Err(format!(
				"BitLocker protection status of {drive} is {other}, unknown"
			)),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{fs, path::Path};

	#[cfg(unix)]
	use super::linux::block_names;
	use super::linux::{Beneath, crypt_beneath, unlock_of};
	use super::windows::{drive_of, reading_for};
	use super::*;
	#[cfg(unix)]
	use crate::host::mountinfo;

	fn block(sys: &Path, name: &str, dm_uuid: Option<&str>, lower: &[&str]) {
		let dir = sys.join("class/block").join(name);
		fs::create_dir_all(&dir).unwrap();
		if let Some(uuid) = dm_uuid {
			fs::create_dir_all(dir.join("dm")).unwrap();
			fs::write(dir.join("dm/uuid"), format!("{uuid}\n")).unwrap();
			fs::write(dir.join("dm/name"), format!("{name}-volume\n")).unwrap();
		}
		if !lower.is_empty() {
			fs::create_dir_all(dir.join("slaves")).unwrap();
			for l in lower {
				fs::create_dir_all(dir.join("slaves").join(l)).unwrap();
			}
		}
	}

	#[test]
	fn only_a_luks_reading_carries_an_unlock() {
		let luks = Encryption::Luks(Unlock::Tpm);
		assert_eq!((luks.as_str(), luks.unlock()), ("luks", Some("tpm")));
		assert_eq!(Encryption::BitLocker.unlock(), None);
		assert_eq!(Encryption::None.as_str(), "none");
		assert_eq!(
			(Encryption::Partial.as_str(), Encryption::Partial.unlock()),
			("partial", None)
		);
	}

	#[test]
	fn luks_is_found_directly_and_beneath_lvm() {
		let tmp = tempfile::tempdir().unwrap();
		let sys = tmp.path();
		block(sys, "nvme0n1p3", None, &[]);
		block(sys, "dm-0", Some("CRYPT-LUKS2-abc-root"), &["nvme0n1p3"]);
		block(sys, "dm-1", Some("LVM-xyz"), &["dm-0"]);
		block(sys, "sda1", None, &[]);

		let luks = Beneath::Luks("dm-0-volume".into());
		assert_eq!(crypt_beneath(sys, "dm-0").unwrap(), luks);
		assert_eq!(crypt_beneath(sys, "dm-1").unwrap(), luks);
		assert_eq!(crypt_beneath(sys, "sda1").unwrap(), Beneath::Plain);
		assert!(crypt_beneath(sys, "sdz9").is_err());
	}

	#[test]
	fn a_plain_device_beside_an_encrypted_one_is_partial() {
		let tmp = tempfile::tempdir().unwrap();
		let sys = tmp.path();
		block(sys, "sda1", None, &[]);
		block(sys, "sdb1", None, &[]);
		block(sys, "dm-0", Some("CRYPT-LUKS2-abc-a"), &["sda1"]);
		block(sys, "dm-1", Some("CRYPT-LUKS2-def-b"), &["sdb1"]);
		block(sys, "dm-2", Some("LVM-mixed"), &["dm-0", "sdb1"]);
		block(sys, "dm-3", Some("LVM-both"), &["dm-0", "dm-1"]);
		block(sys, "dm-4", Some("CRYPT-PLAIN-swap"), &["sdb1"]);
		block(sys, "dm-5", Some("LVM-over-mixed"), &["dm-2", "dm-1"]);

		assert_eq!(crypt_beneath(sys, "dm-2").unwrap(), Beneath::Partial);
		assert_eq!(
			crypt_beneath(sys, "dm-3").unwrap(),
			Beneath::Luks("dm-0-volume".into())
		);
		assert_eq!(crypt_beneath(sys, "dm-4").unwrap(), Beneath::Plain);
		assert_eq!(crypt_beneath(sys, "dm-5").unwrap(), Beneath::Partial);
	}

	#[test]
	fn unlock_is_read_from_crypttab() {
		let tab = "# <name> <device> <keyfile> <options>\n\
			root /dev/disk/by-partlabel/root none force,luks,discard,tpm2-device=auto\n\
			data /dev/sdb1 /etc/luks/data.key luks\n\
			home /dev/sdc1 none luks\n\
			auto /dev/sdd1 none luks,keyscript=/usr/local/bin/unlock\n\
			token /dev/sde1 none luks,fido2-device=auto\n";
		assert_eq!(unlock_of(tab, "root"), Unlock::Tpm);
		assert_eq!(unlock_of(tab, "data"), Unlock::Keyfile);
		assert_eq!(unlock_of(tab, "home"), Unlock::Unknown);
		assert_eq!(unlock_of(tab, "auto"), Unlock::Unknown);
		assert_eq!(unlock_of(tab, "token"), Unlock::Unknown);
		assert_eq!(unlock_of(tab, "other"), Unlock::Unknown);
		assert_eq!(unlock_of("", "root"), Unlock::Unknown);
	}

	#[test]
	fn the_crypttabs_linux_images_writes_are_read() {
		let as_built = "# <name> <device>                    <keyfile>                 <options>\n\
			root     /dev/disk/by-partlabel/root /etc/luks/empty-keyfile  force,luks,discard,headless=true,try-empty-password=true\n";
		let tpm = "root     /dev/disk/by-partlabel/root none       force,luks,discard,tpm2-device=auto,token-timeout=30\n";
		let keyfile = "root     /dev/disk/by-partlabel/root /etc/luks/keyfile  force,luks,discard,keyfile-timeout=30\n";
		assert_eq!(unlock_of(as_built, "root"), Unlock::Empty);
		assert_eq!(unlock_of(tpm, "root"), Unlock::Tpm);
		assert_eq!(unlock_of(keyfile, "root"), Unlock::Keyfile);
	}

	#[cfg(unix)]
	#[test]
	fn the_block_device_is_found_by_number_then_by_source() {
		let tmp = tempfile::tempdir().unwrap();
		let sys = tmp.path();
		fs::create_dir_all(sys.join("dev/block")).unwrap();
		std::os::unix::fs::symlink(
			"../../devices/pci0000:00/nvme/nvme0n1/nvme0n1p1",
			sys.join("dev/block/259:1"),
		)
		.unwrap();
		let mounts = mountinfo::parse(
			"29 1 259:1 / / rw - ext4 /dev/root rw\n\
			30 1 8:5 / /srv rw - ext4 /dev/null rw\n\
			31 1 0:27 / /tmp rw - tmpfs tmpfs rw\n",
		);
		assert_eq!(
			block_names(sys, &mounts[0]),
			Ok(vec!["nvme0n1p1".to_string()])
		);
		assert_eq!(block_names(sys, &mounts[1]), Ok(vec!["null".to_string()]));
		assert!(block_names(sys, &mounts[2]).is_err());
	}

	#[cfg(unix)]
	#[test]
	fn every_member_of_a_btrfs_filesystem_is_named() {
		let tmp = tempfile::tempdir().unwrap();
		let sys = tmp.path();
		let devices = sys.join("fs/btrfs/0000-fsid/devices");
		fs::create_dir_all(devices.join("null")).unwrap();
		fs::create_dir_all(devices.join("sdb1")).unwrap();
		fs::create_dir_all(sys.join("fs/btrfs/features")).unwrap();
		let mounts = mountinfo::parse(
			"30 1 0:26 / /srv rw - btrfs /dev/null rw\n\
			31 1 0:27 / /data rw - btrfs /dev/zero rw\n",
		);
		assert_eq!(
			block_names(sys, &mounts[0]),
			Ok(vec!["null".to_string(), "sdb1".to_string()])
		);
		assert!(block_names(sys, &mounts[1]).is_err());
	}

	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn this_machine_is_read() {
		let mounts = mountinfo::read().await.unwrap();
		let root = mountinfo::at(&mounts, Path::new("/")).unwrap();
		let reading = of_mount(root, &crypttab());
		println!("/ {reading:?}");
		match reading {
			Ok(_) => {}
			Err(err) if err.contains("not a block device") => {}
			Err(err) => panic!("{err}"),
		}
	}

	/// Run by the `vss / wmi e2e` CI job: beside the rest of the suite the
	/// probe can outlast the time it is given to answer.
	#[cfg(windows)]
	#[ignore = "runs the BitLocker probe, which needs elevation and a quiet machine"]
	#[tokio::test]
	async fn this_machine_is_read() {
		let first = drives().await.unwrap();
		let reading = of_mountpoint(&first, r"C:\");
		println!(r"C:\ {reading:?}");
		reading.unwrap();

		let asked = std::time::Instant::now();
		assert_eq!(drives().await.unwrap(), first);
		assert!(asked.elapsed() < std::time::Duration::from_millis(50));
	}

	/// Run by the `vss / wmi e2e` CI job.
	#[cfg(windows)]
	#[ignore = "runs the BitLocker probe, which needs elevation and a quiet machine"]
	#[tokio::test]
	async fn a_missing_namespace_reads_as_bitlocker_absent() {
		let out = super::windows::probe("root/cimv2/security/nosuchnamespace")
			.await
			.unwrap();
		assert_eq!(out.trim(), "absent");
		assert_eq!(reading_for(&out, "C:"), Ok(Encryption::None));
	}

	/// Attaches a new virtual disk at a free drive letter, turns BitLocker on
	/// for it, and prints `<letter> <path of the disk's file>`.
	#[cfg(windows)]
	const ENCRYPTED_DISK: &str = r#"$ErrorActionPreference = 'Stop'
if (-not (Get-Command Enable-BitLocker -ErrorAction SilentlyContinue)) { throw 'BitLocker is not installed on this machine' }
$letter = [char[]](70..90) | Where-Object { -not (Test-Path "$($_):\") } | Select-Object -Last 1
$vhd = Join-Path $env:TEMP "bestool-bitlocker-$PID.vhd"
$steps = Join-Path $env:TEMP "bestool-bitlocker-$PID.txt"
@("create vdisk file=`"$vhd`" maximum=256 type=expandable", "select vdisk file=`"$vhd`"", 'attach vdisk', 'create partition primary', 'format fs=ntfs quick', "assign letter=$letter") | Set-Content -Encoding ascii $steps
diskpart /s $steps | Out-Null
if ($LASTEXITCODE -ne 0) { throw "diskpart exited $LASTEXITCODE" }
Enable-BitLocker -MountPoint "${letter}:" -RecoveryPasswordProtector -UsedSpaceOnly -SkipHardwareTest -WarningAction SilentlyContinue | Out-Null
$deadline = (Get-Date).AddMinutes(3)
while ((Get-BitLockerVolume -MountPoint "${letter}:").ProtectionStatus -ne 'On') {
	if ((Get-Date) -gt $deadline) { throw 'BitLocker protection never came on' }
	Start-Sleep -Seconds 2
}
"$letter $vhd""#;

	/// Run by the `vss / wmi e2e` CI job.
	#[cfg(windows)]
	#[ignore = "encrypts a virtual disk it creates; needs elevation and BitLocker installed"]
	#[tokio::test]
	async fn bitlocker_on_and_suspended_are_told_apart() {
		// Encrypting the disk outlasts the time a probe is given to answer.
		async fn powershell(script: &str) -> Result<String, String> {
			let out = tokio::process::Command::new("powershell")
				.args(["-NoProfile", "-NonInteractive", "-Command", script])
				.output()
				.await
				.map_err(|err| err.to_string())?;
			if out.status.success() {
				Ok(String::from_utf8_lossy(&out.stdout).into_owned())
			} else {
				Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
			}
		}

		// Read anew each time: `drives` lets a reading stand.
		async fn read() -> Result<String, String> {
			super::windows::probe(super::windows::NAMESPACE).await
		}

		let created = powershell(ENCRYPTED_DISK).await.unwrap();
		let (letter, vhd) = created.trim().split_once(' ').unwrap();
		let mountpoint = format!(r"{letter}:\");

		let on = of_mountpoint(&read().await.unwrap(), &mountpoint);
		let suspend = powershell(&format!(
			"manage-bde -protectors -disable {letter}: | Out-Null; \
			if ($LASTEXITCODE -ne 0) {{ throw \"manage-bde exited $LASTEXITCODE\" }}"
		))
		.await;
		let suspended = of_mountpoint(&read().await.unwrap(), &mountpoint);

		let detach = powershell(&format!(
			"$ErrorActionPreference = 'Stop'; \
			Dismount-DiskImage -ImagePath '{vhd}' | Out-Null; Remove-Item -Force '{vhd}'"
		))
		.await;

		println!("{mountpoint} on: {on:?}, suspended: {suspended:?}");
		assert_eq!(on, Ok(Encryption::BitLocker));
		suspend.unwrap();
		assert_eq!(suspended, Ok(Encryption::None));
		detach.unwrap();
	}

	#[test]
	fn bitlocker_status_is_read_per_drive() {
		let out = "C:=1\r\nD:=0\r\nE:=2\r\n";
		assert_eq!(reading_for(out, "C:"), Ok(Encryption::BitLocker));
		assert_eq!(reading_for(out, "D:"), Ok(Encryption::None));
		assert!(reading_for(out, "E:").is_err());
		assert!(reading_for(out, "F:").is_err());
		assert_eq!(reading_for("absent\r\n", "C:"), Ok(Encryption::None));
		assert_eq!(drive_of(r"c:\Tamanu"), Some("C:".into()));
		assert_eq!(drive_of("/srv"), None);
	}
}
