//! Enrolling a host with Canopy from an enrolment ticket.
//!
//! An operator creates the server record in Canopy, which hands back an
//! encrypted enrolment ticket and, out of band, the passphrase that opens it.
//! [`enrol`] opens and checks the ticket, mints a fresh P-256 device key, and
//! claims the pre-created server by proving possession of that key:
//!
//! 1. `register/begin` sends the ticket's one-shot token and gets a challenge
//!    nonce back;
//! 2. `register/complete` sends a signature over the nonce, the server id and
//!    the device key's SubjectPublicKeyInfo, and gets the device id back.
//!
//! The handshake goes over the Canopy tailnet when it is reachable, to the
//! `/public/...` routes with the SPKI carried in the request bodies, and
//! otherwise over mTLS to the ticket's API URL, where Canopy reads the SPKI
//! from the client certificate.
//!
//! [`enrol`] stores nothing, touches no files and restarts nothing: the caller
//! persists the returned [`Registration`].

use std::{fmt, sync::Arc};

use algae_cli::streams::decrypt_stream;
use base64::{
	Engine as _,
	engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use p256::{
	SecretKey,
	ecdsa::{Signature, SigningKey, signature::Signer as _},
	elliptic_curve::{
		Generate as _,
		pkcs8::{EncodePrivateKey as _, EncodePublicKey as _, LineEnding},
	},
};
use serde::{Deserialize, de::DeserializeOwned};
use tracing::debug;
use url::Url;
use uuid::Uuid;

pub use algae_cli::passphrases::{Passphrase, SecretString};

use crate::{
	ClientBuilderFactory, TAILSCALE_URL,
	registration::Registration,
	reqwest_transport::build_mtls_http,
	schema::{BeginArgs, BeginResponse, CompleteArgs, CompleteResponse},
	tailnet_for, tailscale_client,
};

/// The only enrolment ticket version this client understands.
const TICKET_VERSION: &str = "enroll-1";

/// The header line every age v1 ciphertext starts with.
const AGE_HEADER: &[u8] = b"age-encryption.org/v1";

/// Enrol this host with Canopy.
///
/// `ticket` is the base64 enrolment ticket as Canopy shows it; whitespace
/// around it is ignored. The ticket is opened with `passphrase` and checked in
/// full before any network call, so a bad ticket or passphrase never spends the
/// ticket's token. `make_builder` produces the base HTTP client builder, as for
/// [`ReqwestTransport::new`](crate::ReqwestTransport::new).
///
/// The returned registration carries the server id, the device id Canopy
/// assigned, the new device key, and the API URL from the ticket.
///
/// The future holds no state outside itself, so the caller can bound it with a
/// deadline and drop it at any point. Dropped after `register/begin` has been
/// sent, the token may already be consumed on Canopy's side; a fresh ticket is
/// then needed.
pub async fn enrol(
	ticket: &str,
	passphrase: Passphrase,
	make_builder: impl Fn() -> reqwest::ClientBuilder + Send + Sync + 'static,
) -> Result<Registration, EnrolError> {
	let ticket = open_ticket(ticket, passphrase).await?;
	debug!(api_url = %ticket.api_url, server_id = %ticket.server_id, "opened enrolment ticket");

	let key = DeviceKey::generate()?;
	let make_builder: ClientBuilderFactory = Arc::new(make_builder);
	let route = Route::choose(&make_builder, &ticket.api_url, &key.pem).await?;
	handshake(&route, &ticket, key).await
}

/// Check that `ticket` looks like an enrolment ticket, without opening it.
///
/// Catches a ticket that is not base64 or not encrypted, so a caller can reject
/// it before asking for the passphrase. [`enrol`] makes the same check.
pub fn check_ticket(ticket: &str) -> Result<(), TicketError> {
	decode_ticket(ticket).map(drop)
}

/// Why an enrolment failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EnrolError {
	/// The ticket or its passphrase is not usable. Nothing was sent to Canopy.
	#[error("invalid enrolment ticket")]
	Ticket(#[from] TicketError),

	/// Canopy answered and refused the claim.
	#[error("Canopy refused the enrolment: {0}")]
	Refused(Refusal),

	/// Canopy could not be reached, or did not answer in time.
	///
	/// [`EnrolError::is_timeout`] tells a timeout apart. A request that timed
	/// out may still have reached Canopy.
	#[error("could not reach Canopy for {step}")]
	Unreachable {
		step: Step,
		#[source]
		source: reqwest::Error,
	},

	/// Canopy received the request and started answering, but the answer was
	/// cut off. At [`Step::Begin`] the ticket's token may already be spent.
	#[error("Canopy's answer to {step} was cut off")]
	AnswerLost {
		step: Step,
		#[source]
		source: reqwest::Error,
	},

	/// Canopy answered with success, but the answer could not be understood.
	#[error("could not understand Canopy's answer to {step}")]
	BadResponse {
		step: Step,
		#[source]
		source: Box<dyn std::error::Error + Send + Sync>,
	},

	/// The device key or the HTTP client could not be prepared.
	#[error("{what}")]
	Setup {
		what: &'static str,
		#[source]
		source: Box<dyn std::error::Error + Send + Sync>,
	},
}

impl EnrolError {
	/// Whether this is a request to Canopy that timed out.
	pub fn is_timeout(&self) -> bool {
		match self {
			Self::Unreachable { source, .. } | Self::AnswerLost { source, .. } => {
				source.is_timeout()
			}
			_ => false,
		}
	}
}

/// Which check an enrolment ticket failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TicketError {
	#[error("the ticket is not valid base64")]
	NotBase64,

	#[error("the ticket is not an encrypted Canopy enrolment ticket")]
	NotEncrypted,

	/// Most often a wrong passphrase.
	#[error("the ticket could not be decrypted (wrong passphrase?)")]
	Undecryptable(#[source] Box<dyn std::error::Error + Send + Sync>),

	#[error("the decrypted ticket is not an enrolment ticket")]
	Malformed(#[source] serde_json::Error),

	#[error("the ticket has no {0}")]
	Missing(&'static str),

	#[error("unsupported ticket version {0:?} (expected {TICKET_VERSION:?})")]
	UnsupportedVersion(String),

	#[error("the ticket's server_id is not a UUID")]
	ServerIdNotUuid(#[source] uuid::Error),

	#[error("the ticket's api_url is not a valid URL")]
	ApiUrlInvalid(#[source] url::ParseError),

	#[error("the ticket's api_url must be https, not {0}")]
	ApiUrlNotHttps(String),
}

/// How Canopy refused a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
	/// Canopy answered a step with an error status. `title` and `detail` are
	/// those of its problem-details body; for a body that is not problem
	/// details, `detail` holds the body's text.
	Rejected {
		step: Step,
		status: http::StatusCode,
		title: Option<String>,
		detail: Option<String>,
	},

	/// Canopy requires TLS channel binding, which this client does not do.
	ChannelBindingRequired,
}

impl fmt::Display for Refusal {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Rejected {
				step,
				status,
				title,
				detail,
			} => {
				write!(f, "{step} answered {status}")?;
				if let Some(title) = title {
					write!(f, ": {title}")?;
				}
				if let Some(detail) = detail {
					write!(f, ": {detail}")?;
				}
				Ok(())
			}
			Self::ChannelBindingRequired => f.write_str(
				"Canopy requires TLS channel binding, which this client does not support",
			),
		}
	}
}

/// A step of the enrolment handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
	Begin,
	Complete,
}

impl Step {
	fn path(self) -> &'static str {
		match self {
			Self::Begin => "register/begin",
			Self::Complete => "register/complete",
		}
	}
}

