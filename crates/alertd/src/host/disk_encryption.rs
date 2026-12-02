//! Whether the filesystems holding the paths a consumer keeps its data under
//! are encrypted at rest.
//!
//! spec: CHK-HST#disk-encryption

use std::path::PathBuf;

use crate::check::{Check, CheckStatus, Instance};

const NAME: &str = "disk_encryption";

/// How a filesystem's storage is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
	/// dm-crypt (LUKS) somewhere beneath the filesystem.
	Luks(Unlock),
	BitLocker,
	None,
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

/// One filesystem holding at least one of the paths graded.
#[derive(Debug, Clone)]
pub struct Filesystem {
	/// The mount point it is known by, which keys its instance.
	pub mount: String,
	pub reading: Result<Encryption, String>,
}

pub async fn run(paths: &[PathBuf]) -> Check {
	match gather(paths).await {
		Ok(filesystems) => grade(&filesystems),
		Err(outcome) => outcome,
	}
}

pub async fn gather(paths: &[PathBuf]) -> Result<Vec<Filesystem>, Check> {
	#[cfg(any(target_os = "linux", windows))]
	if crate::server_info::detect_virtualisation().await.as_deref() == Some("amazon") {
		return Err(Check::skip(
			NAME,
			"encryption is the cloud provider's, not visible from the machine",
			"on EC2 the volumes are encrypted beneath the machine, where it cannot be read",
		));
	}
	#[cfg(target_os = "linux")]
	{
		linux::gather(paths).await
	}
	#[cfg(windows)]
	{
		windows::gather(paths).await
	}
	#[cfg(not(any(target_os = "linux", windows)))]
	{
		let _ = paths;
		Err(Check::skip(
			NAME,
			"not supported on this platform",
			"no disk encryption probe available outside Linux and Windows",
		))
	}
}

/// One instance per filesystem, passing when its storage is encrypted and
/// warning when it is not. With no filesystem read at all, the check could not
/// determine anything and is broken.
pub fn grade(filesystems: &[Filesystem]) -> Check {
	if filesystems.is_empty() {
		return Check::broken(
			NAME,
			"no matching mount found",
			"no mount holds any of the paths to check",
		);
	}
	if let Some(errors) = filesystems
		.iter()
		.map(|fs| {
			fs.reading
				.as_ref()
				.err()
				.map(|err| format!("{}: {err}", fs.mount))
		})
		.collect::<Option<Vec<_>>>()
	{
		return Check::broken(
			NAME,
			"no filesystem's encryption could be read",
			errors.join("; "),
		);
	}

	let instances: Vec<Instance> = filesystems.iter().map(instance).collect();
	let unencrypted = instances
		.iter()
		.filter(|i| !matches!(i.status, CheckStatus::Pass))
		.count();
	let summary = if unencrypted == 0 {
		format!("{} filesystem(s) encrypted", instances.len())
	} else {
		format!(
			"{unencrypted} of {} filesystem(s) not encrypted or unreadable",
			instances.len()
		)
	};
	Check::instanced(NAME, summary, instances)
}

fn instance(fs: &Filesystem) -> Instance {
	let mount = fs.mount.as_str();
	match fs.reading {
		Ok(Encryption::Luks(unlock)) => Instance::pass(mount)
			.with_detail("encryption", "luks")
			.with_detail("unlock", unlock.as_str()),
		Ok(Encryption::BitLocker) => Instance::pass(mount).with_detail("encryption", "bitlocker"),
		Ok(Encryption::None) => {
			Instance::warning(mount, "not encrypted").with_detail("encryption", "none")
		}
		Err(ref err) => Instance::warning(mount, err).with_detail("error", err.as_str()),
	}
	.with_detail("mountpoint", mount)
}

#[cfg(any(target_os = "linux", test))]
mod linux {
	use std::{
		fs, io,
		path::{Path, PathBuf},
	};

	use super::Unlock;
	#[cfg(target_os = "linux")]
	use super::{Encryption, Filesystem, NAME};
	#[cfg(target_os = "linux")]
	use crate::check::Check;
	use crate::host::mountinfo::{self, Mount};

	#[cfg(target_os = "linux")]
	pub async fn gather(paths: &[PathBuf]) -> Result<Vec<Filesystem>, Check> {
		let sys = Path::new("/sys");
		let mounts = mountinfo::read().await.map_err(|err| {
			Check::broken(
				NAME,
				"mount table unreadable",
				format!("could not read /proc/self/mountinfo: {err}"),
			)
		})?;
		let crypttab = fs::read_to_string("/etc/crypttab").unwrap_or_default();
		Ok(holding(paths, &mounts)
			.into_iter()
			.map(|(key, mount)| Filesystem {
				reading: encryption_of(&mount, sys, &crypttab),
				mount: key,
			})
			.collect())
	}

