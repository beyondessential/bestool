#![expect(
	deprecated,
	reason = "x25519 recipients stay the barman key format until a post-quantum format is adopted"
)]
//! End-to-end tests: archive, fetch and list an encrypted WAL archive in a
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
	io::Write as _,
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
		ArchiveError, ArchiveOutcome, Checksums, Classified, Client, Corruption, Destination,
		Error, FetchError, FetchOutcome, Gap, Identities, Identity, Recipients, SegmentSize,
		ServerName, Start, Timeline, TimelineHistory, WalFile, WalPosition, archive, fetch, key,
		list, reachability, servers,
	},
	proxy::{BoxError, CredentialProvider, Credentials, StaticCredentialProvider, sigv4},
};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use hyper_util::{client::legacy::Client as HttpClient, rt::TokioExecutor};
use jiff::Timestamp;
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

	/// Write `body` at `key` as it is, with `meta` as its user metadata, in a
	/// single PUT the library never makes.
	async fn put_raw(&self, key: &str, body: Vec<u8>, meta: &[(String, String)]) {
		let amz_date = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
		let date_stamp = &amz_date[..8];
		let payload_hash = sigv4::sha256_hex(&body);
		let path = sigv4::canonical_uri(&format!("/{}/{key}", self.bucket));
		let mut headers: Vec<(String, String)> = [
			("host", self.host().to_string()),
			("x-amz-content-sha256", payload_hash.clone()),
			("x-amz-date", amz_date.clone()),
		]
		.map(|(name, value)| (name.to_string(), value))
		.into();
		headers.extend(
			meta.iter()
				.map(|(name, value)| (format!("x-amz-meta-{name}"), value.clone())),
		);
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

/// One server's archive under a unique prefix, with a local working directory
/// and two identities to encrypt to.
struct Fixture {
	store: Store,
	client: Client,
	server: ServerName,
	work: TempDir,
	files: AtomicUsize,
	a: Identity,
	b: Identity,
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

fn generate() -> Identity {
	Identity::from(age::x25519::Identity::generate())
}

fn to(identities: &[&Identity]) -> Recipients {
	Recipients::new(
		identities
			.iter()
			.map(|identity| identity.recipient().clone()),
	)
	.unwrap()
}

fn with(identities: &[&Identity]) -> Identities {
	Identities::new(identities.iter().map(|identity| (*identity).clone())).unwrap()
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
			a: generate(),
			b: generate(),
		})
	}

	fn key(&self, name: &str) -> String {
		key(
			&self.client.destination().server_root(&self.server),
			&wal(name),
		)
	}

	fn dir(&self) -> PathBuf {
		let dir = self
			.work
			.path()
			.join(self.files.fetch_add(1, Ordering::Relaxed).to_string());
		std::fs::create_dir(&dir).unwrap();
		dir
	}

	/// Write `content` to a local file called `name`, in a directory of its
	/// own so the same name can hold different content.
	fn file(&self, name: &str, content: &[u8]) -> PathBuf {
		let path = self.dir().join(name);
		std::fs::write(&path, content).unwrap();
		path
	}

	async fn archive(&self, name: &str, content: &[u8], recipients: &Recipients) -> ArchiveOutcome {
		archive(
			&self.client,
			&self.server,
			&self.file(name, content),
			recipients,
		)
		.await
		.expect("archive")
	}

	async fn fetch(&self, name: &str, identities: &Identities) -> Fetched {
		self.fetch_within(name, identities, None).await
	}

	async fn fetch_within(
		&self,
		name: &str,
		identities: &Identities,
		limit: Option<u64>,
	) -> Fetched {
		let dir = self.dir();
		let dest = dir.join(name);
		let outcome = fetch(
			&self.client,
			&self.server,
			&wal(name),
			identities,
			&dest,
			limit,
		)
		.await
		.expect("fetch");
		Fetched { outcome, dir, dest }
	}

	async fn checksums(&self, name: &str) -> Checksums {
		self.client
			.head(&self.key(name))
			.await
			.unwrap()
			.expect("an object")
			.checksums
	}

	async fn raw(&self, name: &str) -> Vec<u8> {
		self.client
			.get(&self.key(name))
			.await
			.unwrap()
			.expect("an object")
			.body
			.collect()
			.await
			.unwrap()
			.to_bytes()
			.to_vec()
	}

	/// Store `body` as the object for `name`, with `checksums` as its
	/// metadata, bypassing the library's writer.
	async fn put_raw(&self, name: &str, body: Vec<u8>, checksums: &Checksums) {
		let meta: Vec<_> = checksums
			.iter()
			.map(|(id, checksum)| (format!("checksum-{id}"), checksum.clone()))
			.collect();
		self.store.put_raw(&self.key(name), body, &meta).await;
	}
}

