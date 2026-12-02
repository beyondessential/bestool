//! Non-check facts attached to every doctor run: OS, virtualisation,
//! filesystems, network capability probes.

use std::{
	collections::BTreeMap,
	io,
	net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
	path::PathBuf,
	time::Duration,
};

use serde::Serialize;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};
use tokio::net::TcpStream;
use tracing::debug;
use url::Url;

#[cfg(any(target_os = "linux", windows))]
use crate::host::disk_encryption::{self, Encryption};

pub use virtualisation::detect_virtualisation;

mod virtualisation;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Link-local IMDS endpoint on EC2. Reachable only from within an instance.
const IMDS_BASE: &str = "http://169.254.169.254/latest";
/// Kept short: off-EC2 the address is unroutable, so every request must fail
/// fast rather than stalling the whole sweep.
const IMDS_TIMEOUT: Duration = Duration::from_secs(2);
const IPV4_PROBE_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443);
const IPV6_PROBE_ADDR: SocketAddr = SocketAddr::new(
	IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
	443,
);
const NAT64_PROBE_HOST: &str = "ipv4only.arpa";

/// One filesystem mounted from a storage device, at the mount point it is
/// known by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Filesystem {
	pub mountpoint: String,
	pub fs_type: String,
	/// How the storage beneath it is encrypted at rest: `luks`, `bitlocker` or
	/// `none`. Absent where the machine could not tell.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub encryption: Option<&'static str>,
	/// How a LUKS volume beneath it is unlocked at boot, as the crypttab
	/// declares: `tpm`, `keyfile`, `empty` or `unknown`.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub unlock: Option<&'static str>,
}

impl Filesystem {
	fn new(mountpoint: String, fs_type: String) -> Self {
		Self {
			mountpoint,
			fs_type,
			encryption: None,
			unlock: None,
		}
	}

	#[cfg(any(target_os = "linux", windows))]
	fn with_encryption(mut self, reading: Result<Encryption, String>) -> Self {
		match reading {
			Ok(encryption) => {
				self.encryption = Some(encryption.as_str());
				self.unlock = encryption.unlock();
			}
			Err(err) => debug!(mountpoint = %self.mountpoint, %err, "disk encryption unreadable"),
		}
		self
	}
}

/// The machine's own facts: the box, its operating system, its hardware, its
/// network identity, and the agent reporting on it.
///
/// Field names match (and extend) the previous `SendStatusToMetaServer` shape
/// in Tamanu's `packages/shared/src/tasks/SendStatusToMetaServer.js`, so
/// downstream parsing of historic rows stays compatible.
///
/// spec: SUBJ
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineInfo {
	/// The version of bestool installed on this machine, for information and
	/// statistics. Absent where the reporting agent is not bestool and bestool
	/// is not installed. A machine fact: an application has none.
	///
	/// spec: SUBJ
	#[serde(skip_serializing_if = "Option::is_none")]
	pub bestool_version: Option<String>,
	pub hostname: Option<String>,
	/// OS-level system timezone. Distinct from an application's configured
	/// zone, which is reported against the application; drift between the two
	/// is still gradable wherever one sweep holds both.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub os_timezone: Option<String>,

	/// Seconds since boot. Like the processor count and the memory below,
	/// absent when the operating system gave no reading, which it reports as
	/// zero, rather than sent as that zero.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub uptime_secs: Option<u64>,
	/// Logical CPU count (what load average is relative to, i.e. `nproc`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cpu_cores: Option<usize>,
	/// Total physical memory, in bytes.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub total_memory_bytes: Option<u64>,
	pub os_kind: &'static str,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub os_name: Option<String>,
	/// The operating system's version, such as os-release's `VERSION_ID`.
	/// Absent where the system names none, as a rolling release does, rather
	/// than filled with a description of the release.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub os_version: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub kernel: Option<String>,
	pub arch: String,
	/// Whether this host is a guest: `true` virtualised, `false` bare metal,
	/// `null` when detection came up empty. Always serialised, including the
	/// null — an absent answer is a distinct fact from a negative one, and
	/// collapsing the two is how Windows hosts spent so long looking physical.
	pub virtualised: Option<bool>,
	/// The hypervisor, in `systemd-detect-virt`'s vocabulary (`microsoft`,
	/// `amazon`, `vmware`, `kvm`, …), or `none` on bare metal. Absent when we
	/// couldn't tell either way.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub virtualisation: Option<String>,
	pub filesystems: Vec<Filesystem>,
	/// Whether the machine reaches the internet over IPv4, IPv6, and NAT64,
	/// `null` for one nothing determined. Always serialised, including the
	/// null, for the reason [`virtualised`](Self::virtualised) is: a consumer
	/// whose own probe could not tell says so, rather than reporting the
	/// machine unreachable.
	pub ipv4: Option<bool>,
	pub ipv6: Option<bool>,
	pub nat64: Option<bool>,
	/// EC2 instance tags read from IMDS, when running on an AWS instance that
	/// exposes them. Absent off-EC2 or when instance metadata tags aren't
	/// enabled for the instance.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub instance_tags: Option<BTreeMap<String, String>>,
}

