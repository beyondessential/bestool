//! A SigV4-signed S3 client for the few requests the archive makes.

// spec: WAL

use std::{fmt, sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full, Limited, combinators::BoxBody};
use hyper::{
	Method, Request, Response, StatusCode, Uri,
	body::Incoming,
	header::{
		AUTHORIZATION, CONTENT_LENGTH, ETAG, HeaderMap, HeaderName, HeaderValue, LAST_MODIFIED,
	},
};
use hyper_rustls::HttpsConnector;
use hyper_timeout::TimeoutConnector;
use hyper_util::{
	client::legacy::{Client as HttpClient, connect::HttpConnector},
	rt::TokioExecutor,
};
use jiff::{Timestamp, fmt::rfc2822};
use sha2::{Digest as _, Sha256};
use snafu::{IntoError as _, OptionExt as _, ResultExt as _, Snafu, ensure};

use self::error::{CredentialsSnafu, TransportSnafu};
use super::{
	Destination,
	keys::{Checksums, KeyId},
};
use crate::proxy::{BoxError, CredentialProvider, Credentials, sigv4};

pub use self::{
	error::Error,
	list::{ListedObject, Listing},
	multipart::UploadedPart,
};

mod error;
mod list;
mod multipart;

type ReqBody = BoxBody<Bytes, BoxError>;

/// A streamed object body.
pub type ObjectBody = BoxBody<Bytes, Error>;

const SERVICE: &str = "s3";
const AMZ_DATE_FORMAT: &str = "%Y%m%dT%H%M%SZ";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection may go without reading or writing a byte before the
/// request on it fails.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Each recipient's checksum is user metadata `checksum-<key id>`.
const CHECKSUM_META_PREFIX: &str = "x-amz-meta-checksum-";
const SECURITY_TOKEN: &str = "x-amz-security-token";
/// Bounds a buffered error body; S3's are a few hundred bytes.
const ERROR_BODY_LIMIT: usize = 64 << 10;
/// Bounds a buffered listing page; a full page of 1000 keys is well under this.
const LIST_PAGE_LIMIT: usize = 16 << 20;

/// A client for one destination, signing every request with credentials
/// fetched from its provider at the time.
pub struct Client {
	destination: Destination,
	/// `scheme://authority` of the destination's endpoint.
	base: String,
	provider: Arc<dyn CredentialProvider>,
	http: HttpClient<TimeoutConnector<HttpsConnector<HttpConnector>>, ReqBody>,
}

impl fmt::Debug for Client {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Client")
			.field("destination", &self.destination)
			.finish_non_exhaustive()
	}
}

/// Why a [`Client`] could not be set up.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum SetupError {
	#[snafu(display("endpoint {endpoint:?} {problem}"))]
	Endpoint {
		endpoint: String,
		problem: &'static str,
	},
	#[snafu(display("signed host {host:?} is not a valid Host header"))]
	Host { host: String },
	#[snafu(display("could not set up TLS"))]
	Tls { source: rustls::Error },
}

/// What completing a write found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
	Created,
	/// An object already exists at the key, or another write to it was
	/// completing at the same time; nothing was written.
	Refused,
}

/// What a HEAD or GET says about an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
	pub size: u64,
	pub last_modified: Timestamp,
	/// The `checksum-<key id>` user metadata, lowercased, by key id.
	pub checksums: Checksums,
}

pub struct Object {
	pub meta: ObjectMeta,
	pub body: ObjectBody,
}

impl fmt::Debug for Object {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Object")
			.field("meta", &self.meta)
			.finish_non_exhaustive()
	}
}