	/// The filesystems holding `paths`, each once as the mount point it is
	/// known by, with the mount that holds it.
	pub(super) fn holding(paths: &[PathBuf], mounts: &[Mount]) -> Vec<(String, Mount)> {
		let mut found: Vec<(String, Mount)> = Vec::new();
		for path in paths {
			let Some(mount) = mounts
				.iter()
				.filter(|m| path.starts_with(&m.mount_point))
				.max_by_key(|m| m.mount_point.as_os_str().len())
			else {
				continue;
			};
			let key = mountinfo::known_as(mounts, &mount.device)
				.unwrap_or(&mount.mount_point)
				.to_string_lossy()
				.into_owned();
			if !found.iter().any(|(k, _)| *k == key) {
				found.push((key, mount.clone()));
			}
		}
		found
	}

	#[cfg(target_os = "linux")]
	fn encryption_of(mount: &Mount, sys: &Path, crypttab: &str) -> Result<Encryption, String> {
		Ok(match crypt_beneath_all(sys, block_names(sys, mount)?)? {
			Some(volume) => Encryption::Luks(unlock_of(crypttab, &volume)),
			None => Encryption::None,
		})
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
		if mount.fs_type == "btrfs"
			&& let Some(members) = btrfs_members(sys, &name)
		{
			return Ok(members);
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

	/// The name of a LUKS volume beneath `names` when every one of them sits on
	/// one, and `None` when any does not: a filesystem spanning an encrypted
	/// and a plain device keeps data in the clear.
	pub(super) fn crypt_beneath_all(
		sys: &Path,
		names: impl IntoIterator<Item = String>,
	) -> Result<Option<String>, String> {
		let mut first = None;
		for name in names {
			match crypt_beneath(sys, &name)? {
				Some(volume) => first.get_or_insert(volume),
				None => return Ok(None),
			};
		}
		Ok(first)
	}

	/// The name of the LUKS volume at or beneath block device `name`, following
	/// the devices each device-mapper device is built on, so a filesystem on
	/// LVM on LUKS is found encrypted too.
	pub(super) fn crypt_beneath(sys: &Path, name: &str) -> Result<Option<String>, String> {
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
			return Ok(Some(volume));
		}
		match entry_names(&block.join("slaves")) {
			Ok(lower) => crypt_beneath_all(sys, lower),
			Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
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
	#[cfg(windows)]
	use std::path::PathBuf;

	use super::Encryption;
	#[cfg(windows)]
	use super::{Filesystem, NAME};
	#[cfg(windows)]
	use crate::check::Check;

	#[cfg(windows)]
	const NAMESPACE: &str = "root/cimv2/security/microsoftvolumeencryption";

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

	#[cfg(windows)]
	pub async fn gather(paths: &[PathBuf]) -> Result<Vec<Filesystem>, Check> {
		let stdout = probe(NAMESPACE)
			.await
			.map_err(|err| Check::broken(NAME, "BitLocker status unreadable", err))?;
		let mut found: Vec<Filesystem> = Vec::new();
		for path in paths {
			let path = path.to_string_lossy();
			let (mount, reading) = match drive_of(&path) {
				Some(drive) => (format!("{drive}\\"), reading_for(&stdout, &drive)),
				None => (path.into_owned(), Err("not on a drive letter".to_string())),
			};
			if !found.iter().any(|fs| fs.mount == mount) {
				found.push(Filesystem { reading, mount });
			}
		}
		Ok(found)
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
	use super::linux::{crypt_beneath, holding, unlock_of};
	use super::windows::{drive_of, reading_for};
	use super::*;
	use crate::host::mountinfo;

	fn fs(mount: &str, reading: Result<Encryption, String>) -> Filesystem {
		Filesystem {
			mount: mount.into(),
			reading,
		}
	}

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
	fn encrypted_filesystems_pass_and_the_rest_warn() {
		let check = grade(&[
			fs("/", Ok(Encryption::Luks(Unlock::Keyfile))),
			fs("/srv", Ok(Encryption::None)),
		]);
		let instances = check.instances.as_ref().unwrap();
		assert!(matches!(instances[0].status, CheckStatus::Pass));
		assert_eq!(instances[0].detail["unlock"], "keyfile");
		assert!(matches!(instances[1].status, CheckStatus::Warning(_)));
		assert!(matches!(check.status, CheckStatus::Warning(_)));
	}

	#[test]
	fn nothing_readable_is_broken() {
		let check = grade(&[fs("/", Err("gone".into()))]);
		assert!(matches!(check.status, CheckStatus::Broken(_)));
		assert!(check.instances.is_none());
	}

	#[test]
	fn one_unreadable_beside_a_readable_one_is_a_warning_instance() {
		let check = grade(&[
			fs("/", Ok(Encryption::BitLocker)),
			fs("/srv", Err("gone".into())),
		]);
		let instances = check.instances.as_ref().unwrap();
		assert!(matches!(instances[1].status, CheckStatus::Warning(_)));
		assert_eq!(instances[1].detail["error"], "gone");
	}

	#[test]
	fn luks_is_found_directly_and_beneath_lvm() {
		let tmp = tempfile::tempdir().unwrap();
		let sys = tmp.path();
		block(sys, "nvme0n1p3", None, &[]);
		block(sys, "dm-0", Some("CRYPT-LUKS2-abc-root"), &["nvme0n1p3"]);
		block(sys, "dm-1", Some("LVM-xyz"), &["dm-0"]);
		block(sys, "sda1", None, &[]);

		assert_eq!(
			crypt_beneath(sys, "dm-0").unwrap().as_deref(),
			Some("dm-0-volume")
		);
		assert_eq!(
			crypt_beneath(sys, "dm-1").unwrap().as_deref(),
			Some("dm-0-volume")
		);
		assert_eq!(crypt_beneath(sys, "sda1").unwrap(), None);
		assert!(crypt_beneath(sys, "sdz9").is_err());
	}

	#[test]
	fn a_plain_device_beside_an_encrypted_one_is_not_encrypted() {
		let tmp = tempfile::tempdir().unwrap();
		let sys = tmp.path();
		block(sys, "sda1", None, &[]);
		block(sys, "sdb1", None, &[]);
		block(sys, "dm-0", Some("CRYPT-LUKS2-abc-a"), &["sda1"]);
		block(sys, "dm-1", Some("CRYPT-LUKS2-def-b"), &["sdb1"]);
		block(sys, "dm-2", Some("LVM-mixed"), &["dm-0", "sdb1"]);
		block(sys, "dm-3", Some("LVM-both"), &["dm-0", "dm-1"]);
		block(sys, "dm-4", Some("CRYPT-PLAIN-swap"), &["sdb1"]);

		assert_eq!(crypt_beneath(sys, "dm-2").unwrap(), None);
		assert_eq!(
			crypt_beneath(sys, "dm-3").unwrap().as_deref(),
			Some("dm-0-volume")
		);
		assert_eq!(crypt_beneath(sys, "dm-4").unwrap(), None);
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

	#[test]
	fn paths_are_graded_once_per_filesystem_by_its_shortest_mount() {
		let mounts = mountinfo::parse(
			"29 1 0:26 / / rw - btrfs /dev/mapper/root rw\n\
			30 29 0:26 /@postgres /var/lib/postgresql rw - btrfs /dev/mapper/root rw\n\
			31 29 259:4 / /srv rw - ext4 /dev/nvme1n1p1 rw\n",
		);
		let found = holding(
			&[
				"/".into(),
				"/var/lib/postgresql/16".into(),
				"/srv/tamanu".into(),
			],
			&mounts,
		);
		let found: Vec<(&str, &str)> = found
			.iter()
			.map(|(key, mount)| (key.as_str(), mount.source.as_str()))
			.collect();
		assert_eq!(
			found,
			vec![("/", "/dev/mapper/root"), ("/srv", "/dev/nvme1n1p1")]
		);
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
			30 1 0:26 / /srv rw - btrfs /dev/null rw\n\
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
		let mounts = mountinfo::parse("30 1 0:26 / /srv rw - btrfs /dev/null rw\n");
		assert_eq!(
			block_names(sys, &mounts[0]),
			Ok(vec!["null".to_string(), "sdb1".to_string()])
		);
	}

	#[cfg(any(target_os = "linux", windows))]
	#[tokio::test]
	async fn this_machine_is_read() {
		let found = match gather(&[crate::host::disk_free::system_root()]).await {
			Ok(found) => found,
			Err(check) if matches!(check.status, CheckStatus::Skip(_)) => return,
			Err(check) => panic!("{:?}: {}", check.status, check.summary),
		};
		assert_eq!(found.len(), 1);
		println!("{} {:?}", found[0].mount, found[0].reading);
		match &found[0].reading {
			Ok(_) => {}
			Err(err) if err.contains("not a block device") => {}
			Err(err) => panic!("{err}"),
		}
	}

	#[cfg(windows)]
	#[tokio::test]
	async fn a_missing_namespace_reads_as_bitlocker_absent() {
		let out = super::windows::probe("root/cimv2/security/nosuchnamespace")
			.await
			.unwrap();
		assert_eq!(out.trim(), "absent");
		assert_eq!(reading_for(&out, "C:"), Ok(Encryption::None));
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