/// A Tamanu deployment's own facts.
///
/// Named for the product it describes rather than for applications in general:
/// every field here is Tamanu's, so another application type reporting them
/// would be the misattribution `SUBJ` exists to prevent.
///
/// Every field is about the application rather than the box under it, so it
/// reports no `bestoolVersion`, no hostname, and none of the machine's hardware.
///
/// spec: SUBJ
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TamanuInfo {
	/// Version of the deployment. Absent when it could not be resolved from
	/// either the install or the database.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tamanu_version: Option<String>,
	/// Whether this application is a `central` or `facility`, when known.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tamanu_server_kind: Option<&'static str>,
	/// Filesystem root of the install, when one was found on disk. Absent on
	/// hosts driven by `TAMANU_DATABASE_URL` alone (no install).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tamanu_root: Option<String>,
	/// Version of the Node.js runtime the application executes under (bare, no
	/// leading `v`). Omitted when no runtime could be resolved.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub node_version: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub canonical_url: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub current_sync_tick: Option<String>,
	/// Effective timezone in use by the application (from `primaryTimeZone` /
	/// `countryTimeZone` config).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub timezone: Option<String>,
	/// Mobile devices that synced to this central in the last 30 days.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub active_mobile_devices: Option<i64>,
}

/// The Postgres installation's own facts.
///
/// The server's version is its own, not that of whatever connects to it, so it
/// is reported here rather than against each application using the database.
///
/// spec: SUBJ
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresInfo {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub pg_version: Option<String>,
}

/// The mSupply installation's own facts.
///
/// Its type travels with the application report rather than here, and the
/// product version is the only other thing it reports.
///
/// spec: SUBJ
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MsupplyInfo {
	/// The installed product version, absent when the installation pins none.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub msupply_version: Option<String>,
}

/// The Tupaia installation's own facts.
///
/// Its type travels with the application report rather than here, and the
/// checked-out commit, as its product version, is the only other thing it
/// reports.
///
/// spec: SUBJ
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TupaiaInfo {
	/// The full hash of the checked-out commit, absent when it cannot be read.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tupaia_version: Option<String>,
}

/// Optional inputs sourced from the Tamanu DB / config that aren't trivially
/// available at gather time. Doctor populates these from its own DB connection.
#[derive(Debug, Clone, Default)]
pub struct ServerFacts {
	pub canonical_url: Option<String>,
	pub current_sync_tick: Option<String>,
	pub timezone: Option<String>,
	pub active_mobile_devices: Option<i64>,
	pub pg_version: Option<String>,
	pub tamanu_root: Option<String>,
	pub tamanu_server_kind: Option<&'static str>,
}

/// Whether the machine reaches the internet, each way it may.
///
/// spec: SUBJ
#[derive(Debug, Clone, Copy)]
pub struct Reachability {
	pub ipv4: bool,
	pub ipv6: bool,
	pub nat64: bool,
}