struct Call {
	method: Method,
	key: Option<String>,
	query: Vec<(&'static str, String)>,
	headers: Vec<(String, String)>,
	payload_hash: String,
	body: ReqBody,
}

impl Call {
	fn new(method: Method, key: Option<&str>) -> Self {
		Self {
			method,
			key: key.map(str::to_string),
			query: Vec::new(),
			headers: Vec::new(),
			payload_hash: sigv4::EMPTY_SHA256.into(),
			body: Empty::new().map_err(|never| match never {}).boxed(),
		}
	}
}

impl Client {
	/// Set up a client for `destination`, connecting over TLS unless its
	/// endpoint is explicitly `http://`.
	pub fn new(
		destination: Destination,
		provider: Arc<dyn CredentialProvider>,
	) -> Result<Self, SetupError> {
		Self::with_stall_timeout(destination, provider, STALL_TIMEOUT)
	}

	fn with_stall_timeout(
		destination: Destination,
		provider: Arc<dyn CredentialProvider>,
		stall_timeout: Duration,
	) -> Result<Self, SetupError> {
		let endpoint_error = |problem| EndpointSnafu {
			endpoint: &destination.endpoint,
			problem,
		};
		let uri: Uri = destination
			.endpoint
			.parse()
			.map_err(|_| endpoint_error("is not a URL").build())?;
		let plaintext = match uri.scheme_str() {
			Some("https") => false,
			Some("http") => true,
			_ => return endpoint_error("must start with https:// or http://").fail(),
		};
		let authority = uri.authority().context(endpoint_error("has no host"))?;
		ensure!(
			matches!(uri.path(), "" | "/") && uri.query().is_none(),
			endpoint_error("must not have a path or query")
		);
		let base = format!("{}://{authority}", uri.scheme_str().unwrap_or_default());

		ensure!(
			!destination.host.is_empty() && HeaderValue::from_str(&destination.host).is_ok(),
			HostSnafu {
				host: &destination.host
			}
		);

		let mut http = HttpConnector::new();
		http.enforce_http(false);
		http.set_connect_timeout(Some(CONNECT_TIMEOUT));
		let tls = hyper_rustls::HttpsConnectorBuilder::new()
			.with_provider_and_webpki_roots(rustls::crypto::aws_lc_rs::default_provider())
			.context(TlsSnafu)?;
		let tls = if plaintext {
			tls.https_or_http()
		} else {
			tls.https_only()
		};
		let mut connector = TimeoutConnector::new(tls.enable_http1().wrap_connector(http));
		connector.set_read_timeout(Some(stall_timeout));
		connector.set_write_timeout(Some(stall_timeout));
		// The store answers a PUT only after taking the whole body, so the
		// wait for that answer starts from the last write, not the first.
		connector.set_reset_reader_on_write(true);

		Ok(Self {
			destination,
			base,
			provider,
			http: HttpClient::builder(TokioExecutor::new()).build(connector),
		})
	}

	pub fn destination(&self) -> &Destination {
		&self.destination
	}

	/// Start a multipart upload to `key`, recording `checksums` as the
	/// object's `checksum-<key id>` metadata, returning the upload id.
	///
	/// Its parts carry SHA-256 checksums, which the store verifies.
	pub async fn create_multipart_upload(
		&self,
		key: &str,
		checksums: &Checksums,
	) -> Result<String, Error> {
		let response = self.send(create_call(key, checksums)).await?;
		let status = response.status();
		if !status.is_success() {
			return Err(store_error(response).await);
		}
		let body = bounded_body(response).await?;
		multipart::parse_initiated(&body)
			.map_err(|problem| Error::malformed(status, bes_errors::one_line(&problem)))
	}

	/// Upload `part` as part `number` of the multipart upload `upload_id`,
	/// declaring `sha256` as its checksum for the store to verify.
	pub async fn upload_part(
		&self,
		key: &str,
		upload_id: &str,
		number: u32,
		part: Bytes,
		sha256: [u8; 32],
	) -> Result<UploadedPart, Error> {
		let response = self
			.send(part_call(key, upload_id, number, part, sha256))
			.await?;
		let status = response.status();
		if !status.is_success() {
			return Err(store_error(response).await);
		}
		let etag = response
			.headers()
			.get(ETAG)
			.and_then(|value| value.to_str().ok())
			.filter(|etag| !etag.is_empty())
			.ok_or_else(|| Error::malformed(status, "no ETag for the part"))?;
		Ok(UploadedPart {
			number,
			etag: etag.to_string(),
			sha256,
		})
	}

