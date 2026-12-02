//! What is known about a cluster a backup definition names, and whether it can
//! archive.

// spec: WARC

use std::{
	collections::BTreeMap,
	path::{Path, PathBuf},
};

use bes_errors::Result;
use bestool_canopy::schema::ArchiveState;
use snafu::{OptionExt as _, ResultExt as _};

use super::conf::{self, Settings};
use crate::actions::canopy::backup::{
	config::BackupDef,
	method::{Method, PostgresqlConfig},
	postgresql::{
		control::{self, ControlData},
		resolve::{self, ResolvedCluster},
	},
};

/// The file alertd writes its settings to, and so the only one it may override.
pub const AUTO_CONF: &str = "postgresql.auto.conf";

/// A cluster that one or more `postgresql` definitions capture.
#[derive(Debug, Clone)]
pub struct Cluster {
	/// The types of every definition capturing it, sorted. The first is its base
	/// backup type.
	pub types: Vec<String>,
	/// The first definition's settings, which say how to reach it.
	pub config: PostgresqlConfig,
	pub resolved: ResolvedCluster,
	/// The data directory with symlinks resolved.
	pub data_dir: PathBuf,
}

impl Cluster {
	/// The base backup type: the first of the capturing types in sorted order.
	pub fn base_backup_type(&self) -> &str {
		&self.types[0]
	}

	/// The major version, from the data directory's own record of it.
	pub fn major_version(&self) -> Option<i32> {
		let text = std::fs::read_to_string(self.data_dir.join("PG_VERSION")).ok()?;
		text.trim().split('.').next()?.parse().ok()
	}

	pub fn auto_conf(&self) -> PathBuf {
		self.data_dir.join(AUTO_CONF)
	}

	/// Where `postgresql.conf` is: in the data directory, or where the Debian
	/// layout keeps it.
	pub fn conf(&self) -> PathBuf {
		conf_path(&self.data_dir, &self.resolved)
	}

	/// The settings the configuration files give.
	pub fn file_settings(&self) -> Settings {
		conf::read(&self.conf(), &self.auto_conf())
	}

	/// Whether the cluster is set to be a standby when it starts.
	pub fn standby_signalled(&self) -> bool {
		["standby.signal", "recovery.signal"]
			.iter()
			.any(|name| self.data_dir.join(name).exists())
	}
}

fn conf_path(data_dir: &Path, resolved: &ResolvedCluster) -> PathBuf {
	let in_data = data_dir.join("postgresql.conf");
	if in_data.exists() {
		return in_data;
	}
	#[cfg(unix)]
	{
		let debian = Path::new("/etc/postgresql")
			.join(&resolved.version)
			.join(&resolved.cluster)
			.join("postgresql.conf");
		if debian.exists() {
			return debian;
		}
	}
	#[cfg(not(unix))]
	let _ = resolved;
	in_data
}

/// The clusters the definitions capture, one for each distinct data directory.
///
/// A definition whose data directory can't be found or read contributes
/// nothing, since nothing names its archive.
pub fn clusters(definitions: &[BackupDef]) -> Vec<Cluster> {
	let mut by_dir: BTreeMap<PathBuf, Cluster> = BTreeMap::new();
	for definition in definitions {
		let Method::Postgresql(config) = &definition.method else {
			continue;
		};
		let Ok(resolved) = resolve::resolve(config) else {
			continue;
		};
		let Ok(data_dir) = std::fs::canonicalize(&resolved.data_dir) else {
			continue;
		};
		by_dir
			.entry(data_dir.clone())
			.and_modify(|cluster| {
				cluster.types.push(definition.r#type.clone());
				cluster.types.sort();
				cluster.types.dedup();
			})
			.or_insert_with(|| Cluster {
				types: vec![definition.r#type.clone()],
				config: config.clone(),
				resolved,
				data_dir,
			});
	}
	by_dir.into_values().collect()
}

/// The port a cluster answers on: the definition's URL or `port`, else the
/// cluster's own configuration, else postgres's default.
pub fn port(cluster: &Cluster, files: &Settings) -> u16 {
	let from_url = cluster
		.config
		.connection_url
		.as_deref()
		.and_then(|url| url.parse::<tokio_postgres::Config>().ok())
		.and_then(|config| config.get_ports().first().copied());
	from_url
		.or(cluster.config.port)
		.or_else(|| files.value("port")?.parse().ok())
		.unwrap_or(5432)
}

/// Read a cluster's control file.
pub async fn control_data(cluster: &Cluster) -> Result<ControlData> {
	control::read(&cluster.data_dir, &cluster.resolved.version).await
}

/// Where an archiving setting is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
	/// Not set: postgres's own default.
	Default,
	/// In `postgresql.auto.conf`, where alertd writes.
	AutoConf,
	/// Anywhere else, described for the reason given.
	Elsewhere(String),
}

/// An archiving setting as the cluster has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
	pub value: String,
	pub source: Source,
	/// Whether its value waits on a restart to take effect.
	pub pending_restart: bool,
}

