//! Multipart upload request and response bodies.

// spec: WAL

use std::{fmt::Write as _, str::Utf8Error};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use quick_xml::{Reader, escape::escape, events::Event};
use serde::Deserialize;
use snafu::{ResultExt as _, Snafu};

/// A part of a multipart upload that the store has taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedPart {
	/// From 1, in upload order.
	pub number: u32,
	/// The part's ETag as the store returned it, quotes included.
	pub etag: String,
	/// SHA-256 of the part, which the store verified.
	pub sha256: [u8; 32],
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InitiateMultipartUploadResult {
	upload_id: String,
}

/// Why a response body does not parse.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("response is not UTF-8"))]
	DecodeUtf8 { source: Utf8Error },
	#[snafu(display("response does not parse"))]
	ParseXml { source: quick_xml::DeError },
	#[snafu(display("empty upload id"))]
	EmptyUploadId,
}

/// The upload id from an `InitiateMultipartUploadResult`.
pub(super) fn parse_initiated(body: &[u8]) -> Result<String, Error> {
	let text = std::str::from_utf8(body).context(DecodeUtf8Snafu)?;
	let result: InitiateMultipartUploadResult =
		quick_xml::de::from_str(text).context(ParseXmlSnafu)?;
	if result.upload_id.is_empty() {
		return EmptyUploadIdSnafu.fail();
	}
	Ok(result.upload_id)
}

/// The `CompleteMultipartUpload` request body listing `parts`.
pub(super) fn complete_body(parts: &[UploadedPart]) -> String {
	let mut body = String::from(
		r#"<CompleteMultipartUpload xmlns="http://s3.amazonaws.com/doc/2006-03-01/">"#,
	);
	for part in parts {
		write!(
			body,
			"<Part><ChecksumSHA256>{}</ChecksumSHA256><ETag>{}</ETag><PartNumber>{}</PartNumber></Part>",
			BASE64.encode(part.sha256),
			escape(part.etag.as_str()),
			part.number,
		)
		.expect("writing to a String does not fail");
	}
	body.push_str("</CompleteMultipartUpload>");
	body
}

/// Whether a success response's body is an error document, as S3 sends when a
/// `CompleteMultipartUpload` fails after it has started answering.
pub(super) fn is_error_document(body: &[u8]) -> bool {
	let mut reader = Reader::from_reader(body);
	let mut buf = Vec::new();
	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(start)) => return start.local_name().as_ref() == b"Error",
			Ok(Event::Eof) | Err(_) => return false,
			Ok(_) => buf.clear(),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_the_upload_id() {
		let body = br#"<?xml version="1.0" encoding="UTF-8"?>
<InitiateMultipartUploadResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Bucket>bucket</Bucket>
  <Key>wal/db/wals/0000000100000000/000000010000000000000001.zst.age</Key>
  <UploadId>VXBsb2FkIElEIGZvciA2aWWpbmcncyBteS1tb3ZpZS5tMnRzIHVwbG9hZA</UploadId>
</InitiateMultipartUploadResult>"#;
		assert_eq!(
			parse_initiated(body).unwrap(),
			"VXBsb2FkIElEIGZvciA2aWWpbmcncyBteS1tb3ZpZS5tMnRzIHVwbG9hZA"
		);
		assert!(parse_initiated(b"<InitiateMultipartUploadResult><UploadId></UploadId></InitiateMultipartUploadResult>").is_err());
		assert!(parse_initiated(b"<Error><Code>AccessDenied</Code></Error>").is_err());
	}

	#[test]
	fn completes_with_every_part_in_order() {
		let parts = [
			UploadedPart {
				number: 1,
				etag: "\"a54357aff0632cce46d942af68356b38\"".into(),
				sha256: [0; 32],
			},
			UploadedPart {
				number: 2,
				etag: "\"0c78aef83f66abc1fa1e8477f296d394\"".into(),
				sha256: [0xff; 32],
			},
		];
		assert_eq!(
			complete_body(&parts),
			concat!(
				r#"<CompleteMultipartUpload xmlns="http://s3.amazonaws.com/doc/2006-03-01/">"#,
				"<Part><ChecksumSHA256>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=</ChecksumSHA256>",
				"<ETag>&quot;a54357aff0632cce46d942af68356b38&quot;</ETag><PartNumber>1</PartNumber></Part>",
				"<Part><ChecksumSHA256>//////////////////////////////////////////8=</ChecksumSHA256>",
				"<ETag>&quot;0c78aef83f66abc1fa1e8477f296d394&quot;</ETag><PartNumber>2</PartNumber></Part>",
				"</CompleteMultipartUpload>",
			)
		);
	}

	#[test]
	fn tells_error_documents_apart() {
		assert!(is_error_document(
			br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>InternalError</Code><Message>We encountered an internal error.</Message></Error>"#
		));
		assert!(!is_error_document(
			br#"<?xml version="1.0" encoding="UTF-8"?>
<CompleteMultipartUploadResult><ETag>"3858f62230ac3c915f300c664312c11f-9"</ETag></CompleteMultipartUploadResult>"#
		));
		assert!(!is_error_document(b""));
	}
}
