//! ListObjectsV2 responses.

// spec: WAL

use std::str::Utf8Error;

use jiff::Timestamp;
use serde::Deserialize;
use snafu::{ResultExt as _, Snafu};

/// Every object under a prefix, and the common prefixes when listed with a
/// delimiter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
	pub objects: Vec<ListedObject>,
	/// Key prefixes ending in the delimiter, each with the listed prefix in front.
	pub common_prefixes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedObject {
	pub key: String,
	pub size: u64,
	pub last_modified: Timestamp,
}

/// One page of a listing, with the token for the next page when truncated.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Page {
	pub listing: Listing,
	pub next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListBucketResult {
	#[serde(default)]
	is_truncated: bool,
	next_continuation_token: Option<String>,
	#[serde(default)]
	contents: Vec<Contents>,
	#[serde(default)]
	common_prefixes: Vec<CommonPrefix>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Contents {
	key: String,
	size: u64,
	last_modified: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CommonPrefix {
	prefix: String,
}

/// Why a listing page does not parse.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("listing is not UTF-8"))]
	DecodeUtf8 { source: Utf8Error },
	#[snafu(display("listing does not parse"))]
	ParseXml { source: quick_xml::DeError },
	#[snafu(display("LastModified {value:?} of {key:?}"))]
	ParseLastModified {
		key: String,
		value: String,
		source: jiff::Error,
	},
	#[snafu(display("truncated listing without a continuation token"))]
	MissingContinuationToken,
}

/// Parse a `ListBucketResult` page.
pub(super) fn parse_page(body: &[u8]) -> Result<Page, Error> {
	let text = std::str::from_utf8(body).context(DecodeUtf8Snafu)?;
	let result: ListBucketResult = quick_xml::de::from_str(text).context(ParseXmlSnafu)?;

	let objects = result
		.contents
		.into_iter()
		.map(|contents| {
			let last_modified =
				contents
					.last_modified
					.parse()
					.with_context(|_| ParseLastModifiedSnafu {
						key: &contents.key,
						value: &contents.last_modified,
					})?;
			Ok(ListedObject {
				key: contents.key,
				size: contents.size,
				last_modified,
			})
		})
		.collect::<Result<_, Error>>()?;

	let next = match (result.is_truncated, result.next_continuation_token) {
		(false, _) => None,
		(true, Some(token)) if !token.is_empty() => Some(token),
		(true, _) => return MissingContinuationTokenSnafu.fail(),
	};

	Ok(Page {
		listing: Listing {
			objects,
			common_prefixes: result
				.common_prefixes
				.into_iter()
				.map(|common| common.prefix)
				.collect(),
		},
		next,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_truncated_page() {
		let body = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>bucket</Name>
  <Prefix>wal/db/wals/</Prefix>
  <NextContinuationToken>1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=</NextContinuationToken>
  <KeyCount>2</KeyCount>
  <MaxKeys>2</MaxKeys>
  <IsTruncated>true</IsTruncated>
  <Contents>
    <Key>wal/db/wals/0000000100000000/000000010000000000000001.zst</Key>
    <LastModified>2026-11-30T03:04:05.000Z</LastModified>
    <ETag>&quot;7e9c6b4a&quot;</ETag>
    <Size>1234</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
  <Contents>
    <Key>wal/db/wals/00000002.history</Key>
    <LastModified>2026-11-30T03:04:06.500Z</LastModified>
    <ETag>&quot;0a1b&quot;</ETag>
    <Size>42</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
</ListBucketResult>"#;
		let page = parse_page(body).unwrap();
		assert_eq!(
			page.next.as_deref(),
			Some("1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=")
		);
		assert_eq!(
			page.listing.objects,
			vec![
				ListedObject {
					key: "wal/db/wals/0000000100000000/000000010000000000000001.zst".into(),
					size: 1234,
					last_modified: "2026-11-30T03:04:05Z".parse().unwrap(),
				},
				ListedObject {
					key: "wal/db/wals/00000002.history".into(),
					size: 42,
					last_modified: "2026-11-30T03:04:06.5Z".parse().unwrap(),
				},
			]
		);
		assert!(page.listing.common_prefixes.is_empty());
	}

	#[test]
	fn parses_common_prefixes_on_last_page() {
		let body = br#"<ListBucketResult>
  <Name>bucket</Name>
  <Prefix>wal/</Prefix>
  <Delimiter>/</Delimiter>
  <KeyCount>2</KeyCount>
  <IsTruncated>false</IsTruncated>
  <CommonPrefixes><Prefix>wal/db-a/</Prefix></CommonPrefixes>
  <CommonPrefixes><Prefix>wal/db &amp; b/</Prefix></CommonPrefixes>
</ListBucketResult>"#;
		let page = parse_page(body).unwrap();
		assert_eq!(page.next, None);
		assert!(page.listing.objects.is_empty());
		assert_eq!(
			page.listing.common_prefixes,
			vec!["wal/db-a/".to_string(), "wal/db & b/".to_string()]
		);
	}

	#[test]
	fn parses_empty_listing() {
		let body = br#"<ListBucketResult><Name>bucket</Name><Prefix>none/</Prefix><KeyCount>0</KeyCount><IsTruncated>false</IsTruncated></ListBucketResult>"#;
		assert_eq!(
			parse_page(body).unwrap(),
			Page {
				listing: Listing::default(),
				next: None
			}
		);
	}

	#[test]
	fn refuses_truncation_without_token() {
		let body = br#"<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>"#;
		assert!(matches!(
			parse_page(body),
			Err(Error::MissingContinuationToken)
		));
	}

	#[test]
	fn refuses_bad_timestamp_and_garbage() {
		let body = br#"<ListBucketResult><IsTruncated>false</IsTruncated>
<Contents><Key>k</Key><LastModified>yesterday</LastModified><Size>1</Size></Contents>
</ListBucketResult>"#;
		assert!(matches!(
			parse_page(body),
			Err(Error::ParseLastModified { key, value, .. }) if key == "k" && value == "yesterday"
		));
		assert!(matches!(
			parse_page(b"not xml at all"),
			Err(Error::ParseXml { .. })
		));
		assert!(matches!(
			parse_page(b"\xff\xfe"),
			Err(Error::DecodeUtf8 { .. })
		));
	}
}