impl fmt::Display for Step {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.path())
	}
}

/// A checked enrolment ticket.
///
/// No `Debug` on purpose: `token` is a bearer secret.
struct Ticket {
	api_url: Url,
	server_id: Uuid,
	token: String,
}

/// The ticket's decrypted payload, before checking.
#[derive(Deserialize)]
struct RawTicket {
	v: Option<String>,
	api_url: Option<String>,
	server_id: Option<String>,
	token: Option<String>,
}

fn decode_ticket(ticket: &str) -> Result<Vec<u8>, TicketError> {
	let ticket = ticket.trim();
	let bytes = [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD]
		.into_iter()
		.find_map(|engine| engine.decode(ticket).ok())
		.ok_or(TicketError::NotBase64)?;
	if !bytes.starts_with(AGE_HEADER) {
		return Err(TicketError::NotEncrypted);
	}
	Ok(bytes)
}

async fn decrypt(encrypted: Vec<u8>, passphrase: Passphrase) -> Result<Vec<u8>, TicketError> {
	let mut plaintext = Vec::new();
	decrypt_stream(
		futures::io::Cursor::new(encrypted),
		&mut plaintext,
		Box::new(passphrase),
	)
	.await
	.map_err(|err| TicketError::Undecryptable(err.into()))?;
	Ok(plaintext)
}