	/// Complete the multipart upload `upload_id` from `parts`, only if no
	/// object exists at `key`.
	///
	/// A refused completion leaves the upload in place, for the caller to
	/// abort.
	pub async fn complete_multipart_upload(
		&self,
		key: &str,
		upload_id: &str,
		parts: &[UploadedPart],
	) -> Result<PutOutcome, Error> {
		let body = multipart::complete_body(parts);
		let mut call = Call::new(Method::POST, Some(key));
		call.query.push(("uploadId", upload_id.into()));
		call.payload_hash = hex::encode(Sha256::digest(body.as_bytes()));
		call.headers = vec![
			(CONTENT_LENGTH.as_str().into(), body.len().to_string()),
			("if-none-match".into(), "*".into()),
		];
		call.body = Full::new(Bytes::from(body))
			.map_err(|never| match never {})
			.boxed();

		let response = self.send(call).await?;
		let status = response.status();
		let err = if status.is_success() {
			// S3 answers 200 before it has finished, so only the result
			// document says the object is stored; anything else leaves that
			// unknown, and the caller finds out by reading the key back.
			let body = bounded_body(response).await?;
			match multipart::completion(&body) {
				multipart::Completion::Completed => return Ok(PutOutcome::Created),
				multipart::Completion::Failed => Error::from_response(status, &body),
				multipart::Completion::Unrecognised => Error::malformed(
					status,
					"completing the upload answered neither a result nor an error",
				),
			}
		} else if status == StatusCode::PRECONDITION_FAILED {
			return Ok(PutOutcome::Refused);
		} else {
			store_error(response).await
		};
		match err.code() {
			Some("PreconditionFailed" | "ConditionalRequestConflict") => Ok(PutOutcome::Refused),
			_ => Err(err),
		}
	}

	/// Abort the multipart upload `upload_id`, discarding its parts. An
	/// upload the store no longer has counts as aborted.
	pub async fn abort_multipart_upload(&self, key: &str, upload_id: &str) -> Result<(), Error> {
		let mut call = Call::new(Method::DELETE, Some(key));
		call.query.push(("uploadId", upload_id.into()));
		let response = self.send(call).await?;
		if response.status().is_success() {
			return Ok(());
		}
		let err = store_error(response).await;
		match err.code() {
			Some("NoSuchUpload") => Ok(()),
			_ => Err(err),
		}
	}

	/// The metadata of the object at `key`, or `None` if there is none.
	pub async fn head(&self, key: &str) -> Result<Option<ObjectMeta>, Error> {
		let response = self.send(Call::new(Method::HEAD, Some(key))).await?;
		match response.status() {
			status if status.is_success() => object_meta(status, response.headers()).map(Some),
			StatusCode::NOT_FOUND => Ok(None),
			_ => Err(store_error(response).await),
		}
	}

	/// The object at `key` with its body streamed, or `None` if there is none.
	///
	/// A 404 naming something other than the key, such as a missing bucket,
	/// is a store failure.
	pub async fn get(&self, key: &str) -> Result<Option<Object>, Error> {
		let response = self.send(Call::new(Method::GET, Some(key))).await?;
		let status = response.status();
		if status.is_success() {
			let meta = object_meta(status, response.headers())?;
			let body = response.into_body().map_err(Error::transport).boxed();
			return Ok(Some(Object { meta, body }));
		}
		let err = store_error(response).await;
		match &err {
			Error::Store {
				status: StatusCode::NOT_FOUND,
				code: None,
				..
			} => Ok(None),
			Error::Store {
				status: StatusCode::NOT_FOUND,
				code: Some(code),
				..
			} if code == "NoSuchKey" => Ok(None),
			_ => Err(err),
		}
	}