impl Setting {
	fn default_of(value: &str) -> Self {
		Self {
			value: value.to_owned(),
			source: Source::Default,
			pending_restart: false,
		}
	}

	fn from_file(settings: &Settings, name: &str, auto_conf: &Path, default: &str) -> Self {
		match settings.get(name) {
			None => Self::default_of(default),
			Some(found) => Self {
				value: found.value.clone(),
				source: if found.file == auto_conf {
					Source::AutoConf
				} else {
					Source::Elsewhere(format!("set in {}", found.file.display()))
				},
				pending_restart: false,
			},
		}
	}
}

/// What a running server reports about its own writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
	pub timeline: u32,
	/// The position it has written WAL to, as postgres prints one.
	pub written_lsn: String,
	/// The segment it is writing.
	pub writing_segment: String,
}

/// What can be told about a cluster's archiving, from the server when it
/// answers and from its files and control file when it doesn't.
#[derive(Debug, Clone)]
pub struct Observed {
	pub system_identifier: u64,
	pub major_version: i32,
	pub segment_size: u64,
	pub port: u16,
	/// The timeline the cluster is on. A running server's, else the control
	/// file's.
	pub timeline: u32,
	/// Set only while the server answers.
	pub position: Option<Position>,
	pub wal_level: String,
	pub standby: bool,
	pub archive_mode: Setting,
	pub archive_command: Setting,
	pub archive_library: Setting,
	pub archive_timeout: Setting,
	/// Whether the server answered.
	pub running: bool,
}

/// Read what a cluster's configuration files and control file say, for a
/// cluster whose server isn't answering.
pub fn observe_stopped(
	cluster: &Cluster,
	control: &ControlData,
	files: &Settings,
	port: u16,
) -> Observed {
	let auto = cluster.auto_conf();
	Observed {
		system_identifier: control.system_identifier,
		major_version: cluster.major_version().unwrap_or_default(),
		segment_size: control.segment_size,
		port,
		timeline: control.timeline,
		position: None,
		wal_level: files.value("wal_level").unwrap_or("replica").to_owned(),
		standby: cluster.standby_signalled(),
		archive_mode: Setting::from_file(files, "archive_mode", &auto, "off"),
		archive_command: Setting::from_file(files, "archive_command", &auto, ""),
		archive_library: Setting::from_file(files, "archive_library", &auto, ""),
		archive_timeout: Setting::from_file(files, "archive_timeout", &auto, "0"),
		running: false,
	}
}

const SETTINGS_QUERY: &str = "
	SELECT name, setting, source, sourcefile, pending_restart
	FROM pg_settings
	WHERE name IN ('wal_level', 'archive_mode', 'archive_command', 'archive_library', 'archive_timeout')
";