async fn open_ticket(ticket: &str, passphrase: Passphrase) -> Result<Ticket, TicketError> {
	let plaintext = decrypt(decode_ticket(ticket)?, passphrase).await?;
	let raw: RawTicket = serde_json::from_slice(&plaintext).map_err(TicketError::Malformed)?;

	let present = |value: Option<String>, name| {
		value
			.filter(|v| !v.trim().is_empty())
			.ok_or(TicketError::Missing(name))
	};
	let version = present(raw.v, "v")?;
	if version != TICKET_VERSION {
		return Err(TicketError::UnsupportedVersion(version));
	}
	let api_url = present(raw.api_url, "api_url")?;
	let server_id = present(raw.server_id, "server_id")?;
	let token = present(raw.token, "token")?;

	let server_id = Uuid::parse_str(&server_id).map_err(TicketError::ServerIdNotUuid)?;
	let api_url: Url = api_url.parse().map_err(TicketError::ApiUrlInvalid)?;
	if api_url.scheme() != "https" {
		return Err(TicketError::ApiUrlNotHttps(api_url.scheme().to_owned()));
	}

	Ok(Ticket {
		api_url,
		server_id,
		token,
	})
}

/// A freshly minted device key, with the public half Canopy identifies it by.
struct DeviceKey {
	pem: String,
	signing: SigningKey,
	spki_der: Vec<u8>,
}

impl DeviceKey {
	fn generate() -> Result<Self, EnrolError> {
		Self::from_secret(SecretKey::generate())
	}

	fn from_secret(secret: SecretKey) -> Result<Self, EnrolError> {
		let pem = secret
			.to_pkcs8_pem(LineEnding::LF)
			.map_err(|err| EnrolError::Setup {
				what: "encoding the device key",
				source: err.into(),
			})?
			.to_string();
		let spki_der = secret
			.public_key()
			.to_public_key_der()
			.map_err(|err| EnrolError::Setup {
				what: "encoding the device public key",
				source: err.into(),
			})?
			.as_bytes()
			.to_vec();
		Ok(Self {
			pem,
			signing: SigningKey::from(&secret),
			spki_der,
		})
	}
}

/// Build the proof-of-possession transcript Canopy expects at `complete`: the
/// raw challenge nonce, the server id's 16 UUID bytes, then the device key's
/// DER SubjectPublicKeyInfo.
///
/// The byte layout here and the signature encoding in [`handshake`] (DER
/// ECDSA, standard base64) must match Canopy's verifier exactly.
fn build_transcript(nonce: &[u8], server_id: &Uuid, spki_der: &[u8]) -> Vec<u8> {
	let mut transcript = Vec::with_capacity(nonce.len() + 16 + spki_der.len());
	transcript.extend_from_slice(nonce);
	transcript.extend_from_slice(server_id.as_bytes());
	transcript.extend_from_slice(spki_der);
	transcript
}

