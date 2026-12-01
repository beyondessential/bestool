//! Whether the machine's trust store still trusts a distrusted root CA.
//!
//! spec: CHK-DTR

use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::check::Check;

const NAME: &str = "distrusted_roots";

/// What the details call the store read.
const STORE: &str = "host trust store";

/// A root certificate authority no trust store should carry.
#[derive(Debug, PartialEq, Eq)]
pub struct DistrustedRoot {
	pub name: &'static str,
	/// SHA-256 of the certificate's DER, upper-case hex with colons, the form
	/// Node.js prints.
	pub fingerprint: &'static str,
}

// spec: CHK-DTR#distrusted-roots
pub const DISTRUSTED_ROOTS: &[DistrustedRoot] = &[DistrustedRoot {
	name: "emSign ECC Root CA - G3",
	fingerprint: "86:A1:EC:BA:08:9C:4A:8D:3B:BE:27:34:C6:12:BA:34:1D:81:3E:04:3C:F9:E8:A8:62:CD:5C:57:A3:6B:BE:6B",
}];

/// What the host's trust store held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
	/// It was read, and trusts these distrusted roots, which may be none.
	Trusts(Vec<&'static DistrustedRoot>),
	/// It was read, and holds no certificates at all.
	Empty,
	/// It could not be read, for this reason.
	Unreadable(String),
}

pub fn run() -> Check {
	grade(&gather())
}

pub fn gather() -> Reading {
	host_trusted()
}

/// Windows fetches roots from its root program as they are needed, so absence
/// from the local root store says nothing; only the untrusted store does.
#[cfg(windows)]
fn host_trusted() -> Reading {
	let store = match schannel::cert_store::CertStore::open_local_machine("Disallowed") {
		Ok(store) => store,
		Err(err) => {
			return Reading::Unreadable(format!(
				"could not open the untrusted certificates store: {err}"
			));
		}
	};
	let untrusted: Vec<String> = store
		.certs()
		.map(|cert| fingerprint_of(cert.to_der()))
		.collect();
	Reading::Trusts(
		DISTRUSTED_ROOTS
			.iter()
			.filter(|root| !untrusted.iter().any(|fp| fp == root.fingerprint))
			.collect(),
	)
}

#[cfg(not(windows))]
fn host_trusted() -> Reading {
	let result = rustls_native_certs::load_native_certs();
	let fingerprints: Vec<String> = result
		.certs
		.iter()
		.map(|cert| fingerprint_of(cert))
		.collect();
	let errors: Vec<String> = result.errors.iter().map(ToString::to_string).collect();
	store_outcome(&fingerprints, &errors)
}

/// A distrusted root found is trusted whatever else failed to load; otherwise a
/// store that loaded with errors was not fully read, and one that loaded
/// cleanly with nothing in it is empty.
// spec: CHK-DTR#the-hosts-trust-store
#[cfg(any(not(windows), test))]
fn store_outcome(fingerprints: &[String], errors: &[String]) -> Reading {
	let trusted = trusted_among(fingerprints);
	if !trusted.is_empty() {
		return Reading::Trusts(trusted);
	}
	if !errors.is_empty() {
		return Reading::Unreadable(format!(
			"could not fully load the trust store: {}",
			errors.join("; ")
		));
	}
	if fingerprints.is_empty() {
		return Reading::Empty;
	}
	Reading::Trusts(trusted)
}

fn fingerprint_of(der: &[u8]) -> String {
	Sha256::digest(der)
		.iter()
		.map(|byte| format!("{byte:02X}"))
		.collect::<Vec<_>>()
		.join(":")
}

#[cfg(any(not(windows), test))]
fn trusted_among(fingerprints: &[String]) -> Vec<&'static DistrustedRoot> {
	DISTRUSTED_ROOTS
		.iter()
		.filter(|root| {
			fingerprints
				.iter()
				.any(|fp| fp.eq_ignore_ascii_case(root.fingerprint))
		})
		.collect()
}