/// Probe what the machine reaches, by opening a connection each way.
///
/// Apart from [`gather_machine`], so a consumer that determines reachability
/// through its own probes takes the machine's other facts without making these
/// requests and discarding their answers.
pub async fn probe_reachability() -> Reachability {
	let (ipv4, ipv6, nat64) = futures::join!(probe_ipv4(), probe_ipv6(), probe_nat64());
	Reachability { ipv4, ipv6, nat64 }
}

/// The machine's own facts, gathered without any application on it.
///
/// `bestool_version` is the version of bestool installed on the machine, when
/// it is. `excluded_mounts` are the mounts the consumer leaves out of the
/// `inodes` check, which the filesystems fact leaves out too (see
/// [`is_excluded_mount`](crate::host::is_excluded_mount)).
///
/// Reachability is left undetermined: a consumer that reports it takes it from
/// [`probe_reachability`], or from its own probes, and attaches it with
/// [`MachineInfo::with_reachability`].
///
/// spec: SUBJ
pub async fn gather_machine(
	bestool_version: Option<&str>,
	excluded_mounts: &[PathBuf],
) -> MachineInfo {
	let (virt, instance_tags, mut filesystems) = futures::join!(
		detect_virtualisation(),
		fetch_imds_tags(),
		filesystems(excluded_mounts)
	);
	// EC2 encrypts volumes beneath the instance, where it cannot see, so finding
	// none from inside says nothing either way.
	if virt.as_deref() == Some("amazon") {
		for fs in &mut filesystems {
			if fs.encryption == Some("none") {
				fs.encryption = None;
			}
		}
	}
	// No answer stays no answer: `None` here means "couldn't tell", never "bare
	// metal".
	let virtualised = virt.as_deref().map(|virt| virt != "none");

	let os_timezone = jiff::tz::TimeZone::system()
		.iana_name()
		.map(|s| s.to_string());

	let sys = System::new_with_specifics(
		RefreshKind::nothing()
			.with_cpu(CpuRefreshKind::nothing())
			.with_memory(MemoryRefreshKind::nothing().with_ram()),
	);

	MachineInfo {
		bestool_version: bestool_version.map(str::to_string),
		hostname: System::host_name(),
		os_timezone,
		uptime_secs: Some(System::uptime()).filter(|&secs| secs > 0),
		cpu_cores: Some(sys.cpus().len()).filter(|&cores| cores > 0),
		total_memory_bytes: Some(sys.total_memory()).filter(|&bytes| bytes > 0),
		os_kind: if cfg!(target_os = "linux") {
			"linux"
		} else if cfg!(target_os = "windows") {
			"windows"
		} else if cfg!(target_os = "macos") {
			"macos"
		} else {
			"other"
		},
		os_name: System::name(),
		os_version: System::os_version(),
		kernel: System::kernel_version(),
		arch: std::env::consts::ARCH.to_string(),
		virtualised,
		virtualisation: virt,
		filesystems,
		ipv4: None,
		ipv6: None,
		nat64: None,
		instance_tags,
	}
}

/// The filesystems mounted from a storage device, each once, at the mount point
/// it is known by (see [`known_as`](crate::host::mountinfo::known_as)), less the mounts
/// `excluded_mounts` names. Without the mount table, sysinfo's list of disks
/// stands in, one entry per mount.
///
/// spec: SUBJ#reported-facts
#[cfg(target_os = "linux")]
async fn filesystems(excluded_mounts: &[PathBuf]) -> Vec<Filesystem> {
	match crate::host::mountinfo::read().await {
		Ok(mounts) => {
			let crypttab = disk_encryption::crypttab();
			crate::host::mountinfo::storage_filesystems(&mounts, excluded_mounts)
				.into_iter()
				.map(|(mountpoint, fs_type)| {
					let reading = crate::host::mountinfo::at(&mounts, &mountpoint)
						.ok_or_else(|| "no mount at its mount point".to_string())
						.and_then(|mount| disk_encryption::of_mount(mount, &crypttab));
					Filesystem::new(mountpoint.to_string_lossy().into_owned(), fs_type)
						.with_encryption(reading)
				})
				.collect()
		}
		Err(err) => {
			debug!(%err, "mount table unreadable; listing filesystems from sysinfo");
			disks(excluded_mounts)
		}
	}
}