/// The network path the handshake takes.
struct Route {
	client: reqwest::Client,
	base: Url,
	/// Over the tailnet, the tailnet identity authenticates, the routes are
	/// under `/public`, and the SPKI travels in the request bodies.
	tailnet: bool,
}

impl Route {
	/// Prefer the tailnet, like the rest of bestool's canopy traffic, when the
	/// ticket is for the Canopy the tailnet reaches; otherwise mTLS to the
	/// ticket's API URL with the new device key.
	async fn choose(
		make_builder: &ClientBuilderFactory,
		api_url: &Url,
		device_key_pem: &str,
	) -> Result<Self, EnrolError> {
		if tailnet_for(api_url).is_some()
			&& let Some(client) = tailscale_client(make_builder).await
		{
			debug!("enrolling over the canopy tailnet");
			return Ok(Self {
				client,
				base: TAILSCALE_URL.parse().expect("tailscale URL is valid"),
				tailnet: true,
			});
		}

		debug!("enrolling over public mTLS");
		let client =
			build_mtls_http(make_builder, device_key_pem).map_err(|err| EnrolError::Setup {
				what: "building the mTLS client",
				source: err.into(),
			})?;
		Ok(Self {
			client,
			base: api_url.clone(),
			tailnet: false,
		})
	}

	fn url(&self, step: Step) -> Url {
		let prefix = if self.tailnet { "/public" } else { "" };
		self.base
			.join(&format!("{prefix}/servers/{}", step.path()))
			.expect("register routes are valid relative URLs")
	}

	async fn post<T: DeserializeOwned>(
		&self,
		step: Step,
		body: &impl serde::Serialize,
	) -> Result<T, EnrolError> {
		let resp = self
			.client
			.post(self.url(step))
			.json(body)
			.send()
			.await
			.map_err(|source| EnrolError::Unreachable { step, source })?;
		let status = resp.status();
		let body = resp
			.bytes()
			.await
			.map_err(|source| EnrolError::AnswerLost { step, source })?;

		if status.is_success() {
			return serde_json::from_slice(&body).map_err(|err| EnrolError::BadResponse {
				step,
				source: err.into(),
			});
		}
		Err(EnrolError::Refused(rejection(step, status, &body)))
	}
}

/// RFC 9457 problem details, as Canopy answers a refused step.
#[derive(Deserialize)]
struct Problem {
	title: Option<String>,
	detail: Option<String>,
}

/// A body that is not problem details, or names neither a title nor a
/// detail, is carried as the detail, so a refusal never loses its reason.
fn rejection(step: Step, status: http::StatusCode, body: &[u8]) -> Refusal {
	let (title, detail) = match serde_json::from_slice::<Problem>(body) {
		Ok(Problem {
			title: title @ Some(_),
			detail,
		})
		| Ok(Problem {
			title,
			detail: detail @ Some(_),
		}) => (title, detail),
		_ => {
			let text = String::from_utf8_lossy(body).trim().to_owned();
			(None, (!text.is_empty()).then_some(text))
		}
	};
	Refusal::Rejected {
		step,
		status,
		title,
		detail,
	}
}

async fn handshake(
	route: &Route,
	ticket: &Ticket,
	key: DeviceKey,
) -> Result<Registration, EnrolError> {
	let spki = route.tailnet.then(|| STANDARD.encode(&key.spki_der));

	let begin: BeginResponse = route
		.post(
			Step::Begin,
			&BeginArgs::builder()
				.server_id(ticket.server_id)
				.token(ticket.token.clone())
				.maybe_spki(spki.clone())
				.build(),
		)
		.await?;
	if begin.channel_binding_required {
		return Err(EnrolError::Refused(Refusal::ChannelBindingRequired));
	}
	let nonce = STANDARD
		.decode(begin.nonce.trim())
		.map_err(|err| EnrolError::BadResponse {
			step: Step::Begin,
			source: err.into(),
		})?;

	let transcript = build_transcript(&nonce, &ticket.server_id, &key.spki_der);
	let signature: Signature = key.signing.sign(&transcript);

	let complete: CompleteResponse = route
		.post(
			Step::Complete,
			&CompleteArgs::builder()
				.server_id(ticket.server_id)
				.nonce(begin.nonce)
				.signature(STANDARD.encode(signature.to_der().as_bytes()))
				.maybe_spki(spki)
				.build(),
		)
		.await?;

	Ok(Registration {
		server_id: Some(complete.server_id.to_string()),
		device_key: Some(key.pem),
		device_id: Some(complete.device_id.to_string()),
		api_url: Some(ticket.api_url.to_string()),
		..Registration::default()
	})
}