	/// Every object whose key starts with `prefix`, following continuation
	/// tokens to the end. With `delimited`, keys with a further `/` past the
	/// prefix come back as common prefixes instead.
	pub async fn list(&self, prefix: &str, delimited: bool) -> Result<Listing, Error> {
		let mut listing = Listing::default();
		let mut token = None;
		loop {
			let mut call = Call::new(Method::GET, None);
			call.query.push(("list-type", "2".into()));
			call.query.push(("prefix", prefix.into()));
			if delimited {
				call.query.push(("delimiter", "/".into()));
			}
			if let Some(token) = token.take() {
				call.query.push(("continuation-token", token));
			}

			let response = self.send(call).await?;
			let status = response.status();
			if !status.is_success() {
				return Err(store_error(response).await);
			}
			let body = Limited::new(response.into_body(), LIST_PAGE_LIMIT)
				.collect()
				.await
				.context(TransportSnafu)?
				.to_bytes();
			let page = list::parse_page(&body)
				.map_err(|problem| Error::malformed(status, bes_errors::one_line(&problem)))?;
			listing.objects.extend(page.listing.objects);
			listing.common_prefixes.extend(page.listing.common_prefixes);
			match page.next {
				Some(next) => token = Some(next),
				None => return Ok(listing),
			}
		}
	}

	async fn send(&self, call: Call) -> Result<Response<Incoming>, Error> {
		let credentials = self
			.provider
			.credentials()
			.await
			.context(CredentialsSnafu)?;
		let method = call.method.clone();
		let request = self.build(call, &credentials, Timestamp::now())?;
		let response = self.http.request(request).await.map_err(Error::transport)?;
		tracing::debug!(%method, status = %response.status(), "store request");
		Ok(response)
	}