/// Read what a running server says about itself, over `client`.
pub async fn observe_running(
	cluster: &Cluster,
	control: &ControlData,
	port: u16,
	client: &tokio_postgres::Client,
) -> Result<Observed> {
	let auto = cluster.auto_conf();
	let auto_canonical = std::fs::canonicalize(&auto).unwrap_or(auto);

	let mut settings: BTreeMap<String, Setting> = BTreeMap::new();
	let mut wal_level = String::new();
	for row in client
		.query(SETTINGS_QUERY, &[])
		.await
		.whatever_context("reading the cluster's settings")?
	{
		let name: String = row.get("name");
		let value: String = row.get("setting");
		let source: String = row.get("source");
		let file: Option<String> = row.get("sourcefile");
		let pending: bool = row.get("pending_restart");
		if name == "wal_level" {
			wal_level = value;
			continue;
		}
		let source = match (source.as_str(), file) {
			("default" | "override", _) => Source::Default,
			("configuration file", Some(file))
				if std::fs::canonicalize(&file).is_ok_and(|file| file == auto_canonical) =>
			{
				Source::AutoConf
			}
			("configuration file", Some(file)) => Source::Elsewhere(format!("set in {file}")),
			(other, _) => Source::Elsewhere(format!("set by the {other}")),
		};
		settings.insert(
			name,
			Setting {
				value,
				source,
				pending_restart: pending,
			},
		);
	}
	let mut take = |name: &str, default: &str| {
		settings
			.remove(name)
			.unwrap_or_else(|| Setting::default_of(default))
	};

	let standby: bool = client
		.query_one("SELECT pg_is_in_recovery()", &[])
		.await
		.whatever_context("asking whether the cluster is a standby")?
		.get(0);
	let (timeline, position) = if standby {
		(control.timeline, None)
	} else {
		let row = client
			.query_one(
				"SELECT pg_current_wal_lsn()::text, pg_walfile_name(pg_current_wal_lsn())",
				&[],
			)
			.await
			.whatever_context("reading where the cluster is writing")?;
		let written_lsn: String = row.get(0);
		let writing_segment: String = row.get(1);
		let timeline = writing_segment
			.get(..8)
			.and_then(|hex| u32::from_str_radix(hex, 16).ok())
			.whatever_context("unreadable segment name from the cluster")?;
		(
			timeline,
			Some(Position {
				timeline,
				written_lsn,
				writing_segment,
			}),
		)
	};

	Ok(Observed {
		system_identifier: control.system_identifier,
		major_version: cluster.major_version().unwrap_or_default(),
		segment_size: control.segment_size,
		port,
		timeline,
		position,
		wal_level,
		standby,
		archive_mode: take("archive_mode", "off"),
		archive_command: take("archive_command", ""),
		archive_library: take("archive_library", ""),
		archive_timeout: take("archive_timeout", "0"),
		running: true,
	})
}

/// Why a cluster is not one alertd prepares, when it isn't.
///
/// `refused` is what postgres said to alertd's last attempt to prepare it.
pub fn not_ready_reason(
	cluster: &Cluster,
	observed: &Observed,
	refused: Option<&str>,
) -> Option<String> {
	let mut reasons = Vec::new();
	if observed.wal_level == "minimal" {
		reasons.push("wal_level is minimal, which archives nothing".to_owned());
	}
	if observed.standby {
		reasons.push("the cluster is a standby, in recovery".to_owned());
	}
	for (name, setting) in [
		("archive_mode", &observed.archive_mode),
		("archive_command", &observed.archive_command),
	] {
		if let Source::Elsewhere(place) = &setting.source {
			reasons.push(format!("{name} is {place}, not in {AUTO_CONF}"));
		}
	}
	if observed.archive_library.source != Source::Default
		&& !observed.archive_library.value.is_empty()
	{
		reasons.push("archive_library is set, which replaces archive_command".to_owned());
	}
	if cluster.types.len() > 1 {
		reasons.push(format!(
			"the cluster is captured by more than one backup definition, of types {}",
			cluster.types.join(", ")
		));
	}
	if let Some(refused) = refused {
		reasons.push(format!("postgres refused the changes: {refused}"));
	}
	(!reasons.is_empty()).then(|| reasons.join("; "))
}