#[cfg(test)]
mod tests {
	use algae_cli::streams::encrypt_stream;
	use p256::{
		ecdsa::{VerifyingKey, signature::Verifier as _},
		pkcs8::DecodePublicKey as _,
	};
	use serde_json::{Value, json};

	use super::*;
	use crate::test_support::{closed_url, serve_each};

	const PASSPHRASE: &str = "correct-horse-battery-staple";
	const SERVER_ID: &str = "7deb2793-0425-427e-8a19-7213946fa9be";
	const DEVICE_ID: &str = "11111111-2222-3333-4444-555555555555";

	fn passphrase(s: &str) -> Passphrase {
		Passphrase::new(SecretString::from(s))
	}

	fn valid_payload() -> Value {
		json!({
			"v": "enroll-1",
			"api_url": "https://canopy.example",
			"server_id": SERVER_ID,
			"token": "c2VjcmV0",
		})
	}

	/// Encrypt `plaintext` under [`PASSPHRASE`] and base64 it, as Canopy does.
	async fn seal(plaintext: &[u8]) -> String {
		let recipient = Passphrase::with_work_factor(SecretString::from(PASSPHRASE), 10);
		let mut out = futures::io::Cursor::new(Vec::new());
		encrypt_stream(plaintext, &mut out, Box::new(recipient))
			.await
			.unwrap();
		STANDARD.encode(out.into_inner())
	}

	async fn open(payload: Value) -> Result<Ticket, TicketError> {
		let ticket = seal(payload.to_string().as_bytes()).await;
		open_ticket(&ticket, passphrase(PASSPHRASE)).await
	}

	fn ticket() -> Ticket {
		Ticket {
			api_url: "https://canopy.example".parse().unwrap(),
			server_id: SERVER_ID.parse().unwrap(),
			token: "c2VjcmV0".into(),
		}
	}

	fn route(base: &str, tailnet: bool) -> Route {
		Route {
			client: reqwest::Client::new(),
			base: base.parse().unwrap(),
			tailnet,
		}
	}

