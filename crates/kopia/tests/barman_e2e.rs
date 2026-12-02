//! End-to-end tests: archive, fetch and list a barman-layout WAL archive in a
//! real S3-compatible store (RustFS in CI).
//!
//! Gated behind the `barman` feature and `#[ignore]`, and the tests that need
//! the store skip cleanly unless the environment names one, so a bare
//! `cargo test` is unaffected. Run in CI with:
//!
//! ```text
//! cargo test -p bestool-kopia --features barman --test barman_e2e -- --ignored
//! ```
//!
//! Required env: `KOPIA_PROXY_TEST_ENDPOINT` (e.g. `http://127.0.0.1:9000`),
//! `KOPIA_PROXY_TEST_BUCKET`, `KOPIA_PROXY_TEST_ACCESS_KEY`,
//! `KOPIA_PROXY_TEST_SECRET_KEY`. Optional: `KOPIA_PROXY_TEST_REGION`
//! (default `us-east-1`).
//!
//! Each test works under its own key prefix, so tests run in parallel and
//! repeated runs against one bucket do not collide.
#![cfg(feature = "barman")]

use std::{
	future::Future,
	io::{Read as _, Write as _},
	path::PathBuf,
	pin::Pin,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use bestool_kopia::{
	barman::{
		ArchiveError, ArchiveOutcome, Classified, Client, Compression, Corruption, Destination,
		Error, FetchError, FetchOutcome, Gap, PutOutcome, SegmentSize, ServerName, Start, Timeline,
		TimelineHistory, UnsupportedCompression, Upload, WalFile, WalPosition, archive, fetch, key,
		list, reachability, servers, zstd_encoder,
	},
	proxy::{BoxError, CredentialProvider, Credentials, StaticCredentialProvider, sigv4},
};
use bytes::Bytes;
use flate2::write::GzEncoder;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use hyper_util::{client::legacy::Client as HttpClient, rt::TokioExecutor};
use jiff::Timestamp;
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

fn env(key: &str) -> Option<String> {
	std::env::var(key).ok().filter(|s| !s.is_empty())
}

#[derive(Clone)]
struct Store {
	endpoint: String,
	bucket: String,
	region: String,
	access_key: String,
	secret_key: String,
}

impl Store {
	fn from_env() -> Option<Self> {
		let (Some(endpoint), Some(bucket), Some(access_key), Some(secret_key)) = (
			env("KOPIA_PROXY_TEST_ENDPOINT"),
			env("KOPIA_PROXY_TEST_BUCKET"),
			env("KOPIA_PROXY_TEST_ACCESS_KEY"),
			env("KOPIA_PROXY_TEST_SECRET_KEY"),
		) else {
			eprintln!("skipping: KOPIA_PROXY_TEST_* env not set");
			return None;
		};
		Some(Self {
			endpoint: endpoint.trim_end_matches('/').to_string(),
			bucket,
			region: env("KOPIA_PROXY_TEST_REGION").unwrap_or_else(|| "us-east-1".into()),
			access_key,
			secret_key,
		})
	}

	fn host(&self) -> &str {
		self.endpoint
			.split_once("://")
			.expect("endpoint needs a scheme")
			.1
	}

	fn destination(&self, prefix: &str) -> Destination {
		Destination {
			bucket: self.bucket.clone(),
			prefix: prefix.into(),
			region: self.region.clone(),
			endpoint: self.endpoint.clone(),
			host: self.host().into(),
		}
	}

	fn credentials(&self) -> Credentials {
		Credentials {
			access_key: self.access_key.clone(),
			secret_key: self.secret_key.clone(),
			session_token: None,
		}
	}

	fn client(&self, prefix: &str) -> Client {
		Client::new(
			self.destination(prefix),
			Arc::new(StaticCredentialProvider(self.credentials())),
		)
		.expect("client")
	}

	/// Write an object with no user metadata, as barman-cloud does, which
	/// [`Client::put_if_absent`] never does.
	async fn put_raw(&self, key: &str, body: Vec<u8>) {
		let amz_date = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
		let date_stamp = &amz_date[..8];
		let payload_hash = sigv4::sha256_hex(&body);
		let path = sigv4::canonical_uri(&format!("/{}/{key}", self.bucket));
		let headers = [
			("host", self.host().to_string()),
			("x-amz-content-sha256", payload_hash.clone()),
			("x-amz-date", amz_date.clone()),
		]
		.map(|(name, value)| (name.to_string(), value));
		let (canonical_headers, signed_headers) = sigv4::canonical_headers(&headers);
		let scope = sigv4::scope(date_stamp, &self.region, "s3");
		let canonical_request = sigv4::canonical_request(
			"PUT",
			&path,
			"",
			&canonical_headers,
			&signed_headers,
			&payload_hash,
		);
		let signature = sigv4::signature(
			&sigv4::signing_key(&self.secret_key, date_stamp, &self.region, "s3"),
			&sigv4::string_to_sign(&amz_date, &scope, &canonical_request),
		);

		let mut request = Request::put(format!("{}{path}", self.endpoint)).header(
			"authorization",
			format!(
				"AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
				self.access_key
			),
		);
		for (name, value) in headers {
			request = request.header(name, value);
		}
		let request = request.body(Full::new(Bytes::from(body))).unwrap();

		let connector = hyper_rustls::HttpsConnectorBuilder::new()
			.with_provider_and_webpki_roots(rustls::crypto::aws_lc_rs::default_provider())
			.unwrap()
			.https_or_http()
			.enable_http1()
			.build();
		let response = HttpClient::builder(TokioExecutor::new())
			.build::<_, Full<Bytes>>(connector)
			.request(request)
			.await
			.expect("raw put");
		let status = response.status();
		let body = response.into_body().collect().await.unwrap().to_bytes();
		assert!(
			status.is_success(),
			"raw put of {key}: {status} {}",
			String::from_utf8_lossy(&body)
		);
	}
}

/// A key prefix no other test or run uses.
fn unique_prefix(label: &str) -> String {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_nanos();
	format!("barman-e2e/{label}-{}-{nanos}", std::process::id())
}

/// One server's archive under a unique prefix, with a local working directory.
struct Fixture {
	store: Store,
	client: Client,
	server: ServerName,
	work: TempDir,
	files: AtomicUsize,
}

/// Where a fetch was asked to write, alone in its own directory.
struct Fetched {
	outcome: FetchOutcome,
	dir: PathBuf,
	dest: PathBuf,
}

impl Fetched {
	fn content(&self) -> Vec<u8> {
		std::fs::read(&self.dest).expect("fetched file")
	}

	fn assert_nothing_left(&self) {
		let left: Vec<_> = std::fs::read_dir(&self.dir)
			.unwrap()
			.map(|entry| entry.unwrap().file_name())
			.collect();
		assert!(left.is_empty(), "{:?} left {left:?}", self.outcome);
	}
}

impl Fixture {
	fn new(label: &str) -> Option<Self> {
		let store = Store::from_env()?;
		let client = store.client(&unique_prefix(label));
		Some(Self {
			store,
			client,
			server: ServerName::new("pg").unwrap(),
			work: tempfile::tempdir().unwrap(),
			files: AtomicUsize::new(0),
		})
	}

	fn key(&self, name: &str, compression: Compression) -> String {
		key(
			&self.client.destination().server_root(&self.server),
			&wal(name),
			compression,
		)
	}

	/// Write `content` to a local file called `name`, in a directory of its
	/// own so the same name can hold different content.
	fn file(&self, name: &str, content: &[u8]) -> PathBuf {
		let dir = self
			.work
			.path()
			.join(self.files.fetch_add(1, Ordering::Relaxed).to_string());
		std::fs::create_dir(&dir).unwrap();
		let path = dir.join(name);
		std::fs::write(&path, content).unwrap();
		path
	}

	async fn archive(&self, name: &str, content: &[u8]) -> ArchiveOutcome {
		archive(&self.client, &self.server, &self.file(name, content))
			.await
			.expect("archive")
	}

	async fn fetch(&self, name: &str) -> Fetched {
		let dir = self
			.work
			.path()
			.join(self.files.fetch_add(1, Ordering::Relaxed).to_string());
		std::fs::create_dir(&dir).unwrap();
		let dest = dir.join(name);
		let outcome = fetch(&self.client, &self.server, &wal(name), &dest)
			.await
			.expect("fetch");
		Fetched { outcome, dir, dest }
	}

	/// Write `body` with `uncompressed` recorded as its checksum.
	async fn put_with_checksum(&self, key: &str, body: Vec<u8>, uncompressed: &[u8]) {
		let upload = Upload {
			length: body.len() as u64,
			sha256: Sha256::digest(&body).into(),
			uncompressed_sha256: Sha256::digest(uncompressed).into(),
		};
		assert_eq!(
			self.client
				.put_if_absent(key, &upload, Full::new(Bytes::from(body)))
				.await
				.expect("put"),
			PutOutcome::Created
		);
	}
}

fn wal(name: &str) -> WalFile {
	name.parse().expect("WAL file name")
}

fn sha256(content: &[u8]) -> String {
	hex::encode(Sha256::digest(content))
}

fn zstd(content: &[u8]) -> Vec<u8> {
	let mut compressed = Vec::new();
	zstd_encoder(content)
		.unwrap()
		.read_to_end(&mut compressed)
		.unwrap();
	compressed
}

fn gzip(content: &[u8]) -> Vec<u8> {
	let mut encoder = GzEncoder::new(Vec::new(), flate2::Compression::default());
	encoder.write_all(content).unwrap();
	encoder.finish().unwrap()
}

/// xorshift64: deterministic, incompressible bytes.
fn pseudo_random(len: usize, mut state: u64) -> Vec<u8> {
	let mut out = Vec::with_capacity(len);
	while out.len() < len {
		state ^= state << 13;
		state ^= state >> 7;
		state ^= state << 17;
		out.extend_from_slice(&state.to_le_bytes());
	}
	out.truncate(len);
	out
}

/// A full 16 MiB segment's worth of mixed content: zeroed pages, repetitive
/// records and incompressible runs, like a real segment.
fn segment_content() -> Vec<u8> {
	const SIZE: usize = 16 << 20;
	const BLOCK: usize = 64 << 10;
	let mut content = Vec::with_capacity(SIZE);
	let mut block = 0u64;
	while content.len() < SIZE {
		match block % 3 {
			0 => content.resize(content.len() + BLOCK, 0),
			1 => content.extend(
				format!("INSERT INTO visits VALUES ({block}, 'patient', now());\n")
					.bytes()
					.cycle()
					.take(BLOCK),
			),
			_ => content.extend(pseudo_random(BLOCK, block + 1)),
		}
		block += 1;
	}
	content
}

const SEG_1: &str = "000000010000000000000001";
const SEG_2: &str = "000000010000000000000002";
const SEG_3: &str = "000000010000000000000003";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn archive_then_fetch_round_trips() {
	let Some(fx) = Fixture::new("round-trip") else {
		return;
	};
	let content = segment_content();

	assert_eq!(fx.archive(SEG_1, &content).await, ArchiveOutcome::Archived);

	let key = fx.key(SEG_1, Compression::Zstd);
	let meta = fx.client.head(&key).await.unwrap().expect("stored at .zst");
	assert_eq!(meta.uncompressed_sha256, Some(sha256(&content)));
	assert_eq!(meta.size, zstd(&content).len() as u64);
	let listed: Vec<_> = list(&fx.client, &fx.server)
		.await
		.unwrap()
		.into_iter()
		.map(|object| object.key)
		.collect();
	assert_eq!(listed, std::slice::from_ref(&key));

	let fetched = fx.fetch(SEG_1).await;
	assert_eq!(fetched.outcome, FetchOutcome::Fetched { key });
	assert!(fetched.content() == content, "fetched content differs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn rearchive_is_already_archived_and_differing_content_conflicts() {
	let Some(fx) = Fixture::new("rearchive") else {
		return;
	};
	let original = pseudo_random(100_000, 1);
	let other = pseudo_random(100_000, 2);
	let key = fx.key(SEG_1, Compression::Zstd);

	assert_eq!(fx.archive(SEG_1, &original).await, ArchiveOutcome::Archived);
	let before = fx.client.head(&key).await.unwrap().unwrap();

	assert_eq!(
		fx.archive(SEG_1, &original).await,
		ArchiveOutcome::AlreadyArchived
	);
	assert_eq!(
		fx.archive(SEG_1, &other).await,
		ArchiveOutcome::Conflict {
			key: key.clone(),
			ours: sha256(&other),
			theirs: Some(sha256(&original)),
		}
	);

	assert_eq!(fx.client.head(&key).await.unwrap().unwrap(), before);
	let fetched = fx.fetch(SEG_1).await;
	assert_eq!(fetched.outcome, FetchOutcome::Fetched { key });
	assert_eq!(fetched.content(), original);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn object_without_metadata_is_compared_by_content() {
	let Some(fx) = Fixture::new("no-metadata") else {
		return;
	};
	let same = pseudo_random(50_000, 3);
	let theirs = pseudo_random(50_000, 4);

	fx.store
		.put_raw(&fx.key(SEG_1, Compression::Zstd), zstd(&same))
		.await;
	assert_eq!(
		fx.client
			.head(&fx.key(SEG_1, Compression::Zstd))
			.await
			.unwrap()
			.unwrap()
			.uncompressed_sha256,
		None
	);
	assert_eq!(
		fx.archive(SEG_1, &same).await,
		ArchiveOutcome::AlreadyArchived
	);

	fx.store
		.put_raw(&fx.key(SEG_2, Compression::Zstd), zstd(&theirs))
		.await;
	assert_eq!(
		fx.archive(SEG_2, &same).await,
		ArchiveOutcome::Conflict {
			key: fx.key(SEG_2, Compression::Zstd),
			ours: sha256(&same),
			theirs: Some(sha256(&theirs)),
		}
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn fetches_gzip_and_uncompressed_objects() {
	let Some(fx) = Fixture::new("gzip-plain") else {
		return;
	};
	let content = segment_content();

	fx.store
		.put_raw(&fx.key(SEG_1, Compression::Gzip), gzip(&content))
		.await;
	fx.store
		.put_raw(&fx.key(SEG_2, Compression::None), content.clone())
		.await;

	for (name, compression) in [(SEG_1, Compression::Gzip), (SEG_2, Compression::None)] {
		let fetched = fx.fetch(name).await;
		assert_eq!(
			fetched.outcome,
			FetchOutcome::Fetched {
				key: fx.key(name, compression)
			}
		);
		assert!(fetched.content() == content, "{name} content differs");
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn missing_and_partial_only_segments_are_not_found() {
	let Some(fx) = Fixture::new("not-found") else {
		return;
	};

	let missing = fx.fetch(SEG_1).await;
	assert_eq!(missing.outcome, FetchOutcome::NotFound);
	missing.assert_nothing_left();

	let partial = format!("{SEG_3}.partial");
	assert_eq!(
		fx.archive(&partial, b"unfinished").await,
		ArchiveOutcome::Archived
	);
	let segment = fx.fetch(SEG_3).await;
	assert_eq!(segment.outcome, FetchOutcome::NotFound);
	segment.assert_nothing_left();

	let fetched = fx.fetch(&partial).await;
	assert_eq!(
		fetched.outcome,
		FetchOutcome::Fetched {
			key: fx.key(&partial, Compression::Zstd)
		}
	);
	assert_eq!(fetched.content(), b"unfinished");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn duplicates_across_suffixes_agree_or_are_ambiguous() {
	let Some(fx) = Fixture::new("duplicates") else {
		return;
	};
	let content = pseudo_random(200_000, 5);
	let differing = pseudo_random(200_000, 6);

	assert_eq!(fx.archive(SEG_1, &content).await, ArchiveOutcome::Archived);
	fx.store
		.put_raw(&fx.key(SEG_1, Compression::Gzip), gzip(&content))
		.await;
	let agreed = fx.fetch(SEG_1).await;
	assert_eq!(
		agreed.outcome,
		FetchOutcome::Fetched {
			key: fx.key(SEG_1, Compression::Zstd)
		}
	);
	assert_eq!(agreed.content(), content);

	assert_eq!(fx.archive(SEG_2, &content).await, ArchiveOutcome::Archived);
	fx.store
		.put_raw(&fx.key(SEG_2, Compression::None), differing)
		.await;
	let ambiguous = fx.fetch(SEG_2).await;
	let FetchOutcome::Ambiguous(mut keys) = ambiguous.outcome.clone() else {
		panic!("expected ambiguous, got {:?}", ambiguous.outcome);
	};
	keys.sort();
	let mut expected = vec![
		fx.key(SEG_2, Compression::Zstd),
		fx.key(SEG_2, Compression::None),
	];
	expected.sort();
	assert_eq!(keys, expected);
	ambiguous.assert_nothing_left();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn tampered_checksum_is_corrupt() {
	let Some(fx) = Fixture::new("tampered") else {
		return;
	};
	let content = pseudo_random(300_000, 7);
	let claimed = pseudo_random(300_000, 8);
	let key = fx.key(SEG_1, Compression::Zstd);

	fx.put_with_checksum(&key, zstd(&content), &claimed).await;

	let fetched = fx.fetch(SEG_1).await;
	assert_eq!(
		fetched.outcome,
		FetchOutcome::Corrupt {
			key,
			cause: Corruption::ChecksumMismatch {
				expected: sha256(&claimed),
				actual: sha256(&content),
			},
		}
	);
	fetched.assert_nothing_left();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn unsupported_compression_is_reported() {
	let Some(fx) = Fixture::new("unsupported") else {
		return;
	};
	let key = fx.key(SEG_1, Compression::Unsupported(UnsupportedCompression::Lz4));
	fx.store
		.put_raw(&key, b"\x04\x22\x4d\x18lz4".to_vec())
		.await;

	let fetched = fx.fetch(SEG_1).await;
	assert_eq!(
		fetched.outcome,
		FetchOutcome::Unsupported {
			key,
			compression: UnsupportedCompression::Lz4,
		}
	);
	fetched.assert_nothing_left();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn timeline_history_round_trips() {
	let Some(fx) = Fixture::new("history") else {
		return;
	};
	let name = "00000002.history";
	let content = b"1\t0/3000000\tno recovery target specified\n";

	assert_eq!(fx.archive(name, content).await, ArchiveOutcome::Archived);
	let key = fx.key(name, Compression::Zstd);
	assert_eq!(
		key,
		format!(
			"{}wals/00000002.history.zst",
			fx.client.destination().server_root(&fx.server)
		)
	);

	let fetched = fx.fetch(name).await;
	assert_eq!(fetched.outcome, FetchOutcome::Fetched { key });
	assert_eq!(fetched.content(), content);
	let history = TimelineHistory::parse(
		Timeline::new(2).unwrap(),
		std::str::from_utf8(&fetched.content()).unwrap(),
	)
	.unwrap();
	assert_eq!(history.switch_points().len(), 1);
	assert_eq!(history.switch_points()[0].timeline, Timeline::FIRST);
	assert_eq!(
		history.switch_points()[0].position,
		WalPosition(0x0300_0000)
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn lists_a_server_classified_with_size_and_upload_time() {
	let Some(fx) = Fixture::new("list") else {
		return;
	};
	let started = Timestamp::now() - Duration::from_secs(300);
	let root = fx.client.destination().server_root(&fx.server);

	let segment = pseudo_random(10_000, 9);
	let partial = format!("{SEG_2}.partial");
	let backup = format!("{SEG_2}.00000028.backup");
	let history = "00000002.history";
	let mut expected = Vec::new();
	for (name, content) in [
		(SEG_1, &segment[..]),
		(&partial, b"partial"),
		(&backup, b"START WAL LOCATION: 0/2000028\n"),
		(history, b"1\t0/3000000\tpromoted\n"),
	] {
		assert_eq!(fx.archive(name, content).await, ArchiveOutcome::Archived);
		expected.push((
			fx.key(name, Compression::Zstd),
			Classified::Wal {
				file: wal(name),
				compression: Compression::Zstd,
			},
			zstd(content).len() as u64,
		));
	}

	let gz = gzip(&segment);
	expected.push((
		fx.key(SEG_3, Compression::Gzip),
		Classified::Wal {
			file: wal(SEG_3),
			compression: Compression::Gzip,
		},
		gz.len() as u64,
	));
	fx.store
		.put_raw(&fx.key(SEG_3, Compression::Gzip), gz)
		.await;
	for foreign in [
		format!("{root}wals/notes.txt"),
		format!("{root}base/backup.info"),
	] {
		fx.store.put_raw(&foreign, b"foreign".to_vec()).await;
		expected.push((foreign, Classified::Foreign, 7));
	}

	let finished = Timestamp::now() + Duration::from_secs(300);
	let mut listed: Vec<_> = list(&fx.client, &fx.server)
		.await
		.unwrap()
		.into_iter()
		.map(|object| {
			assert!(
				started <= object.uploaded && object.uploaded <= finished,
				"{} uploaded {}",
				object.key,
				object.uploaded
			);
			(object.key, object.classified, object.size)
		})
		.collect();
	listed.sort_by(|a, b| a.0.cmp(&b.0));
	expected.sort_by(|a, b| a.0.cmp(&b.0));
	assert_eq!(listed, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn lists_the_servers_under_a_destination() {
	let Some(store) = Store::from_env() else {
		return;
	};
	let prefix = unique_prefix("servers");
	let client = store.client(&prefix);
	let work = tempfile::tempdir().unwrap();
	let path = work.path().join(SEG_1);
	std::fs::write(&path, b"segment").unwrap();

	let names = ["alpha", "beta", "gamma"];
	for name in names {
		let server = ServerName::new(name).unwrap();
		assert_eq!(
			archive(&client, &server, &path).await.unwrap(),
			ArchiveOutcome::Archived
		);
	}
	store
		.put_raw(&format!("{prefix}/README"), b"not a server".to_vec())
		.await;

	let mut found: Vec<_> = servers(&client)
		.await
		.unwrap()
		.into_iter()
		.map(|server| server.as_str().to_string())
		.collect();
	found.sort();
	assert_eq!(found, names);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn rejected_credentials_are_a_store_failure() {
	let Some(fx) = Fixture::new("wrong-secret") else {
		return;
	};
	let wrong = Client::new(
		fx.client.destination().clone(),
		Arc::new(StaticCredentialProvider(Credentials {
			secret_key: format!("{}-wrong", fx.store.secret_key),
			..fx.store.credentials()
		})),
	)
	.unwrap();

	let refused = |err: &Error| {
		assert!(
			matches!(
				err,
				Error::Store { status, code: Some(_), .. }
					if *status == StatusCode::FORBIDDEN
			),
			"expected a 403 with an error code, got {err:?}"
		);
	};

	let dest = fx.work.path().join(SEG_1);
	match fetch(&wrong, &fx.server, &wal(SEG_1), &dest).await {
		Err(FetchError::Request { source }) => refused(&source),
		other => panic!("expected a store failure, got {other:?}"),
	}
	assert!(!dest.exists());

	match archive(&wrong, &fx.server, &fx.file(SEG_1, b"segment")).await {
		Err(ArchiveError::Request { source }) => refused(&source),
		other => panic!("expected a store failure, got {other:?}"),
	}
	refused(&list(&wrong, &fx.server).await.unwrap_err());
	let head = wrong
		.head(&fx.key(SEG_1, Compression::Zstd))
		.await
		.unwrap_err();
	assert!(
		matches!(head, Error::Store { status, .. } if status == StatusCode::FORBIDDEN),
		"a HEAD response has no body to carry a code, but is still refused: {head:?}"
	);
	assert_eq!(list(&fx.client, &fx.server).await.unwrap(), []);
}

struct FailingProvider;

impl CredentialProvider for FailingProvider {
	fn credentials(
		&self,
	) -> Pin<Box<dyn Future<Output = Result<Credentials, BoxError>> + Send + '_>> {
		Box::pin(async { Err("credential source unavailable".into()) })
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn failing_credential_provider_is_a_credentials_failure() {
	let Some(fx) = Fixture::new("no-credentials") else {
		return;
	};
	let client = Client::new(fx.client.destination().clone(), Arc::new(FailingProvider)).unwrap();

	let dest = fx.work.path().join(SEG_1);
	assert!(matches!(
		fetch(&client, &fx.server, &wal(SEG_1), &dest).await,
		Err(FetchError::Request {
			source: Error::Credentials { .. }
		})
	));
	assert!(matches!(
		archive(&client, &fx.server, &fx.file(SEG_1, b"segment")).await,
		Err(ArchiveError::Request {
			source: Error::Credentials { .. }
		})
	));
	assert!(matches!(
		servers(&client).await,
		Err(Error::Credentials { .. })
	));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn unreachable_endpoint_is_a_transport_failure() {
	let Some(fx) = Fixture::new("unreachable") else {
		return;
	};
	let port = std::net::TcpListener::bind("127.0.0.1:0")
		.unwrap()
		.local_addr()
		.unwrap()
		.port();
	let client = Client::new(
		Destination {
			endpoint: format!("http://127.0.0.1:{port}"),
			host: format!("127.0.0.1:{port}"),
			..fx.client.destination().clone()
		},
		Arc::new(StaticCredentialProvider(fx.store.credentials())),
	)
	.unwrap();

	let dest = fx.work.path().join(SEG_1);
	assert!(matches!(
		fetch(&client, &fx.server, &wal(SEG_1), &dest).await,
		Err(FetchError::Request {
			source: Error::Transport { .. }
		})
	));
	assert!(matches!(
		archive(&client, &fx.server, &fx.file(SEG_1, b"segment")).await,
		Err(ArchiveError::Request {
			source: Error::Transport { .. }
		})
	));
	assert!(matches!(
		list(&client, &fx.server).await,
		Err(Error::Transport { .. })
	));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn reachability_over_a_real_listing() {
	let Some(fx) = Fixture::new("reach") else {
		return;
	};
	for seg in [1, 2, 3, 5, 6] {
		let name = format!("0000000100000000000000{seg:02X}");
		assert_eq!(
			fx.archive(&name, name.as_bytes()).await,
			ArchiveOutcome::Archived
		);
	}

	let listing = list(&fx.client, &fx.server).await.unwrap();
	let report = reachability(
		&listing,
		Start {
			timeline: Timeline::FIRST,
			position: WalPosition(0x0100_0028),
		},
		Timeline::FIRST,
		None,
		SegmentSize::DEFAULT,
	)
	.unwrap();

	let segment = |name: &str| wal(name).segment().unwrap();
	let last = report.last.expect("reaches the third segment");
	assert_eq!(last.segment, segment(SEG_3));
	let uploaded = listing
		.iter()
		.find(|object| object.key == fx.key(SEG_3, Compression::Zstd))
		.unwrap()
		.uploaded;
	assert_eq!(last.uploaded, uploaded);
	assert_eq!(
		report.gaps,
		[Gap {
			timeline: Timeline::FIRST,
			first: segment("000000010000000000000004"),
			last: segment("000000010000000000000004"),
			count: 1,
		}]
	);
}
