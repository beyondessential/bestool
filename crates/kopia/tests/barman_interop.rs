//! Interoperability: read the archives barman-cloud's WAL archive writes,
//! under each compression this library reads, across a timeline switch.
//!
//! `#[ignore]`d, and it needs the archives and the local copies of every
//! archived file that `tests/barman_interop/run.sh` makes, so run that script
//! rather than this test. The script sets, besides the store's
//! `BARMAN_INTEROP_ENDPOINT`, `_BUCKET`, `_REGION`, `_ACCESS_KEY` and
//! `_SECRET_KEY`:
//!
//! - `BARMAN_INTEROP_PREFIX`: the destination's key prefix;
//! - `BARMAN_INTEROP_SERVERS`: comma-separated `server:compression` pairs, the
//!   compression being `zstd`, `gzip` or `none`;
//! - `BARMAN_INTEROP_COPY_DIR`: the local copies;
//! - `BARMAN_INTEROP_SEGMENT_SIZE`: the cluster's WAL segment size in bytes.
#![cfg(feature = "barman")]

use std::{
	collections::BTreeSet,
	fs,
	path::{Path, PathBuf},
	sync::Arc,
};

use bestool_kopia::{
	barman::{
		ArchivedObject, Classified, Client, Compression, Destination, FetchOutcome, SegmentName,
		SegmentSize, ServerName, Start, Timeline, TimelineHistory, WalFile, WalPosition, fetch,
		latest_timeline, list, reachability,
	},
	proxy::{Credentials, StaticCredentialProvider},
};
use tempfile::TempDir;

fn env(key: &str) -> String {
	std::env::var(key)
		.ok()
		.filter(|value| !value.is_empty())
		.unwrap_or_else(|| panic!("{key} is not set; run tests/barman_interop/run.sh"))
}

fn client() -> Client {
	let endpoint = env("BARMAN_INTEROP_ENDPOINT")
		.trim_end_matches('/')
		.to_owned();
	let host = endpoint
		.split_once("://")
		.expect("endpoint needs a scheme")
		.1
		.to_owned();
	Client::new(
		Destination {
			bucket: env("BARMAN_INTEROP_BUCKET"),
			prefix: env("BARMAN_INTEROP_PREFIX"),
			region: env("BARMAN_INTEROP_REGION"),
			endpoint,
			host,
		},
		Arc::new(StaticCredentialProvider(Credentials {
			access_key: env("BARMAN_INTEROP_ACCESS_KEY"),
			secret_key: env("BARMAN_INTEROP_SECRET_KEY"),
			session_token: None,
		})),
	)
	.expect("client")
}

fn servers() -> Vec<(ServerName, Compression)> {
	env("BARMAN_INTEROP_SERVERS")
		.split(',')
		.map(|entry| {
			let (name, compression) = entry
				.split_once(':')
				.unwrap_or_else(|| panic!("{entry:?} is not server:compression"));
			let compression = match compression {
				"zstd" => Compression::Zstd,
				"gzip" => Compression::Gzip,
				"none" => Compression::None,
				other => panic!("{other:?} is not a compression the library reads"),
			};
			(ServerName::new(name).expect("server name"), compression)
		})
		.collect()
}

/// The local copies of every archived file, by name.
fn copies() -> Vec<(WalFile, PathBuf)> {
	let dir = PathBuf::from(env("BARMAN_INTEROP_COPY_DIR"));
	let mut copies: Vec<(WalFile, PathBuf)> = fs::read_dir(&dir)
		.expect("read the copy directory")
		.map(|entry| {
			let path = entry.expect("copy directory entry").path();
			let name = path.file_name().unwrap().to_str().unwrap();
			let file = name
				.parse()
				.unwrap_or_else(|err| panic!("local copy {name:?}: {err}"));
			(file, path)
		})
		.collect();
	copies.sort_by_key(|(file, _)| file.to_string());
	copies
}

fn segments(copies: &[(WalFile, PathBuf)]) -> impl Iterator<Item = SegmentName> + '_ {
	copies.iter().filter_map(|(file, _)| match file {
		WalFile::Segment(segment) => Some(*segment),
		_ => None,
	})
}