// spec: CHK-DTR#outcome
pub fn grade(reading: &Reading) -> Check {
	let store = match reading {
		Reading::Trusts(roots) => {
			json!({ "trusts": roots.iter().map(|root| root.name).collect::<Vec<_>>() })
		}
		Reading::Empty => json!({ "trusts": [], "empty": true }),
		Reading::Unreadable(err) => json!({ "unreadable": err }),
	};
	let details = Map::from_iter([(
		"stores".to_string(),
		Value::Object(Map::from_iter([(STORE.to_string(), store)])),
	)]);

	match reading {
		Reading::Trusts(roots) if !roots.is_empty() => Check::fail(
			NAME,
			"distrusted root CA trusted",
			roots
				.iter()
				.map(|root| format!("{} trusted by {STORE}", root.name))
				.collect::<Vec<_>>()
				.join("; "),
		),
		Reading::Trusts(_) => Check::pass(NAME, "no distrusted root CA trusted"),
		Reading::Empty => Check::warning(
			NAME,
			"trust store empty",
			format!("the {STORE} holds no certificates, so TLS verification fails"),
		),
		Reading::Unreadable(err) => Check::broken(
			NAME,
			"trust store unreadable",
			format!("could not read {STORE}: {err}"),
		),
	}
	.with_details(details)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::check::CheckStatus;

	const G3: &DistrustedRoot = &DISTRUSTED_ROOTS[0];

	#[test]
	fn fingerprints_match_node_format() {
		assert_eq!(
			fingerprint_of(b"abc"),
			"BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"
		);
	}

	#[test]
	fn finds_distrusted_root_among_fingerprints() {
		let fingerprints = vec!["00:11".to_string(), G3.fingerprint.to_ascii_lowercase()];
		assert_eq!(trusted_among(&fingerprints), vec![G3]);
		assert!(trusted_among(&["00:11".to_string()]).is_empty());
	}

	/// emSign ECC Root CA - G3, as Node.js ships it.
	const G3_PEM: &str = "-----BEGIN CERTIFICATE-----
MIICTjCCAdOgAwIBAgIKPPYHqWhwDtqLhDAKBggqhkjOPQQDAzBrMQswCQYDVQQGEwJJTjET
MBEGA1UECxMKZW1TaWduIFBLSTElMCMGA1UEChMcZU11ZGhyYSBUZWNobm9sb2dpZXMgTGlt
aXRlZDEgMB4GA1UEAxMXZW1TaWduIEVDQyBSb290IENBIC0gRzMwHhcNMTgwMjE4MTgzMDAw
WhcNNDMwMjE4MTgzMDAwWjBrMQswCQYDVQQGEwJJTjETMBEGA1UECxMKZW1TaWduIFBLSTEl
MCMGA1UEChMcZU11ZGhyYSBUZWNobm9sb2dpZXMgTGltaXRlZDEgMB4GA1UEAxMXZW1TaWdu
IEVDQyBSb290IENBIC0gRzMwdjAQBgcqhkjOPQIBBgUrgQQAIgNiAAQjpQy4LRL1KPOxst3i
AhKAnjlfSU2fySU0WXTsuwYc58Byr+iuL+FBVIcUqEqy6HyC5ltqtdyzdc6LBtCGI79G1Y4P
PwT01xySfvalY8L1X44uT6EYGQIrMgqCZH0Wk9GjQjBAMB0GA1UdDgQWBBR8XQKEE9TMipuB
zhccLikenEhjQjAOBgNVHQ8BAf8EBAMCAQYwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQD
AwNpADBmAjEAvvNhzwIQHWSVB7gYboiFBS+DCBeQyh+KTOgNG3qxrdWBCUfvO6wIBHxcmbHt
RwfSAjEAnbpV/KlK6O3t5nYBQnvI+GDZjVGLVTv7jHvrZQnD+JbNR6iC8hZVdyR+EhCVBCyj
-----END CERTIFICATE-----
";

	#[test]
	fn fingerprint_is_that_of_the_certificate() {
		let (_, pem) = x509_parser::pem::parse_x509_pem(G3_PEM.as_bytes()).unwrap();
		let cert = pem.parse_x509().unwrap();
		assert_eq!(
			cert.subject().to_string(),
			"C=IN, OU=emSign PKI, O=eMudhra Technologies Limited, CN=emSign ECC Root CA - G3"
		);
		assert_eq!(fingerprint_of(&pem.contents), G3.fingerprint);
	}

	#[test]
	fn load_errors_are_not_a_clean_read_and_emptiness_is_its_own() {
		let other = vec!["00:11".to_string()];
		let with_g3 = vec!["00:11".to_string(), G3.fingerprint.to_string()];
		let errors = vec!["unreadable file".to_string()];

		assert_eq!(store_outcome(&with_g3, &errors), Reading::Trusts(vec![G3]));
		assert!(matches!(
			store_outcome(&other, &errors),
			Reading::Unreadable(_)
		));
		assert_eq!(store_outcome(&[], &[]), Reading::Empty);
		assert!(matches!(
			&store_outcome(&[], &errors),
			Reading::Unreadable(_)
		));
		assert_eq!(store_outcome(&other, &[]), Reading::Trusts(vec![]));
	}

	#[test]
	fn fails_naming_each_trusted_root() {
		let check = grade(&Reading::Trusts(vec![G3]));
		assert!(matches!(
			check.status,
			CheckStatus::Fail(reason)
				if reason == "emSign ECC Root CA - G3 trusted by host trust store"
		));
		assert_eq!(
			check.details["stores"][STORE]["trusts"],
			json!(["emSign ECC Root CA - G3"])
		);
	}

	#[test]
	fn an_unreadable_store_is_broken() {
		let check = grade(&Reading::Unreadable("permission denied".into()));
		assert!(matches!(check.status, CheckStatus::Broken(_)));
		assert_eq!(
			check.details["stores"][STORE]["unreadable"],
			"permission denied"
		);
	}

	#[test]
	fn an_empty_store_warns() {
		let check = grade(&Reading::Empty);
		assert!(
			matches!(check.status, CheckStatus::Warning(_)),
			"{:?}",
			check.status
		);
		assert_eq!(check.details["stores"][STORE]["empty"], true);
	}

	#[test]
	fn passes_when_nothing_trusts() {
		assert!(matches!(
			grade(&Reading::Trusts(vec![])).status,
			CheckStatus::Pass
		));
	}
}
