//! The three ways a request to the store fails.

// spec: WAL

use std::fmt::Display;

use hyper::StatusCode;
use serde::Deserialize;
use snafu::Snafu;

use crate::proxy::BoxError;

/// A request to the store that failed.
///
/// Not found and a failed precondition are results of the operations that
/// can meet them, not errors.
#[derive(Debug, Snafu)]
#[non_exhaustive]
#[snafu(visibility(pub(super)))]
pub enum Error {
	/// Current credentials could not be obtained or refreshed.
	#[snafu(display("could not obtain credentials for the store"))]
	Credentials { source: BoxError },
	/// The store could not be reached, or the connection failed partway.
	#[snafu(display("could not reach the store, or the connection failed"))]
	Transport { source: BoxError },
	/// The store refused or failed the request.
	#[snafu(display(
		"the store answered {status}{}: {message}",
		code.as_deref().map(|code| format!(" {code}")).unwrap_or_default()
	))]
	Store {
		status: StatusCode,
		/// The S3 error code, such as `AccessDenied`, when the response had one.
		code: Option<String>,
		message: String,
	},
}

impl Error {
	pub(super) fn transport(err: impl Into<BoxError>) -> Self {
		Self::Transport { source: err.into() }
	}

	/// A success status whose response could not be understood.
	pub(super) fn malformed(status: StatusCode, problem: impl Display) -> Self {
		Self::Store {
			status,
			code: None,
			message: format!("malformed response: {problem}"),
		}
	}

	/// A store failure from an S3 error response.
	///
	/// Only `<Code>` and `<Message>` are kept: a signature error's body also
	/// carries the canonical request, which holds the session token.
	pub(super) fn from_response(status: StatusCode, body: &[u8]) -> Self {
		#[derive(Deserialize)]
		#[serde(rename_all = "PascalCase")]
		struct ErrorBody {
			code: Option<String>,
			message: Option<String>,
		}

		let parsed = std::str::from_utf8(body)
			.ok()
			.and_then(|text| quick_xml::de::from_str::<ErrorBody>(text).ok());
		let (code, message) = parsed.map_or((None, None), |body| (body.code, body.message));
		Self::Store {
			status,
			code: code.filter(|code| !code.is_empty()),
			message: message
				.filter(|message| !message.is_empty())
				.unwrap_or_else(|| status.canonical_reason().unwrap_or("").to_string()),
		}
	}

	/// The S3 error code of a store failure.
	pub fn code(&self) -> Option<&str> {
		match self {
			Self::Store { code, .. } => code.as_deref(),
			_ => None,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_s3_error_body() {
		let body = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error>
  <Code>NoSuchKey</Code>
  <Message>The resource you requested does not exist</Message>
  <Resource>/bucket/wals/0000000100000000/000000010000000000000001.zst</Resource>
  <RequestId>4442587FB7D0A2F9</RequestId>
</Error>"#;
		let err = Error::from_response(StatusCode::NOT_FOUND, body);
		let Error::Store {
			status,
			code,
			message,
		} = err
		else {
			panic!("expected a store error");
		};
		assert_eq!(status, StatusCode::NOT_FOUND);
		assert_eq!(code.as_deref(), Some("NoSuchKey"));
		assert_eq!(message, "The resource you requested does not exist");
	}

	#[test]
	fn unparsable_body_falls_back_to_reason() {
		for body in [&b""[..], b"<html>gateway</html>", b"\xff\xfe"] {
			let err = Error::from_response(StatusCode::FORBIDDEN, body);
			assert_eq!(err.code(), None);
			assert_eq!(
				err.to_string(),
				"the store answered 403 Forbidden: Forbidden"
			);
		}
	}

	#[test]
	fn signature_error_keeps_only_code_and_message() {
		let body = br#"<Error>
  <Code>SignatureDoesNotMatch</Code>
  <Message>The request signature we calculated does not match the signature you provided.</Message>
  <AWSAccessKeyId>AKIDLEAKYEXAMPLE</AWSAccessKeyId>
  <StringToSign>AWS4-HMAC-SHA256</StringToSign>
  <CanonicalRequest>x-amz-security-token:SECRETTOKENEXAMPLE</CanonicalRequest>
</Error>"#;
		let err = Error::from_response(StatusCode::FORBIDDEN, body);
		assert_eq!(err.code(), Some("SignatureDoesNotMatch"));
		let shown = format!("{err:?} {err}");
		assert!(!shown.contains("AKIDLEAKYEXAMPLE"), "{shown}");
		assert!(!shown.contains("SECRETTOKENEXAMPLE"), "{shown}");
	}
}