/// The machine's disks, one per mount: a drive letter each on Windows.
#[cfg(not(target_os = "linux"))]
async fn filesystems(excluded_mounts: &[PathBuf]) -> Vec<Filesystem> {
	let found = disks(excluded_mounts);
	#[cfg(windows)]
	let found = match disk_encryption::drives().await {
		Ok(drives) => found
			.into_iter()
			.map(|fs| {
				let reading = disk_encryption::of_mountpoint(&drives, &fs.mountpoint);
				fs.with_encryption(reading)
			})
			.collect(),
		Err(err) => {
			debug!(%err, "BitLocker status unreadable");
			found
		}
	};
	found
}

fn disks(excluded_mounts: &[PathBuf]) -> Vec<Filesystem> {
	Disks::new_with_refreshed_list()
		.iter()
		.filter(|d| !crate::host::is_excluded_mount(d.mount_point(), excluded_mounts))
		.map(|d| {
			Filesystem::new(
				d.mount_point().to_string_lossy().into_owned(),
				d.file_system().to_string_lossy().into_owned(),
			)
		})
		.collect()
}

impl MachineInfo {
	/// Report what the machine reaches, as probed.
	pub fn with_reachability(mut self, reachability: Reachability) -> Self {
		self.ipv4 = Some(reachability.ipv4);
		self.ipv6 = Some(reachability.ipv6);
		self.nat64 = Some(reachability.nat64);
		self
	}
}

/// Build the machine's, Tamanu's, and Postgres's fact blocks, as the alertd
/// daemon and the doctor report them.
///
/// The three are gathered together because one pass over the host answers
/// them all, but nothing crosses between them: each field lands on the subject
/// it is actually about, so a fact is absent when its subject genuinely lacks
/// it. The application block is meaningful only when the host has an
/// application; on a machine with none the caller discards it.
///
/// `bestool_version` is the version of the *calling* binary — it must be
/// provided by the caller (`env!("CARGO_PKG_VERSION")` resolved in the bestool
/// crate) rather than evaluated here, since in this library crate it would
/// resolve to the library's own version instead of the running binary's.
///
/// spec: SUBJ
#[cfg(feature = "daemon")]
pub async fn gather(
	bestool_version: &str,
	tamanu_version: Option<String>,
	facts: ServerFacts,
) -> (MachineInfo, TamanuInfo, PostgresInfo) {
	let excluded_mounts = crate::checks::machine::excluded_mounts();
	// The probes are the slowest thing here off-network, so they run alongside
	// the rest rather than after it.
	let (machine, reachability, node_version) = futures::join!(
		gather_machine(Some(bestool_version), &excluded_mounts),
		probe_reachability(),
		bestool_tamanu::server_info::detect_node_version(
			facts.tamanu_root.as_deref().map(std::path::Path::new),
			tamanu_version.as_deref(),
		),
	);
	let machine = machine.with_reachability(reachability);

	let application = TamanuInfo {
		tamanu_version,
		tamanu_server_kind: facts.tamanu_server_kind,
		tamanu_root: facts.tamanu_root,
		node_version,
		canonical_url: facts.canonical_url,
		current_sync_tick: facts.current_sync_tick,
		timezone: facts.timezone,
		active_mobile_devices: facts.active_mobile_devices,
	};

	let postgres = PostgresInfo {
		pg_version: facts.pg_version,
	};

	(machine, application, postgres)
}