async fn fetch_to(client: &Client, server: &ServerName, file: &WalFile, dir: &Path) -> Vec<u8> {
	let dest = dir.join(file.to_string());
	match fetch(client, server, file, &dest).await {
		Ok(FetchOutcome::Fetched { .. }) => fs::read(&dest).expect("read the fetched file"),
		other => panic!("{server}: fetching {file}: {other:?}"),
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the archives tests/barman_interop/run.sh makes"]
async fn barman_cloud_archives_read_back() {
	let client = client();
	let size = SegmentSize::new(env("BARMAN_INTEROP_SEGMENT_SIZE").parse().unwrap())
		.expect("segment size");
	let copies = copies();
	let second = Timeline::new(2).unwrap();

	let names: BTreeSet<String> = copies.iter().map(|(file, _)| file.to_string()).collect();
	let partial_only: Vec<SegmentName> = copies
		.iter()
		.filter_map(|(file, _)| match file {
			WalFile::Partial(segment) if !names.contains(&segment.to_string()) => Some(*segment),
			_ => None,
		})
		.collect();
	let first = segments(&copies)
		.filter(|segment| segment.timeline == Timeline::FIRST)
		.min()
		.expect("a segment on timeline 1");
	let newest = segments(&copies).max().unwrap();
	assert_eq!(
		newest.timeline, second,
		"the newest segment is on timeline 2"
	);
	assert!(
		copies.iter().any(|(file, _)| matches!(
			file,
			WalFile::TimelineHistory(timeline) if *timeline == second
		)),
		"timeline 2's history file was archived"
	);
	assert!(
		copies
			.iter()
			.any(|(file, _)| matches!(file, WalFile::BackupHistory { .. })),
		"a backup history file was archived"
	);
	let [switched] = partial_only[..] else {
		panic!("expected one partial segment, the end of timeline 1: {partial_only:?}");
	};
	assert_eq!(switched.timeline, Timeline::FIRST);

	for (server, compression) in servers() {
		let listing: Vec<ArchivedObject> = list(&client, &server).await.expect("list");
		let mut listed = BTreeSet::new();
		for object in &listing {
			let Classified::Wal {
				file,
				compression: found,
			} = object.classified
			else {
				panic!("{server}: {} classifies as foreign", object.key);
			};
			assert_eq!(found, compression, "{server}: {}", object.key);
			listed.insert(file.to_string());
		}
		assert_eq!(listed, names, "{server}: listing against the local copies");

		assert_eq!(
			latest_timeline(listing.iter().map(|object| &object.classified)),
			Some(second),
			"{server}: latest timeline"
		);

		let dir = TempDir::new().unwrap();
		let history = fetch_to(
			&client,
			&server,
			&WalFile::TimelineHistory(second),
			dir.path(),
		)
		.await;
		let history = TimelineHistory::parse(second, std::str::from_utf8(&history).unwrap())
			.unwrap_or_else(|err| panic!("{server}: {err}"));
		let [switch] = history.switch_points() else {
			panic!("{server}: expected one switch point: {history:?}");
		};
		assert_eq!(switch.timeline, Timeline::FIRST);
		assert_eq!(
			size.segment_at(Timeline::FIRST, switch.position),
			switched,
			"{server}: the switch point lies in timeline 1's partial segment"
		);

		let start = Start {
			timeline: Timeline::FIRST,
			position: WalPosition(size.segment_number(first).unwrap() * size.bytes()),
		};
		let reach = reachability(&listing, start, second, Some(&history), size)
			.unwrap_or_else(|err| panic!("{server}: {err}"));
		assert!(reach.gaps.is_empty(), "{server}: gaps {:?}", reach.gaps);
		assert_eq!(
			reach.last.map(|reached| reached.segment),
			Some(newest),
			"{server}: last reachable segment"
		);

		for (file, path) in &copies {
			let fetched = fetch_to(&client, &server, file, dir.path()).await;
			assert!(
				fetched == fs::read(path).unwrap(),
				"{server}: {file} differs from the local copy"
			);
		}

		let dest = dir.path().join(switched.to_string());
		let outcome = fetch(&client, &server, &WalFile::Segment(switched), &dest)
			.await
			.expect("fetch");
		assert_eq!(
			outcome,
			FetchOutcome::NotFound,
			"{server}: {switched} is held only as a partial segment"
		);
	}
}