/// Whether `archive_mode` has taken effect in the running server, or will as
/// soon as a stopped one starts.
pub fn archive_mode_effective(observed: &Observed) -> bool {
	matches!(observed.archive_mode.value.as_str(), "on" | "always")
		&& !observed.archive_mode.pending_restart
}

/// The state a cluster reports.
///
/// A cluster waiting only on a restart, or only on its server to start, is
/// never `not-ready`: Canopy stops naming a cluster that reports itself not
/// ready, so reporting an outage that way would turn archiving off as the
/// server came back.
pub fn state(not_ready: Option<&str>, named: bool, observed: &Observed) -> ArchiveState {
	if not_ready.is_some() {
		ArchiveState::NotReady
	} else if !named {
		ArchiveState::Ready
	} else if archive_mode_effective(observed) {
		ArchiveState::Archiving
	} else {
		ArchiveState::WaitingRestart
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn cluster(types: &[&str]) -> Cluster {
		Cluster {
			types: types.iter().map(|t| (*t).to_owned()).collect(),
			config: PostgresqlConfig {
				cluster: "main".into(),
				data_dir: None,
				version: None,
				connection_url: None,
				port: None,
				socket: None,
				strategy: None,
				staging_dir: None,
				service_name: None,
				archive_timeout: None,
			},
			resolved: ResolvedCluster {
				data_dir: "/var/lib/postgresql/16/main".into(),
				version: "16".into(),
				cluster: "main".into(),
			},
			data_dir: "/var/lib/postgresql/16/main".into(),
		}
	}

	fn setting(value: &str, source: Source) -> Setting {
		Setting {
			value: value.into(),
			source,
			pending_restart: false,
		}
	}

	fn observed() -> Observed {
		Observed {
			system_identifier: 1,
			major_version: 16,
			segment_size: 16 << 20,
			port: 5432,
			timeline: 1,
			position: None,
			wal_level: "replica".into(),
			standby: false,
			archive_mode: Setting::default_of("off"),
			archive_command: Setting::default_of(""),
			archive_library: Setting::default_of(""),
			archive_timeout: Setting::default_of("0"),
			running: true,
		}
	}

	#[test]
	fn a_plain_cluster_is_ready_to_prepare() {
		assert_eq!(not_ready_reason(&cluster(&["pg"]), &observed(), None), None);
	}

	#[test]
	fn each_unpreparable_condition_gives_its_reason() {
		let c = cluster(&["pg"]);

		let mut o = observed();
		o.wal_level = "minimal".into();
		assert!(
			not_ready_reason(&c, &o, None)
				.unwrap()
				.contains("wal_level is minimal")
		);

		let mut o = observed();
		o.standby = true;
		assert!(not_ready_reason(&c, &o, None).unwrap().contains("standby"));

		let mut o = observed();
		o.archive_command = setting(
			"cp %p /mnt/%f",
			Source::Elsewhere("set in /etc/postgresql/16/main/postgresql.conf".into()),
		);
		let reason = not_ready_reason(&c, &o, None).unwrap();
		assert!(reason.contains("archive_command"), "{reason}");
		assert!(reason.contains("postgresql.conf"), "{reason}");

		let mut o = observed();
		o.archive_mode = setting("on", Source::Elsewhere("set by the command line".into()));
		assert!(
			not_ready_reason(&c, &o, None)
				.unwrap()
				.contains("archive_mode")
		);

		let mut o = observed();
		o.archive_library = setting("basic_archive", Source::AutoConf);
		assert!(
			not_ready_reason(&c, &o, None)
				.unwrap()
				.contains("archive_library")
		);

		assert!(
			not_ready_reason(&c, &observed(), Some("permission denied to set parameter"))
				.unwrap()
				.contains("permission denied")
		);
	}

	#[test]
	fn settings_in_auto_conf_are_the_daemons_own() {
		let mut o = observed();
		o.archive_mode = setting("on", Source::AutoConf);
		o.archive_command = setting("true", Source::AutoConf);
		assert_eq!(not_ready_reason(&cluster(&["pg"]), &o, None), None);
	}

	#[test]
	fn an_empty_archive_library_is_not_a_setting() {
		let mut o = observed();
		o.archive_library = setting("", Source::Elsewhere("set in x".into()));
		assert_eq!(not_ready_reason(&cluster(&["pg"]), &o, None), None);
	}

	#[test]
	fn a_cluster_with_two_definitions_names_both_types() {
		let c = cluster(&["pg-a", "pg-b"]);
		let reason = not_ready_reason(&c, &observed(), None).unwrap();
		assert!(reason.contains("pg-a, pg-b"), "{reason}");
		assert_eq!(c.base_backup_type(), "pg-a");
	}

	#[test]
	fn the_state_follows_naming_and_whether_archive_mode_is_in_effect() {
		let mut o = observed();
		assert_eq!(state(None, false, &o), ArchiveState::Ready);
		assert_eq!(state(None, true, &o), ArchiveState::WaitingRestart);

		o.archive_mode = Setting {
			value: "on".into(),
			source: Source::AutoConf,
			pending_restart: true,
		};
		assert_eq!(state(None, false, &o), ArchiveState::Ready);
		assert_eq!(state(None, true, &o), ArchiveState::WaitingRestart);

		o.archive_mode.pending_restart = false;
		assert_eq!(state(None, true, &o), ArchiveState::Archiving);
		assert_eq!(state(None, false, &o), ArchiveState::Ready);

		assert_eq!(state(Some("why"), true, &o), ArchiveState::NotReady);
	}

	#[test]
	fn a_stopped_cluster_set_to_archive_reports_archiving_while_named() {
		let mut o = observed();
		o.running = false;
		o.archive_mode = setting("on", Source::AutoConf);
		assert_eq!(state(None, true, &o), ArchiveState::Archiving);
	}

	fn write(dir: &Path, name: &str, text: &str) {
		std::fs::write(dir.join(name), text).unwrap();
	}

	#[test]
	fn a_stopped_cluster_is_read_from_its_files() {
		let dir = tempfile::tempdir().unwrap();
		write(dir.path(), "PG_VERSION", "16\n");
		write(
			dir.path(),
			"postgresql.conf",
			"port = 5433\nwal_level = minimal\narchive_command = 'x'\n",
		);
		write(dir.path(), AUTO_CONF, "archive_mode = 'on'\n");
		write(dir.path(), "standby.signal", "");
		let mut c = cluster(&["pg"]);
		c.data_dir = dir.path().to_owned();
		c.resolved.data_dir = dir.path().to_owned();

		let files = c.file_settings();
		assert_eq!(port(&c, &files), 5433);
		let control = ControlData {
			system_identifier: 99,
			timeline: 3,
			checkpoint_location: "0/1".into(),
			segment_size: 64 << 20,
		};
		let o = observe_stopped(&c, &control, &files, 5433);
		assert_eq!(o.system_identifier, 99);
		assert_eq!(o.timeline, 3);
		assert_eq!(o.segment_size, 64 << 20);
		assert_eq!(o.major_version, 16);
		assert!(o.standby);
		assert_eq!(o.wal_level, "minimal");
		assert_eq!(o.archive_mode, setting("on", Source::AutoConf));
		assert!(matches!(o.archive_command.source, Source::Elsewhere(_)));
		assert!(!o.running);
		assert!(o.position.is_none());
	}

	#[test]
	fn the_definition_decides_the_port_before_the_cluster_does() {
		let mut c = cluster(&["pg"]);
		let files = Settings::default();
		assert_eq!(port(&c, &files), 5432);
		c.config.port = Some(5440);
		assert_eq!(port(&c, &files), 5440);
		c.config.connection_url = Some("postgresql://u@localhost:5441/postgres".into());
		assert_eq!(port(&c, &files), 5441);
	}
}