fn wal(name: &str) -> WalFile {
	name.parse().expect("WAL file name")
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

/// `plaintext` encrypted to `identity` with age, as is, uncompressed.
fn age_encrypted(identity: &Identity, plaintext: &[u8]) -> Vec<u8> {
	let recipient: age::x25519::Recipient = identity.recipient().to_string().parse().unwrap();
	let mut writer = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
		.unwrap()
		.wrap_output(Vec::new())
		.unwrap();
	writer.write_all(plaintext).unwrap();
	writer.finish().unwrap()
}

const SEG_1: &str = "000000010000000000000001";
const SEG_2: &str = "000000010000000000000002";
const SEG_3: &str = "000000010000000000000003";
const SEG_4: &str = "000000010000000000000004";
const SEG_5: &str = "000000010000000000000005";
const SEG_6: &str = "000000010000000000000006";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn archive_then_fetch_round_trips_to_one_recipient() {
	let Some(fx) = Fixture::new("round-trip") else {
		return;
	};
	let content = segment_content();

	assert_eq!(
		fx.archive(SEG_1, &content, &to(&[&fx.a])).await,
		ArchiveOutcome::Archived
	);

	let key = fx.key(SEG_1);
	assert!(key.ends_with(".zst.age"), "{key}");
	let checksums = fx.checksums(SEG_1).await;
	assert_eq!(
		checksums.keys().copied().collect::<Vec<_>>(),
		[fx.a.recipient().key_id()]
	);
	let listed: Vec<_> = list(&fx.client, &fx.server)
		.await
		.unwrap()
		.into_iter()
		.map(|object| object.key)
		.collect();
	assert_eq!(listed, std::slice::from_ref(&key));

	let raw = fx.raw(SEG_1).await;
	assert!(raw.starts_with(b"age-encryption.org/v1\n"));
	let probe = &content[content.len() / 2..content.len() / 2 + 64];
	assert!(
		!raw.windows(probe.len()).any(|window| window == probe),
		"plaintext appears in the stored object"
	);

	let fetched = fx.fetch(SEG_1, &with(&[&fx.a])).await;
	assert_eq!(fetched.outcome, FetchOutcome::Fetched { key });
	assert!(fetched.content() == content, "fetched content differs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn two_recipients_each_open_it_in_several_parts() {
	let Some(fx) = Fixture::new("two-recipients") else {
		return;
	};
	// Incompressible and larger than two parts, so it uploads in three.
	let content = pseudo_random(20 << 20, 11);

	assert_eq!(
		fx.archive(SEG_1, &content, &to(&[&fx.a, &fx.b])).await,
		ArchiveOutcome::Archived
	);
	let checksums = fx.checksums(SEG_1).await;
	let mut ids = vec![fx.a.recipient().key_id(), fx.b.recipient().key_id()];
	ids.sort();
	assert_eq!(checksums.keys().copied().collect::<Vec<_>>(), ids);

	for identity in [&fx.a, &fx.b] {
		let fetched = fx.fetch(SEG_1, &with(&[identity])).await;
		assert_eq!(
			fetched.outcome,
			FetchOutcome::Fetched { key: fx.key(SEG_1) }
		);
		assert!(fetched.content() == content, "fetched content differs");
	}

	let stranger = generate();
	let fetched = fx.fetch(SEG_1, &with(&[&stranger, &fx.b])).await;
	assert_eq!(
		fetched.outcome,
		FetchOutcome::Fetched { key: fx.key(SEG_1) }
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn rearchive_compares_under_the_recipients_held() {
	let Some(fx) = Fixture::new("rearchive") else {
		return;
	};
	let original = pseudo_random(100_000, 1);
	let other = pseudo_random(100_000, 2);
	let (a, b) = (&fx.a, &fx.b);

	// Same recipients, and an overlapping set either way round.
	assert_eq!(
		fx.archive(SEG_1, &original, &to(&[a])).await,
		ArchiveOutcome::Archived
	);
	let before = fx.client.head(&fx.key(SEG_1)).await.unwrap().unwrap();
	for recipients in [to(&[a]), to(&[a, b])] {
		assert_eq!(
			fx.archive(SEG_1, &original, &recipients).await,
			ArchiveOutcome::AlreadyArchived
		);
	}
	assert_eq!(
		fx.archive(SEG_2, &original, &to(&[a, b])).await,
		ArchiveOutcome::Archived
	);
	assert_eq!(
		fx.archive(SEG_2, &original, &to(&[b])).await,
		ArchiveOutcome::AlreadyArchived
	);

	// Different content under a held recipient.
	let ArchiveOutcome::Conflict { key, ours, theirs } = fx.archive(SEG_1, &other, &to(&[a])).await
	else {
		panic!("expected a conflict");
	};
	assert_eq!(key, fx.key(SEG_1));
	assert_eq!(theirs, before.checksums);
	assert_ne!(ours, theirs);

	// No recipient in common: a conflict that cannot compare.
	assert_eq!(
		fx.archive(SEG_1, &original, &to(&[b])).await,
		ArchiveOutcome::Conflict {
			key: fx.key(SEG_1),
			ours: fx
				.checksums(SEG_2)
				.await
				.into_iter()
				.filter(|(id, _)| *id == b.recipient().key_id())
				.collect(),
			theirs: Checksums::new(),
		}
	);

	assert_eq!(
		fx.client.head(&fx.key(SEG_1)).await.unwrap().unwrap(),
		before
	);
	let fetched = fx.fetch(SEG_1, &with(&[a])).await;
	assert_eq!(fetched.content(), original);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn partly_matching_checksums_conflict() {
	let Some(fx) = Fixture::new("partial-match") else {
		return;
	};
	let content = pseudo_random(50_000, 3);
	let other = pseudo_random(50_000, 4);
	let (a, b) = (&fx.a, &fx.b);

	assert_eq!(
		fx.archive(SEG_1, &content, &to(&[a])).await,
		ArchiveOutcome::Archived
	);
	assert_eq!(
		fx.archive(SEG_2, &other, &to(&[b])).await,
		ArchiveOutcome::Archived
	);
	let mut mixed = fx.checksums(SEG_1).await;
	mixed.extend(fx.checksums(SEG_2).await);
	fx.put_raw(SEG_3, fx.raw(SEG_1).await, &mixed).await;

	assert!(matches!(
		fx.archive(SEG_3, &content, &to(&[a, b])).await,
		ArchiveOutcome::Conflict { .. }
	));
	assert_eq!(
		fx.archive(SEG_3, &content, &to(&[a])).await,
		ArchiveOutcome::AlreadyArchived
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn racing_archives_store_one() {
	let Some(fx) = Fixture::new("race") else {
		return;
	};
	let recipients = to(&[&fx.a]);
	let first = pseudo_random(12 << 20, 5);
	let second = pseudo_random(12 << 20, 6);
	let (one, two) = tokio::join!(
		fx.archive(SEG_1, &first, &recipients),
		fx.archive(SEG_1, &second, &recipients),
	);
	let outcomes = [&one, &two];
	assert_eq!(
		outcomes
			.iter()
			.filter(|outcome| ***outcome == ArchiveOutcome::Archived)
			.count(),
		1,
		"{outcomes:?}"
	);
	assert!(
		outcomes
			.iter()
			.any(|outcome| matches!(outcome, ArchiveOutcome::Conflict { .. })),
		"{outcomes:?}"
	);

	let stored = fx.fetch(SEG_1, &with(&[&fx.a])).await.content();
	let winner = if one == ArchiveOutcome::Archived {
		&first
	} else {
		&second
	};
	assert!(
		stored == *winner,
		"the stored object is not the one archived"
	);
}

/// A credential provider that fails its `fail_at`th call (from 1) only.
struct FailOnce {
	credentials: Credentials,
	calls: AtomicUsize,
	fail_at: usize,
}

impl CredentialProvider for FailOnce {
	fn credentials(
		&self,
	) -> Pin<Box<dyn Future<Output = Result<Credentials, BoxError>> + Send + '_>> {
		let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
		Box::pin(async move {
			if call == self.fail_at {
				Err("credentials lapsed".into())
			} else {
				Ok(self.credentials.clone())
			}
		})
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn an_upload_failing_partway_leaves_nothing() {
	let Some(fx) = Fixture::new("partway") else {
		return;
	};
	// HEAD, create, then the second of three parts fails.
	let failing = Client::new(
		fx.client.destination().clone(),
		Arc::new(FailOnce {
			credentials: fx.store.credentials(),
			calls: AtomicUsize::new(0),
			fail_at: 4,
		}),
	)
	.unwrap();
	let content = pseudo_random(20 << 20, 7);
	let path = fx.file(SEG_1, &content);
	let recipients = to(&[&fx.a]);

	assert!(matches!(
		archive(&failing, &fx.server, &path, &recipients).await,
		Err(ArchiveError::Request {
			source: Error::Credentials { .. }
		})
	));
	assert_eq!(fx.client.head(&fx.key(SEG_1)).await.unwrap(), None);
	assert_eq!(list(&fx.client, &fx.server).await.unwrap(), []);

	assert_eq!(
		archive(&fx.client, &fx.server, &path, &recipients)
			.await
			.unwrap(),
		ArchiveOutcome::Archived
	);
	assert!(fx.fetch(SEG_1, &with(&[&fx.a])).await.content() == content);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn a_file_changing_between_reads_is_not_stored() {
	let Some(fx) = Fixture::new("changed") else {
		return;
	};
	// A pipe gives each open of the file its own content: the first read
	// checksums one content, the second uploads another.
	let path = fx.dir().join(SEG_1);
	let made = std::process::Command::new("mkfifo")
		.arg(&path)
		.status()
		.unwrap();
	assert!(made.success());
	let writer_path = path.clone();
	let writer = std::thread::spawn(move || {
		std::fs::write(&writer_path, pseudo_random(100_000, 8)).unwrap();
		// A writer opening while the first reader still holds the pipe would
		// carry on its stream, so the second content waits for it to close.
		std::thread::sleep(Duration::from_millis(500));
		std::fs::write(&writer_path, pseudo_random(100_000, 9)).unwrap();
	});

	let result = archive(&fx.client, &fx.server, &path, &to(&[&fx.a])).await;
	assert!(
		matches!(&result, Err(ArchiveError::Changed { path: changed }) if *changed == path),
		"{result:?}"
	);
	writer.join().unwrap();
	assert_eq!(fx.client.head(&fx.key(SEG_1)).await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn missing_and_partial_only_segments_are_not_found() {
	let Some(fx) = Fixture::new("not-found") else {
		return;
	};
	let identities = with(&[&fx.a]);

	let missing = fx.fetch(SEG_1, &identities).await;
	assert_eq!(missing.outcome, FetchOutcome::NotFound);
	missing.assert_nothing_left();

	let partial = format!("{SEG_3}.partial");
	assert_eq!(
		fx.archive(&partial, b"unfinished", &to(&[&fx.a])).await,
		ArchiveOutcome::Archived
	);
	let segment = fx.fetch(SEG_3, &identities).await;
	assert_eq!(segment.outcome, FetchOutcome::NotFound);
	segment.assert_nothing_left();

	let fetched = fx.fetch(&partial, &identities).await;
	assert_eq!(
		fetched.outcome,
		FetchOutcome::Fetched {
			key: fx.key(&partial)
		}
	);
	assert_eq!(fetched.content(), b"unfinished");

	// Objects under any other suffix are not the file.
	let root = fx.client.destination().server_root(&fx.server);
	for suffix in ["", ".zst", ".gz"] {
		fx.store
			.put_raw(
				&format!("{root}wals/0000000100000000/{SEG_2}{suffix}"),
				b"plain".to_vec(),
				&[],
			)
			.await;
	}
	let other = fx.fetch(SEG_2, &identities).await;
	assert_eq!(other.outcome, FetchOutcome::NotFound);
	other.assert_nothing_left();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn objects_that_do_not_open_or_verify_are_reported() {
	let Some(fx) = Fixture::new("corrupt") else {
		return;
	};
	let content = pseudo_random(300_000, 10);
	let claimed = pseudo_random(300_000, 12);
	let a_id = fx.a.recipient().key_id();
	assert_eq!(
		fx.archive(SEG_1, &content, &to(&[&fx.a])).await,
		ArchiveOutcome::Archived
	);
	assert_eq!(
		fx.archive(SEG_6, &claimed, &to(&[&fx.a])).await,
		ArchiveOutcome::Archived
	);
	let good = fx.raw(SEG_1).await;
	let checksums = fx.checksums(SEG_1).await;

	// Opened by no identity given.
	let unopened = fx.fetch(SEG_1, &with(&[&fx.b])).await;
	assert_eq!(
		unopened.outcome,
		FetchOutcome::Unopenable { key: fx.key(SEG_1) }
	);
	unopened.assert_nothing_left();

	// No checksum under the opening identity's key id.
	fx.put_raw(SEG_2, good.clone(), &Checksums::new()).await;
	let missing = fx.fetch(SEG_2, &with(&[&fx.a])).await;
	assert_eq!(
		missing.outcome,
		FetchOutcome::Corrupt {
			key: fx.key(SEG_2),
			cause: Corruption::MissingChecksum { key_id: a_id },
		}
	);
	missing.assert_nothing_left();

	// The checksum of other content.
	let wrong = fx.checksums(SEG_6).await;
	fx.put_raw(SEG_3, good.clone(), &wrong).await;
	let mismatched = fx.fetch(SEG_3, &with(&[&fx.a])).await;
	assert_eq!(
		mismatched.outcome,
		FetchOutcome::Corrupt {
			key: fx.key(SEG_3),
			cause: Corruption::ChecksumMismatch {
				key_id: a_id,
				expected: wrong[&a_id].clone(),
				actual: checksums[&a_id].clone(),
			},
		}
	);
	mismatched.assert_nothing_left();

	// Cut short by a byte, by a whole chunk, and altered.
	let mut flipped = good.clone();
	let middle = flipped.len() / 2;
	flipped[middle] ^= 0x01;
	for (name, body) in [
		(SEG_4, good[..good.len() - 1].to_vec()),
		(SEG_5, good[..good.len() - (64 << 10)].to_vec()),
		("000000010000000000000007", flipped),
	] {
		fx.put_raw(name, body, &checksums).await;
		let broken = fx.fetch(name, &with(&[&fx.a])).await;
		assert!(
			matches!(
				&broken.outcome,
				FetchOutcome::Corrupt {
					cause: Corruption::Undecryptable { .. },
					..
				}
			),
			"{name}: {:?}",
			broken.outcome
		);
		broken.assert_nothing_left();
	}

	// Valid age to the identity, but not zstd inside.
	let name = "000000010000000000000008";
	fx.put_raw(name, age_encrypted(&fx.a, &content), &checksums)
		.await;
	let undecodable = fx.fetch(name, &with(&[&fx.a])).await;
	assert!(
		matches!(
			&undecodable.outcome,
			FetchOutcome::Corrupt {
				cause: Corruption::Undecodable { .. },
				..
			}
		),
		"{:?}",
		undecodable.outcome
	);
	undecodable.assert_nothing_left();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn timeline_history_round_trips() {
	let Some(fx) = Fixture::new("history") else {
		return;
	};
	let name = "00000002.history";
	let content = b"1\t0/3000000\tno recovery target specified\n";

	assert_eq!(
		fx.archive(name, content, &to(&[&fx.a])).await,
		ArchiveOutcome::Archived
	);
	let key = fx.key(name);
	assert_eq!(
		key,
		format!(
			"{}wals/00000002.history.zst.age",
			fx.client.destination().server_root(&fx.server)
		)
	);

	let fetched = fx.fetch(name, &with(&[&fx.a])).await;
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
		assert_eq!(
			fx.archive(name, content, &to(&[&fx.a])).await,
			ArchiveOutcome::Archived
		);
		let size = fx.raw(name).await.len() as u64;
		expected.push((fx.key(name), Classified::Wal { file: wal(name) }, size));
	}

	for foreign in [
		format!("{root}wals/notes.txt"),
		format!("{root}wals/0000000100000000/{SEG_3}.zst"),
		format!("{root}base/backup.info"),
	] {
		fx.store.put_raw(&foreign, b"foreign".to_vec(), &[]).await;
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
	let recipients = to(&[&generate()]);

	let names = ["alpha", "beta", "gamma"];
	for name in names {
		let server = ServerName::new(name).unwrap();
		assert_eq!(
			archive(&client, &server, &path, &recipients).await.unwrap(),
			ArchiveOutcome::Archived
		);
	}
	store
		.put_raw(&format!("{prefix}/README"), b"not a server".to_vec(), &[])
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
				Error::Store { status, .. } if *status == StatusCode::FORBIDDEN
			),
			"expected a 403, got {err:?}"
		);
	};

	let dest = fx.work.path().join(SEG_1);
	match fetch(
		&wrong,
		&fx.server,
		&wal(SEG_1),
		&with(&[&fx.a]),
		&dest,
		None,
	)
	.await
	{
		Err(FetchError::Request { source }) => refused(&source),
		other => panic!("expected a store failure, got {other:?}"),
	}
	assert!(!dest.exists());

	match archive(
		&wrong,
		&fx.server,
		&fx.file(SEG_1, b"segment"),
		&to(&[&fx.a]),
	)
	.await
	{
		Err(ArchiveError::Request { source }) => refused(&source),
		other => panic!("expected a store failure, got {other:?}"),
	}
	let listed = list(&wrong, &fx.server).await.unwrap_err();
	refused(&listed);
	assert!(listed.code().is_some(), "{listed:?}");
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
		fetch(
			&client,
			&fx.server,
			&wal(SEG_1),
			&with(&[&fx.a]),
			&dest,
			None
		)
		.await,
		Err(FetchError::Request {
			source: Error::Credentials { .. }
		})
	));
	assert!(matches!(
		archive(
			&client,
			&fx.server,
			&fx.file(SEG_1, b"segment"),
			&to(&[&fx.a])
		)
		.await,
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
		fetch(
			&client,
			&fx.server,
			&wal(SEG_1),
			&with(&[&fx.a]),
			&dest,
			None
		)
		.await,
		Err(FetchError::Request {
			source: Error::Transport { .. }
		})
	));
	assert!(matches!(
		archive(
			&client,
			&fx.server,
			&fx.file(SEG_1, b"segment"),
			&to(&[&fx.a])
		)
		.await,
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
			fx.archive(&name, name.as_bytes(), &to(&[&fx.a])).await,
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
		.find(|object| object.key == fx.key(SEG_3))
		.unwrap()
		.uploaded;
	assert_eq!(last.uploaded, uploaded);
	assert_eq!(
		report.gaps,
		[Gap {
			timeline: Timeline::FIRST,
			first: segment(SEG_4),
			last: segment(SEG_4),
			count: 1,
		}]
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a live S3-compatible backend; run with --ignored in CI"]
async fn a_limited_fetch_stops_at_the_limit() {
	let Some(fx) = Fixture::new("limited") else {
		return;
	};
	let identities = with(&[&fx.a]);
	// Compresses to a small object that decompresses far past the limit.
	let content = vec![0; 32 << 20];
	assert_eq!(
		fx.archive(SEG_1, &content, &to(&[&fx.a])).await,
		ArchiveOutcome::Archived
	);

	let over = fx.fetch_within(SEG_1, &identities, Some(1 << 20)).await;
	assert_eq!(
		over.outcome,
		FetchOutcome::OverLimit {
			key: fx.key(SEG_1),
			limit: 1 << 20
		}
	);
	over.assert_nothing_left();

	let within = fx
		.fetch_within(SEG_1, &identities, Some(content.len() as u64))
		.await;
	assert_eq!(within.outcome, FetchOutcome::Fetched { key: fx.key(SEG_1) });
	assert!(within.content() == content, "fetched content differs");
}