	fn respond(status: &str, body: &str) -> &'static str {
		Box::leak(
			format!(
				"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
				body.len()
			)
			.into_boxed_str(),
		)
	}

	fn begin_ok(nonce: &[u8]) -> &'static str {
		respond(
			"200 OK",
			&json!({"nonce": STANDARD.encode(nonce), "channel_binding_required": false})
				.to_string(),
		)
	}

	fn complete_ok() -> &'static str {
		respond(
			"200 OK",
			&json!({"server_id": SERVER_ID, "device_id": DEVICE_ID}).to_string(),
		)
	}

	#[tokio::test]
	async fn opens_a_valid_ticket_with_surrounding_whitespace() {
		let sealed = seal(valid_payload().to_string().as_bytes()).await;
		let ticket = open_ticket(&format!("\n  {sealed}  \n"), passphrase(PASSPHRASE))
			.await
			.unwrap();
		assert_eq!(ticket.api_url.as_str(), "https://canopy.example/");
		assert_eq!(ticket.server_id.to_string(), SERVER_ID);
		assert_eq!(ticket.token, "c2VjcmV0");
	}

	#[test]
	fn check_ticket_rejects_non_base64() {
		assert!(matches!(
			check_ticket("not valid base64 !!!!"),
			Err(TicketError::NotBase64)
		));
	}

	#[tokio::test]
	async fn check_ticket_rejects_unencrypted_and_accepts_encrypted() {
		assert!(matches!(
			check_ticket(&STANDARD.encode(b"foo")),
			Err(TicketError::NotEncrypted)
		));
		check_ticket(&seal(b"{}").await).unwrap();
	}

	#[tokio::test]
	async fn rejects_wrong_passphrase() {
		let sealed = seal(valid_payload().to_string().as_bytes()).await;
		let err = open_ticket(&sealed, passphrase("wrong-passphrase-entirely"))
			.await
			.err()
			.unwrap();
		assert!(matches!(err, TicketError::Undecryptable(_)), "{err:?}");
		assert!(std::error::Error::source(&err).is_some(), "{err:?}");
	}

	#[tokio::test]
	async fn rejects_payload_that_is_not_a_ticket() {
		let sealed = seal(b"not json").await;
		let err = open_ticket(&sealed, passphrase(PASSPHRASE))
			.await
			.err()
			.unwrap();
		assert!(matches!(err, TicketError::Malformed(_)), "{err:?}");
	}

	#[tokio::test]
	async fn rejects_other_versions() {
		let mut payload = valid_payload();
		payload["v"] = json!("enroll-2");
		let err = open(payload).await.err().unwrap();
		assert!(
			matches!(&err, TicketError::UnsupportedVersion(v) if v == "enroll-2"),
			"{err:?}"
		);
	}

	#[tokio::test]
	async fn rejects_missing_or_empty_members() {
		for (field, value) in [
			("v", None),
			("api_url", Some("")),
			("server_id", None),
			("token", Some("  ")),
		] {
			let mut payload = valid_payload();
			match value {
				Some(value) => payload[field] = json!(value),
				None => {
					payload.as_object_mut().unwrap().remove(field);
				}
			}
			let err = open(payload).await.err().unwrap();
			assert!(
				matches!(err, TicketError::Missing(name) if name == field),
				"{field}: {err:?}"
			);
		}
	}

	#[tokio::test]
	async fn rejects_server_id_that_is_not_a_uuid() {
		let mut payload = valid_payload();
		payload["server_id"] = json!("server-one");
		let err = open(payload).await.err().unwrap();
		assert!(matches!(err, TicketError::ServerIdNotUuid(_)), "{err:?}");
	}

	#[tokio::test]
	async fn rejects_api_url_that_is_not_https() {
		let mut payload = valid_payload();
		payload["api_url"] = json!("http://canopy.example");
		let err = open(payload).await.err().unwrap();
		assert!(
			matches!(&err, TicketError::ApiUrlNotHttps(scheme) if scheme == "http"),
			"{err:?}"
		);

		let mut payload = valid_payload();
		payload["api_url"] = json!("canopy dot example");
		let err = open(payload).await.err().unwrap();
		assert!(matches!(err, TicketError::ApiUrlInvalid(_)), "{err:?}");
	}

	#[tokio::test]
	async fn enrol_checks_the_ticket_before_any_network_call() {
		let mut payload = valid_payload();
		payload["v"] = json!("enroll-0");
		let sealed = seal(payload.to_string().as_bytes()).await;
		let err = enrol(&sealed, passphrase(PASSPHRASE), || {
			panic!("no HTTP client may be built for an invalid ticket")
		})
		.await
		.err()
		.unwrap();
		assert!(
			matches!(err, EnrolError::Ticket(TicketError::UnsupportedVersion(_))),
			"{err:?}"
		);
	}

	#[test]
	fn routes_for_tailnet_and_mtls() {
		let tailnet = route(TAILSCALE_URL, true);
		assert_eq!(
			tailnet.url(Step::Begin).as_str(),
			"https://canopy.tail53aef.ts.net/public/servers/register/begin"
		);
		let mtls = route("https://canopy.example", false);
		assert_eq!(
			mtls.url(Step::Complete).as_str(),
			"https://canopy.example/servers/register/complete"
		);
	}

	#[test]
	fn build_transcript_layout() {
		let nonce = [0xAAu8; 32];
		let server_id = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
		let spki = [0xBBu8; 91];
		let transcript = build_transcript(&nonce, &server_id, &spki);

		assert_eq!(transcript.len(), 32 + 16 + 91);
		assert_eq!(&transcript[..32], &nonce);
		assert_eq!(&transcript[32..48], server_id.as_bytes());
		assert_eq!(&transcript[48..], &spki);
	}

	#[test]
	fn device_key_pem_parses_back_to_the_same_key() {
		use p256::pkcs8::DecodePrivateKey as _;

		let key = DeviceKey::generate().unwrap();
		assert!(key.pem.starts_with("-----BEGIN PRIVATE KEY-----"));
		let parsed = SecretKey::from_pkcs8_pem(&key.pem).unwrap();
		assert_eq!(
			parsed.public_key().to_public_key_der().unwrap().as_bytes(),
			key.spki_der.as_slice()
		);
		assert_ne!(DeviceKey::generate().unwrap().pem, key.pem);
	}

	#[tokio::test]
	async fn handshake_over_the_tailnet_proves_possession_of_the_device_key() {
		let nonce = [0x11u8; 32];
		let (base, server) = serve_each(vec![begin_ok(&nonce), complete_ok()]);
		let key = DeviceKey::generate().unwrap();
		let pem = key.pem.clone();

		let registration = handshake(&route(&base, true), &ticket(), key)
			.await
			.unwrap();
		assert_eq!(registration.server_id.as_deref(), Some(SERVER_ID));
		assert_eq!(registration.device_id.as_deref(), Some(DEVICE_ID));
		assert_eq!(registration.device_key.as_deref(), Some(pem.as_str()));
		assert_eq!(
			registration.api_url.as_deref(),
			Some("https://canopy.example/")
		);

		let [begin, complete]: [_; 2] = server.join().unwrap().try_into().ok().unwrap();
		assert_eq!(
			begin.request_line,
			"POST /public/servers/register/begin HTTP/1.1"
		);
		assert_eq!(
			complete.request_line,
			"POST /public/servers/register/complete HTTP/1.1"
		);

		let begin: Value = serde_json::from_str(&begin.body).unwrap();
		assert_eq!(begin["server_id"], SERVER_ID);
		assert_eq!(begin["token"], "c2VjcmV0");
		let complete: Value = serde_json::from_str(&complete.body).unwrap();
		assert_eq!(complete["nonce"], STANDARD.encode(nonce));
		assert_eq!(complete["spki"], begin["spki"]);

		let spki = STANDARD.decode(complete["spki"].as_str().unwrap()).unwrap();
		let signature = STANDARD
			.decode(complete["signature"].as_str().unwrap())
			.unwrap();
		let transcript = build_transcript(&nonce, &SERVER_ID.parse().unwrap(), &spki);
		VerifyingKey::from_public_key_der(&spki)
			.unwrap()
			.verify(&transcript, &Signature::from_der(&signature).unwrap())
			.unwrap();
	}

	#[tokio::test]
	async fn handshake_over_mtls_leaves_the_spki_to_the_certificate() {
		let (base, server) = serve_each(vec![begin_ok(&[0x22; 32]), complete_ok()]);
		handshake(
			&route(&base, false),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.unwrap();

		let captured = server.join().unwrap();
		assert_eq!(
			captured[0].request_line,
			"POST /servers/register/begin HTTP/1.1"
		);
		assert_eq!(
			captured[1].request_line,
			"POST /servers/register/complete HTTP/1.1"
		);
		for request in captured {
			let body: Value = serde_json::from_str(&request.body).unwrap();
			assert!(body.get("spki").is_none(), "{body}");
		}
	}

	#[tokio::test]
	async fn channel_binding_requirement_is_a_refusal() {
		let (base, server) = serve_each(vec![respond(
			"200 OK",
			&json!({"nonce": "AAAA", "channel_binding_required": true}).to_string(),
		)]);
		let err = handshake(
			&route(&base, true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		assert!(
			matches!(err, EnrolError::Refused(Refusal::ChannelBindingRequired)),
			"{err:?}"
		);
		assert_eq!(server.join().unwrap().len(), 1);
	}

	#[tokio::test]
	async fn problem_details_are_carried_in_the_refusal() {
		let (base, _server) = serve_each(vec![respond(
			"403 Forbidden",
			&json!({"title": "Claim refused", "detail": "token already used"}).to_string(),
		)]);
		let err = handshake(
			&route(&base, true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		let EnrolError::Refused(refusal) = err else {
			panic!("expected a refusal, got {err:?}");
		};
		assert_eq!(
			refusal,
			Refusal::Rejected {
				step: Step::Begin,
				status: http::StatusCode::FORBIDDEN,
				title: Some("Claim refused".into()),
				detail: Some("token already used".into()),
			}
		);
	}

	#[tokio::test]
	async fn a_refusal_without_problem_details_carries_the_body() {
		let (base, _server) = serve_each(vec![
			begin_ok(&[0x33; 32]),
			respond("409 Conflict", "already claimed"),
		]);
		let err = handshake(
			&route(&base, true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		let EnrolError::Refused(refusal) = err else {
			panic!("expected a refusal, got {err:?}");
		};
		assert_eq!(
			refusal,
			Refusal::Rejected {
				step: Step::Complete,
				status: http::StatusCode::CONFLICT,
				title: None,
				detail: Some("already claimed".into()),
			}
		);
	}

	#[tokio::test]
	async fn a_refusal_with_json_that_is_not_problem_details_carries_the_body() {
		let body = r#"{"error":"token already used"}"#;
		let (base, _server) = serve_each(vec![respond("403 Forbidden", body)]);
		let err = handshake(
			&route(&base, true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		let EnrolError::Refused(refusal) = err else {
			panic!("expected a refusal, got {err:?}");
		};
		assert_eq!(
			refusal,
			Refusal::Rejected {
				step: Step::Begin,
				status: http::StatusCode::FORBIDDEN,
				title: None,
				detail: Some(body.into()),
			}
		);
	}

	#[tokio::test]
	async fn an_unparseable_success_is_a_bad_response() {
		let (base, _server) = serve_each(vec![
			begin_ok(&[0x44; 32]),
			respond("200 OK", "{\"device_id\": 7}"),
		]);
		let err = handshake(
			&route(&base, true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		assert!(
			matches!(
				err,
				EnrolError::BadResponse {
					step: Step::Complete,
					..
				}
			),
			"{err:?}"
		);
	}

	#[tokio::test]
	async fn an_unreachable_canopy_is_told_apart() {
		let err = handshake(
			&route(&closed_url(), true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		assert!(
			matches!(
				err,
				EnrolError::Unreachable {
					step: Step::Begin,
					..
				}
			),
			"{err:?}"
		);
		assert!(!err.is_timeout());
	}

	#[tokio::test]
	async fn an_answer_cut_off_after_the_request_arrived_is_told_apart() {
		let (base, _server) = serve_each(vec![
			"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
		]);
		let err = handshake(
			&route(&base, true),
			&ticket(),
			DeviceKey::generate().unwrap(),
		)
		.await
		.err()
		.unwrap();
		assert!(
			matches!(
				err,
				EnrolError::AnswerLost {
					step: Step::Begin,
					..
				}
			),
			"{err:?}"
		);
	}

	#[tokio::test]
	async fn a_slow_canopy_is_a_timeout() {
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let base = format!("http://{}", listener.local_addr().unwrap());
		let route = Route {
			client: reqwest::Client::builder()
				.timeout(std::time::Duration::from_millis(100))
				.build()
				.unwrap(),
			base: base.parse().unwrap(),
			tailnet: true,
		};
		let err = handshake(&route, &ticket(), DeviceKey::generate().unwrap())
			.await
			.err()
			.unwrap();
		assert!(err.is_timeout(), "{err:?}");
		drop(listener);
	}
}