/// Read EC2 instance tags via IMDSv2.
///
/// Uses the token-authenticated v2 flow: `PUT /api/token` then reads the tag
/// keys from `/meta-data/tags/instance` and fetches each value. Returns `None`
/// when not on EC2, when the token endpoint is unreachable, or when instance
/// metadata tags aren't enabled for the instance — this is best-effort host
/// context and never fails the sweep.
pub(crate) async fn fetch_imds_tags() -> Option<BTreeMap<String, String>> {
	let client = reqwest::Client::builder()
		.timeout(IMDS_TIMEOUT)
		.connect_timeout(IMDS_TIMEOUT)
		.build()
		.ok()?;

	let token = client
		.put(format!("{IMDS_BASE}/api/token"))
		.header("X-aws-ec2-metadata-token-ttl-seconds", "60")
		.send()
		.await
		.ok()?
		.error_for_status()
		.ok()?
		.text()
		.await
		.ok()?;

	let list = client
		.get(format!("{IMDS_BASE}/meta-data/tags/instance"))
		.header("X-aws-ec2-metadata-token", &token)
		.send()
		.await
		.ok()?
		.error_for_status()
		.ok()?
		.text()
		.await
		.ok()?;

	let keys = parse_tag_keys(&list);
	if keys.is_empty() {
		return None;
	}

	let mut tags = BTreeMap::new();
	for key in keys {
		let mut url = match Url::parse(&format!("{IMDS_BASE}/meta-data/tags/instance")) {
			Ok(url) => url,
			Err(err) => {
				debug!(%err, "could not build IMDS tag URL");
				continue;
			}
		};
		// `push` percent-encodes the segment, so tag keys with `aws:` prefixes
		// or other reserved characters resolve to the right path.
		match url.path_segments_mut() {
			Ok(mut segments) => {
				segments.push(&key);
			}
			Err(()) => continue,
		}

		match client
			.get(url)
			.header("X-aws-ec2-metadata-token", &token)
			.send()
			.await
			.and_then(|r| r.error_for_status())
		{
			Ok(resp) => match resp.text().await {
				Ok(value) => {
					tags.insert(key, value);
				}
				Err(err) => debug!(%key, %err, "could not read IMDS tag value"),
			},
			Err(err) => debug!(%key, %err, "could not fetch IMDS tag"),
		}
	}

	if tags.is_empty() { None } else { Some(tags) }
}

/// Parse the newline-separated tag key listing IMDS returns from
/// `/meta-data/tags/instance`, dropping blank lines.
fn parse_tag_keys(list: &str) -> Vec<String> {
	list.lines()
		.map(str::trim)
		.filter(|line| !line.is_empty())
		.map(String::from)
		.collect()
}

async fn probe_tcp(addr: SocketAddr) -> bool {
	match tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(addr)).await {
		Ok(Ok(_)) => true,
		Ok(Err(err)) => {
			debug!(?addr, %err, "tcp probe failed");
			false
		}
		Err(_) => {
			debug!(?addr, "tcp probe timed out");
			false
		}
	}
}

async fn probe_ipv4() -> bool {
	probe_tcp(IPV4_PROBE_ADDR).await
}

async fn probe_ipv6() -> bool {
	probe_tcp(IPV6_PROBE_ADDR).await
}

/// True if a NAT64 prefix is in use on the network: a system AAAA lookup for
/// `ipv4only.arpa` (an A-only name) returns a synthesised AAAA address.
async fn probe_nat64() -> bool {
	let result = tokio::time::timeout(PROBE_TIMEOUT, resolve_aaaa(NAT64_PROBE_HOST)).await;
	match result {
		Ok(Ok(present)) => present,
		Ok(Err(err)) => {
			debug!(%err, "nat64 probe failed");
			false
		}
		Err(_) => {
			debug!("nat64 probe timed out");
			false
		}
	}
}