	fn build(
		&self,
		call: Call,
		credentials: &Credentials,
		now: Timestamp,
	) -> Result<Request<ReqBody>, Error> {
		let path = sigv4::canonical_uri(&match &call.key {
			Some(key) => format!("/{}/{key}", self.destination.bucket),
			None => format!("/{}", self.destination.bucket),
		});
		let query = encode_query(&call.query);
		let amz_date = now.strftime(AMZ_DATE_FORMAT).to_string();

		let mut headers = vec![
			("host".to_string(), self.destination.host.clone()),
			("x-amz-date".to_string(), amz_date.clone()),
			(
				"x-amz-content-sha256".to_string(),
				call.payload_hash.clone(),
			),
		];
		headers.extend(call.headers);
		if let Some(token) = &credentials.session_token {
			headers.push((SECURITY_TOKEN.to_string(), token.clone()));
		}
		let authorization = authorization(
			credentials,
			&self.destination.region,
			&amz_date,
			call.method.as_str(),
			&path,
			&query,
			&headers,
			&call.payload_hash,
		);

		let uri = if query.is_empty() {
			format!("{}{path}", self.base)
		} else {
			format!("{}{path}?{query}", self.base)
		};
		let mut request = Request::builder()
			.method(call.method)
			.uri(uri)
			.body(call.body)
			.map_err(Error::transport)?;
		let map = request.headers_mut();
		for (name, value) in headers {
			let name = HeaderName::try_from(name).map_err(Error::transport)?;
			let value = if name == SECURITY_TOKEN {
				HeaderValue::try_from(value).map_err(|_| unsendable_credentials())?
			} else {
				HeaderValue::try_from(value).map_err(Error::transport)?
			};
			map.insert(name, value);
		}
		map.insert(
			AUTHORIZATION,
			HeaderValue::try_from(authorization).map_err(|_| unsendable_credentials())?,
		);
		Ok(request)
	}
}

fn create_call(key: &str, checksums: &Checksums) -> Call {
	let mut call = Call::new(Method::POST, Some(key));
	call.query.push(("uploads", String::new()));
	call.headers = checksums
		.iter()
		.map(|(id, checksum)| (format!("{CHECKSUM_META_PREFIX}{id}"), checksum.clone()))
		.collect();
	call.headers
		.push(("x-amz-checksum-algorithm".into(), "SHA256".into()));
	call
}

/// The call uploading `part`, which hashes to `sha256`.
fn part_call(key: &str, upload_id: &str, number: u32, part: Bytes, sha256: [u8; 32]) -> Call {
	let mut call = Call::new(Method::PUT, Some(key));
	call.query.push(("partNumber", number.to_string()));
	call.query.push(("uploadId", upload_id.into()));
	call.payload_hash = hex::encode(sha256);
	call.headers = vec![
		(CONTENT_LENGTH.as_str().into(), part.len().to_string()),
		("x-amz-checksum-sha256".into(), BASE64.encode(sha256)),
	];
	call.body = Full::new(part).map_err(|never| match never {}).boxed();
	call
}

fn unsendable_credentials() -> Error {
	CredentialsSnafu.into_error("credentials hold characters not allowed in an HTTP header".into())
}

/// Encode query parameters in SigV4's canonical form, which is also how they
/// are sent: each name and value percent-encoded, pairs sorted.
fn encode_query(params: &[(&str, String)]) -> String {
	let mut pairs: Vec<(String, String)> = params
		.iter()
		.map(|(name, value)| (sigv4::uri_encode(name), sigv4::uri_encode(value)))
		.collect();
	pairs.sort();
	pairs
		.iter()
		.map(|(name, value)| format!("{name}={value}"))
		.collect::<Vec<_>>()
		.join("&")
}

/// The `Authorization` header value signing every header in `headers`.
#[expect(clippy::too_many_arguments, reason = "the parts of a SigV4 request")]
fn authorization(
	credentials: &Credentials,
	region: &str,
	amz_date: &str,
	method: &str,
	canonical_uri: &str,
	canonical_query: &str,
	headers: &[(String, String)],
	payload_hash: &str,
) -> String {
	let date_stamp = &amz_date[..8];
	let scope = sigv4::scope(date_stamp, region, SERVICE);
	let (canonical_headers, signed_headers) = sigv4::canonical_headers(headers);
	let canonical_request = sigv4::canonical_request(
		method,
		canonical_uri,
		canonical_query,
		&canonical_headers,
		&signed_headers,
		payload_hash,
	);
	let string_to_sign = sigv4::string_to_sign(amz_date, &scope, &canonical_request);
	let key = sigv4::signing_key(&credentials.secret_key, date_stamp, region, SERVICE);
	format!(
		"AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={}",
		credentials.access_key,
		sigv4::signature(&key, &string_to_sign)
	)
}

fn object_meta(status: StatusCode, headers: &HeaderMap) -> Result<ObjectMeta, Error> {
	let text = |name: &str| {
		headers
			.get(name)
			.and_then(|value| value.to_str().ok())
			.map(str::trim)
	};
	let size = text(CONTENT_LENGTH.as_str())
		.and_then(|value| value.parse().ok())
		.ok_or_else(|| Error::malformed(status, "no valid Content-Length"))?;
	let last_modified = text(LAST_MODIFIED.as_str())
		.and_then(|value| rfc2822::DateTimeParser::new().parse_timestamp(value).ok())
		.ok_or_else(|| Error::malformed(status, "no valid Last-Modified"))?;
	let checksums = headers
		.iter()
		.filter_map(|(name, value)| {
			let id: KeyId = name
				.as_str()
				.strip_prefix(CHECKSUM_META_PREFIX)?
				.parse()
				.ok()?;
			Some((id, value.to_str().ok()?.trim().to_ascii_lowercase()))
		})
		.collect();
	Ok(ObjectMeta {
		size,
		last_modified,
		checksums,
	})
}

/// A success response's body, bounded as an error body is.
async fn bounded_body(response: Response<Incoming>) -> Result<Bytes, Error> {
	Ok(Limited::new(response.into_body(), ERROR_BODY_LIMIT)
		.collect()
		.await
		.context(TransportSnafu)?
		.to_bytes())
}

/// A store failure from a non-success response, parsing its error body.
async fn store_error(response: Response<Incoming>) -> Error {
	let status = response.status();
	let body = Limited::new(response.into_body(), ERROR_BODY_LIMIT)
		.collect()
		.await
		.map(|collected| collected.to_bytes())
		.unwrap_or_default();
	Error::from_response(status, &body)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::proxy::StaticCredentialProvider;

	const ACCESS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
	const SECRET_KEY: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
	const SESSION_TOKEN: &str = "FQoGZXIvYXdzEXAMPLETOKEN";

	fn credentials(session_token: Option<&str>) -> Credentials {
		Credentials {
			access_key: ACCESS_KEY.into(),
			secret_key: SECRET_KEY.into(),
			session_token: session_token.map(str::to_string),
		}
	}

	fn destination(endpoint: &str) -> Destination {
		Destination {
			bucket: "examplebucket".into(),
			prefix: "wal".into(),
			region: "us-east-1".into(),
			endpoint: endpoint.into(),
			host: "s3.amazonaws.com".into(),
		}
	}

	fn client(endpoint: &str) -> Result<Client, SetupError> {
		Client::new(
			destination(endpoint),
			Arc::new(StaticCredentialProvider(credentials(Some(SESSION_TOKEN)))),
		)
	}

	fn pairs(headers: &[(&str, &str)]) -> Vec<(String, String)> {
		headers
			.iter()
			.map(|(name, value)| (name.to_string(), value.to_string()))
			.collect()
	}

	fn signature_of(authorization: &str) -> &str {
		authorization.rsplit_once("Signature=").unwrap().1
	}

	/// AWS S3 SigV4 documentation, "Example: GET Object".
	#[test]
	fn aws_get_object_vector() {
		let auth = authorization(
			&credentials(None),
			"us-east-1",
			"20130524T000000Z",
			"GET",
			&sigv4::canonical_uri("/test.txt"),
			"",
			&pairs(&[
				("host", "examplebucket.s3.amazonaws.com"),
				("range", "bytes=0-9"),
				("x-amz-content-sha256", sigv4::EMPTY_SHA256),
				("x-amz-date", "20130524T000000Z"),
			]),
			sigv4::EMPTY_SHA256,
		);
		assert_eq!(
			auth,
			"AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
			 SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
			 Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
		);
	}

	/// AWS S3 SigV4 documentation, "Example: PUT Object".
	#[test]
	fn aws_put_object_vector() {
		let payload_hash = "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072";
		let auth = authorization(
			&credentials(None),
			"us-east-1",
			"20130524T000000Z",
			"PUT",
			&sigv4::canonical_uri("/test$file.text"),
			"",
			&pairs(&[
				("date", "Fri, 24 May 2013 00:00:00 GMT"),
				("host", "examplebucket.s3.amazonaws.com"),
				("x-amz-content-sha256", payload_hash),
				("x-amz-date", "20130524T000000Z"),
				("x-amz-storage-class", "REDUCED_REDUNDANCY"),
			]),
			payload_hash,
		);
		assert_eq!(
			signature_of(&auth),
			"98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
		);
	}

	/// AWS S3 SigV4 documentation, "Example: GET Bucket (List Objects)".
	#[test]
	fn aws_list_objects_vector() {
		let auth = authorization(
			&credentials(None),
			"us-east-1",
			"20130524T000000Z",
			"GET",
			"/",
			&encode_query(&[("prefix", "J".into()), ("max-keys", "2".into())]),
			&pairs(&[
				("host", "examplebucket.s3.amazonaws.com"),
				("x-amz-content-sha256", sigv4::EMPTY_SHA256),
				("x-amz-date", "20130524T000000Z"),
			]),
			sigv4::EMPTY_SHA256,
		);
		assert_eq!(
			signature_of(&auth),
			"34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
		);
	}

	const KEY_ID: &str = "22e8664c721457ba";

	fn built_create(client: &Client, credentials: &Credentials) -> Request<ReqBody> {
		let checksums = [(KEY_ID.parse().unwrap(), "01".repeat(32))].into();
		let call = create_call("wal/db/wals/a b+c%é.zst.age", &checksums);
		client
			.build(call, credentials, "2026-11-30T01:02:03Z".parse().unwrap())
			.unwrap()
	}

	#[test]
	fn create_signs_every_header_it_sends() {
		let client = client("https://10.0.0.5:9443").unwrap();
		let request = built_create(&client, &credentials(Some(SESSION_TOKEN)));
		let headers = request.headers();

		assert_eq!(request.method(), Method::POST);
		assert_eq!(
			request.uri(),
			"https://10.0.0.5:9443/examplebucket/wal/db/wals/a%20b%2Bc%25%C3%A9.zst.age?uploads="
		);
		assert_eq!(headers["host"], "s3.amazonaws.com");
		assert_eq!(headers["x-amz-date"], "20261130T010203Z");
		assert_eq!(headers["x-amz-checksum-algorithm"], "SHA256");
		assert_eq!(
			headers[format!("{CHECKSUM_META_PREFIX}{KEY_ID}").as_str()],
			"01".repeat(32)
		);
		assert_eq!(headers[SECURITY_TOKEN], SESSION_TOKEN);

		let auth = headers[AUTHORIZATION].to_str().unwrap();
		assert!(auth.starts_with(
			"AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20261130/us-east-1/s3/aws4_request, \
			 SignedHeaders=host;x-amz-checksum-algorithm;x-amz-content-sha256;x-amz-date;\
			 x-amz-meta-checksum-22e8664c721457ba;x-amz-security-token, \
			 Signature="
		));
		let again = built_create(&client, &credentials(Some(SESSION_TOKEN)));
		assert_eq!(auth, again.headers()[AUTHORIZATION]);
	}

	#[test]
	fn part_carries_its_checksum() {
		let client = client("https://s3.amazonaws.com").unwrap();
		let sha256: [u8; 32] = Sha256::digest(b"abc").into();
		let call = part_call("k", "up/load=", 3, Bytes::from_static(b"abc"), sha256);
		let request = client
			.build(call, &credentials(None), Timestamp::UNIX_EPOCH)
			.unwrap();
		let headers = request.headers();
		assert_eq!(
			request.uri(),
			"https://s3.amazonaws.com/examplebucket/k?partNumber=3&uploadId=up%2Fload%3D"
		);
		assert_eq!(headers["content-length"], "3");
		assert_eq!(headers["x-amz-content-sha256"], hex::encode(sha256));
		assert_eq!(
			headers["x-amz-checksum-sha256"],
			BASE64.encode(sha256).as_str()
		);
	}

	#[test]
	fn token_is_signed_only_when_present() {
		let client = client("https://s3.amazonaws.com").unwrap();
		let request = built_create(&client, &credentials(None));
		assert!(!request.headers().contains_key(SECURITY_TOKEN));
		let auth = request.headers()[AUTHORIZATION].to_str().unwrap();
		assert!(!auth.contains(SECURITY_TOKEN), "{auth}");
	}

	#[test]
	fn list_query_is_encoded_and_sorted() {
		let client = client("http://127.0.0.1:9000/").unwrap();
		let mut call = Call::new(Method::GET, None);
		call.query.push(("list-type", "2".into()));
		call.query.push(("prefix", "wal/db & co/".into()));
		call.query.push(("delimiter", "/".into()));
		call.query.push(("continuation-token", "a+b/c=".into()));
		let request = client
			.build(call, &credentials(None), Timestamp::UNIX_EPOCH)
			.unwrap();
		assert_eq!(
			request.uri(),
			"http://127.0.0.1:9000/examplebucket?continuation-token=a%2Bb%2Fc%3D&delimiter=%2F\
			 &list-type=2&prefix=wal%2Fdb%20%26%20co%2F"
		);
	}

	#[test]
	fn rejects_bad_endpoints_and_hosts() {
		for endpoint in [
			"s3.amazonaws.com",
			"ftp://s3.amazonaws.com",
			"https://s3.amazonaws.com/bucket",
			"https://s3.amazonaws.com/?x=1",
			"not a url",
		] {
			assert!(
				matches!(client(endpoint), Err(SetupError::Endpoint { .. })),
				"{endpoint}"
			);
		}
		let mut bad_host = destination("https://s3.amazonaws.com");
		bad_host.host = "bad\nhost".into();
		assert!(matches!(
			Client::new(
				bad_host,
				Arc::new(StaticCredentialProvider(credentials(None)))
			),
			Err(SetupError::Host { .. })
		));
	}

	#[tokio::test]
	async fn a_store_that_stops_answering_is_a_transport_failure() {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let endpoint = format!("http://{}", listener.local_addr().unwrap());
		let silent = tokio::spawn(async move {
			let (_stream, _) = listener.accept().await.unwrap();
			std::future::pending::<()>().await;
		});
		let client = Client::with_stall_timeout(
			destination(&endpoint),
			Arc::new(StaticCredentialProvider(credentials(None))),
			Duration::from_millis(200),
		)
		.unwrap();
		let result = tokio::time::timeout(Duration::from_secs(10), client.head("k"))
			.await
			.expect("the stall timeout ends the request");
		assert!(matches!(result, Err(Error::Transport { .. })), "{result:?}");
		silent.abort();
	}

	#[test]
	fn unsendable_token_is_a_credentials_failure() {
		let client = client("https://s3.amazonaws.com").unwrap();
		let call = Call::new(Method::HEAD, Some("k"));
		let err = client
			.build(
				call,
				&credentials(Some("bad\ntoken")),
				Timestamp::UNIX_EPOCH,
			)
			.unwrap_err();
		assert!(matches!(err, Error::Credentials { .. }), "{err:?}");
	}

	#[test]
	fn parses_object_metadata() {
		let mut headers = HeaderMap::new();
		headers.insert(CONTENT_LENGTH, HeaderValue::from_static("1234"));
		headers.insert(
			LAST_MODIFIED,
			HeaderValue::from_static("Mon, 30 Nov 2026 03:04:05 GMT"),
		);
		headers.insert(
			HeaderName::from_static("x-amz-meta-checksum-22e8664c721457ba"),
			HeaderValue::from_static("00FF"),
		);
		headers.insert(
			HeaderName::from_static("x-amz-meta-checksum-0123456789abcdef"),
			HeaderValue::from_static("ab"),
		);
		headers.insert(
			HeaderName::from_static("x-amz-meta-checksum-not-a-key-id"),
			HeaderValue::from_static("cd"),
		);
		headers.insert(
			HeaderName::from_static("x-amz-meta-uncompressed-sha256"),
			HeaderValue::from_static("ef"),
		);
		assert_eq!(
			object_meta(StatusCode::OK, &headers).unwrap(),
			ObjectMeta {
				size: 1234,
				last_modified: "2026-11-30T03:04:05Z".parse().unwrap(),
				checksums: [
					(KEY_ID.parse().unwrap(), "00ff".into()),
					("0123456789abcdef".parse().unwrap(), "ab".into()),
				]
				.into(),
			}
		);

		headers.remove(LAST_MODIFIED);
		assert!(matches!(
			object_meta(StatusCode::OK, &headers),
			Err(Error::Store { code: None, .. })
		));
	}

	#[test]
	fn debug_output_carries_no_key_material() {
		let client = client("https://s3.amazonaws.com").unwrap();
		let errors = [
			CredentialsSnafu.into_error("provider failed".into()),
			Error::transport("connection reset"),
			Error::from_response(
				StatusCode::FORBIDDEN,
				b"<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>",
			),
			unsendable_credentials(),
		];
		let mut shown = format!("{client:?}");
		for err in &errors {
			shown.push_str(&format!("{err:?} {err}"));
		}
		for secret in [ACCESS_KEY, SECRET_KEY, SESSION_TOKEN] {
			assert!(!shown.contains(secret), "{secret} in {shown}");
		}
	}
}