async fn resolve_aaaa(host: &str) -> io::Result<bool> {
	use hickory_resolver::TokioResolver;

	let resolver = TokioResolver::builder_tokio()
		.map_err(io::Error::other)?
		.build()
		.map_err(io::Error::other)?;
	let response = resolver.ipv6_lookup(host).await.map_err(io::Error::other)?;
	Ok(!response.answers().is_empty())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_filesystem_leaves_out_encryption_it_could_not_read() {
		let fs = Filesystem::new("/".into(), "ext4".into());
		assert_eq!(
			serde_json::to_value(&fs).unwrap(),
			serde_json::json!({ "mountpoint": "/", "fsType": "ext4" })
		);
	}

	#[cfg(any(target_os = "linux", windows))]
	#[test]
	fn a_filesystem_carries_its_encryption_and_unlock() {
		use crate::host::disk_encryption::Unlock;

		let fs = Filesystem::new("/".into(), "btrfs".into());
		assert_eq!(
			serde_json::to_value(
				fs.clone()
					.with_encryption(Ok(Encryption::Luks(Unlock::Tpm)))
			)
			.unwrap(),
			serde_json::json!({
				"mountpoint": "/", "fsType": "btrfs", "encryption": "luks", "unlock": "tpm"
			})
		);
		assert_eq!(
			serde_json::to_value(fs.clone().with_encryption(Ok(Encryption::None))).unwrap(),
			serde_json::json!({ "mountpoint": "/", "fsType": "btrfs", "encryption": "none" })
		);
		assert_eq!(fs.clone().with_encryption(Err("unreadable".into())), fs);
	}

	#[test]
	fn parse_tag_keys_splits_and_trims_lines() {
		let list = "Name\nenvironment\naws:cloudformation:stack-name\n";
		assert_eq!(
			parse_tag_keys(list),
			vec![
				"Name".to_string(),
				"environment".to_string(),
				"aws:cloudformation:stack-name".to_string(),
			]
		);
	}

	#[test]
	fn parse_tag_keys_drops_blank_lines() {
		assert!(parse_tag_keys("").is_empty());
		assert!(parse_tag_keys("\n  \n\n").is_empty());
		assert_eq!(parse_tag_keys("\nName\n\n"), vec!["Name".to_string()]);
	}

	// Canopy reads the figure by this exact key.
	#[test]
	fn active_mobile_devices_goes_out_under_canopys_key_zero_included() {
		let info = TamanuInfo {
			active_mobile_devices: Some(0),
			..Default::default()
		};
		assert_eq!(
			serde_json::to_value(&info).unwrap()["activeMobileDevices"],
			serde_json::json!(0)
		);
		assert!(
			serde_json::to_value(TamanuInfo::default())
				.unwrap()
				.get("activeMobileDevices")
				.is_none()
		);
	}

	#[tokio::test]
	async fn the_machine_facts_determine_no_reachability_by_themselves() {
		let machine = gather_machine(None, &[]).await;
		assert_eq!(
			(machine.ipv4, machine.ipv6, machine.nat64),
			(None, None, None)
		);

		let machine = machine.with_reachability(Reachability {
			ipv4: true,
			ipv6: false,
			nat64: false,
		});
		assert_eq!(
			(machine.ipv4, machine.ipv6, machine.nat64),
			(Some(true), Some(false), Some(false))
		);
	}

	/// Canopy reads these three by key, and a machine nothing determined them
	/// for says so rather than reporting itself unreachable.
	#[test]
	fn reachability_goes_out_as_a_bool_or_a_null() {
		let probed = MachineInfo {
			ipv4: Some(true),
			ipv6: Some(false),
			..machine_info()
		};
		let probed = serde_json::to_value(&probed).unwrap();
		assert_eq!(probed["ipv4"], serde_json::json!(true));
		assert_eq!(probed["ipv6"], serde_json::json!(false));

		let undetermined = serde_json::to_value(machine_info()).unwrap();
		assert_eq!(undetermined["ipv4"], serde_json::Value::Null);
		assert_eq!(undetermined["nat64"], serde_json::Value::Null);
	}

	#[test]
	fn an_unread_hardware_fact_is_left_out() {
		let json = serde_json::to_value(machine_info()).unwrap();
		assert_eq!(json["cpuCores"], serde_json::json!(1));
		assert!(json.get("totalMemoryBytes").is_none());
	}

	fn machine_info() -> MachineInfo {
		MachineInfo {
			bestool_version: None,
			hostname: None,
			os_timezone: None,
			uptime_secs: Some(1),
			cpu_cores: Some(1),
			total_memory_bytes: None,
			os_kind: "linux",
			os_name: None,
			os_version: None,
			kernel: None,
			arch: "x86_64".into(),
			virtualised: None,
			virtualisation: None,
			filesystems: Vec::new(),
			ipv4: None,
			ipv6: None,
			nat64: None,
			instance_tags: None,
		}
	}
}
