//! What this server may do with names, as canopy answers it.
//!
//! A server asks rather than remembering, because a grant can be withdrawn at
//! any time. The answer describes a machine hosting exactly one application in
//! its top-level fields, and a machine hosting several — or none — by leaving
//! those empty and listing the applications, each with its own domains, grants
//! and paused state.
//!
//! [`Entitlement`] flattens both forms into one list, so nothing downstream has
//! to know which shape came back. Which application a DNS name belongs to is
//! decided by the caller, from the site Caddy serves it on and from what each
//! entry declares; [`Entitlement::for_type`] then gives that application's
//! entry.
//!
//! spec: NAM

use bes_canopy_api::{
	CanopyHttpError, Error,
	schema::{ApplicationEntitlements, Entitlements, HeldCertificate},
};
use serde::{Deserialize, Serialize};

use crate::certificates::name_within;

/// How canopy refused a certificate request or an address registration.
///
/// Taken from the problem type in the refusal's body, never from the status:
/// canopy answers about the DNS name, the application, and the machine with the
/// same few statuses.
///
/// spec: NAM#how-canopy-resolves-a-request
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefusalKind {
	/// The request resolved to no single application, and is waiting for an
	/// operator to declare the DNS name (`dns-name-undeclared`).
	Undeclared,
	/// An operator has denied the DNS name to this machine (`dns-name-denied`).
	Denied,
	/// Canopy cannot act on the DNS name for a reason on its own side, such as
	/// no zone it manages covering it (`conflict`). The request as made is sound,
	/// and an operator fixing canopy's configuration is what lets it through.
	Conflict,
	/// The request as made is refused: a type mismatch
	/// (`dns-name-type-mismatch`), or a DNS name outside the group's domains
	/// (`name-not-entitled`).
	Other,
}

impl RefusalKind {
	/// Whether the refusal is an operator's to act on rather than a fault on
	/// this host.
	pub fn awaits_operator(self) -> bool {
		matches!(self, Self::Undeclared | Self::Denied)
	}

	pub fn as_str(self) -> &'static str {
		match self {
			Self::Undeclared => "undeclared",
			Self::Denied => "denied",
			Self::Conflict => "conflict",
			Self::Other => "other",
		}
	}
}

/// A refusal canopy gave, with the reason it gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
	pub kind: RefusalKind,
	pub reason: String,
}

impl Refusal {
	/// Read a refusal out of an error from canopy, where canopy answered with
	/// one.
	///
	/// `None` for anything that is not an answer about the DNS name: a transport
	/// failure, a server fault, being asked to slow down, and an answer about the
	/// application or the machine, such as a pause, a missing grant, or an
	/// identity canopy does not accept. Those are the same for every DNS name, so
	/// read as a refusal one would overwrite what canopy last said about all of
	/// them at once.
	///
	/// spec: TLS#undeclared-and-denied-dns-names
	pub fn from_error(err: &Error) -> Option<Self> {
		Self::from_http(err.http()?)
	}

	pub fn from_http(err: &CanopyHttpError) -> Option<Self> {
		if !err.status.is_client_error() {
			return None;
		}
		let kind = match problem_slug(err).as_deref()? {
			"dns-name-undeclared" => RefusalKind::Undeclared,
			"dns-name-denied" => RefusalKind::Denied,
			"conflict" => RefusalKind::Conflict,
			"dns-name-type-mismatch" | "name-not-entitled" => RefusalKind::Other,
			_ => return None,
		};
		let reason = err
			.reason()
			.unwrap_or_else(|| format!("canopy returned {} for {}", err.status, err.path));
		Some(Self { kind, reason })
	}
}

/// Canopy refusing a certificate request because of the key it names, which a
/// new key answers.
///
/// spec: TLS#revocation-and-key-replacement
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRefusal {
	/// The key was revoked for compromise and is never certified again, for
	/// any DNS name (`certificate-key-compromised`).
	Compromised,
	/// A later key's certificate for the same DNS name retired this one
	/// (`certificate-key-retired`). Its certificate stays valid until it runs
	/// out.
	Retired,
}

impl KeyRefusal {
	pub fn from_error(err: &Error) -> Option<Self> {
		let err = err.http()?;
		if !err.status.is_client_error() {
			return None;
		}
		match problem_slug(err).as_deref()? {
			"certificate-key-compromised" => Some(Self::Compromised),
			"certificate-key-retired" => Some(Self::Retired),
			_ => None,
		}
	}
}

/// The last segment of the problem document's `type`, which is
/// `/errors/<slug>`.
fn problem_slug(err: &CanopyHttpError) -> Option<String> {
	problem_slug_of(&err.body)
}

/// [`problem_slug`] for a response body read before it became an error.
pub(crate) fn problem_slug_of(body: &[u8]) -> Option<String> {
	let document: serde_json::Value = serde_json::from_slice(body).ok()?;
	let uri = document.get("type")?.as_str()?;
	uri.trim_end_matches('/')
		.rsplit('/')
		.next()
		.map(str::to_owned)
}

/// One application's entitlement, whichever shape canopy answered in.
#[derive(Clone, Debug)]
pub struct AppEntitlement {
	/// The application type as canopy names it, which is how a reporter
	/// correlates an entry to a workload it runs. `None` on a machine canopy
	/// answered for in its top-level fields, where there is one application and
	/// the answer is about it.
	pub type_slug: Option<String>,
	pub domains: Vec<String>,
	pub may_manage_dns: bool,
	pub may_manage_tls: bool,
	pub paused: bool,
	pub registered_names: Vec<String>,
	pub certificates: Vec<HeldCertificate>,
}

impl AppEntitlement {
	/// Whether this application could act on `name` right now: within its
	/// group's domains, holding the TLS grant, and not paused.
	pub fn may_certify(&self, name: &str) -> bool {
		self.may_manage_tls && !self.paused && self.covers(name)
	}

	/// Whether `name` sits within a domain this application's group controls,
	/// whatever grants it holds.
	pub fn covers(&self, name: &str) -> bool {
		self.domains.iter().any(|domain| name_within(name, domain))
	}

	/// What canopy holds for `name`, where it holds anything.
	pub fn certificate(&self, name: &str) -> Option<&HeldCertificate> {
		self.certificates
			.iter()
			.find(|held| held.name.eq_ignore_ascii_case(name))
	}
}

/// What canopy told this machine it may do, flattened across its applications.
///
/// spec: NAM#machines-hosting-several-applications
#[derive(Clone, Debug, Default)]
pub struct Entitlement {
	pub applications: Vec<AppEntitlement>,
}

impl Entitlement {
	/// Flatten canopy's answer.
	///
	/// The top-level fields are the answer for a machine hosting one
	/// application, and the list is the answer for one hosting several. A
	/// machine hosting none gets neither, and comes back with no applications —
	/// which is an empty answer rather than an error, asking what one may do not
	/// being a privileged act.
	pub fn from_wire(wire: &Entitlements) -> Self {
		if !wire.applications.is_empty() {
			return Self {
				applications: wire.applications.iter().map(from_application).collect(),
			};
		}

		// A machine with no grants and no domains at all is an empty answer, not
		// a single application holding nothing: carrying it as an entry would
		// have a reporter file results against an application that is not there.
		if wire.domains.is_empty()
			&& !wire.may_manage_dns
			&& !wire.may_manage_tls
			&& wire.certificates.is_empty()
			&& wire.registered_names.is_empty()
		{
			return Self::default();
		}

		Self {
			applications: vec![AppEntitlement {
				type_slug: None,
				domains: wire.domains.clone(),
				may_manage_dns: wire.may_manage_dns,
				may_manage_tls: wire.may_manage_tls,
				paused: wire.paused,
				registered_names: wire.registered_names.clone(),
				certificates: wire.certificates.clone(),
			}],
		}
	}

	/// Whether any application holds the TLS grant at all, pause aside.
	///
	/// What a check skips on: a server that may not obtain certificates is not
	/// failing to, it is not trying.
	pub fn holds_tls_grant(&self) -> bool {
		self.applications.iter().any(|app| app.may_manage_tls)
	}

	/// Whether any application may publish DNS records.
	pub fn holds_dns_grant(&self) -> bool {
		self.applications.iter().any(|app| app.may_manage_dns)
	}

	/// Whether every application canopy answered for is paused.
	///
	/// A machine with no applications is not paused: there is nothing to pause.
	pub fn fully_paused(&self) -> bool {
		!self.applications.is_empty() && self.applications.iter().all(|app| app.paused)
	}

	/// Whether `name` sits within some application's domains, grants aside.
	///
	/// What the delivery endpoint declines on: a name outside the domains the
	/// group controls is not this server's to serve.
	pub fn covers(&self, name: &str) -> bool {
		self.applications.iter().any(|app| app.covers(name))
	}

	/// The application matching `type_slug`, for a reporter filing per
	/// application.
	///
	/// A machine canopy answered for in its top-level fields hosts one
	/// application, and that entry is the answer whatever the reporter calls it
	/// — so it matches any type asked for.
	///
	/// spec: TLS#which-dns-names-the-collection-check-grades
	pub fn for_type(&self, type_slug: &str) -> Option<&AppEntitlement> {
		self.applications
			.iter()
			.find(|app| app.type_slug.as_deref() == Some(type_slug))
			.or_else(|| self.applications.iter().find(|app| app.type_slug.is_none()))
	}

	/// Every domain any application on this machine controls.
	pub fn domains(&self) -> Vec<String> {
		let mut out: Vec<String> = self
			.applications
			.iter()
			.flat_map(|app| app.domains.iter().cloned())
			.collect();
		out.sort_unstable();
		out.dedup();
		out
	}

	/// Every name any application has registered addresses for.
	pub fn registered_names(&self) -> Vec<String> {
		let mut out: Vec<String> = self
			.applications
			.iter()
			.flat_map(|app| app.registered_names.iter().cloned())
			.collect();
		out.sort_unstable();
		out.dedup();
		out
	}

	/// What canopy holds for `name`, from whichever application declares it.
	pub fn certificate(&self, name: &str) -> Option<&HeldCertificate> {
		self.applications
			.iter()
			.find_map(|app| app.certificate(name))
	}

	/// Every certificate canopy holds for this machine, across its applications.
	pub fn certificates(&self) -> Vec<&HeldCertificate> {
		self.applications
			.iter()
			.flat_map(|app| app.certificates.iter())
			.collect()
	}
}

fn from_application(app: &ApplicationEntitlements) -> AppEntitlement {
	AppEntitlement {
		type_slug: Some(app.type_.to_string()),
		domains: app.domains.clone(),
		may_manage_dns: app.may_manage_dns,
		may_manage_tls: app.may_manage_tls,
		paused: app.paused,
		registered_names: app.registered_names.clone(),
		certificates: app.certificates.clone(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn refused(status: u16, body: serde_json::Value) -> Error {
		Error::Http(CanopyHttpError {
			status: http::StatusCode::from_u16(status).unwrap(),
			path: "/certificates/request".into(),
			body: serde_json::to_vec(&body).unwrap().into(),
		})
	}

	#[test]
	fn a_refusal_naming_the_key_is_read_from_the_problem_type() {
		let compromised = refused(
			409,
			serde_json::json!({"type": "/errors/certificate-key-compromised"}),
		);
		let retired = refused(
			409,
			serde_json::json!({"type": "/errors/certificate-key-retired"}),
		);
		let undeclared = refused(
			403,
			serde_json::json!({"type": "/errors/dns-name-undeclared"}),
		);
		assert_eq!(
			KeyRefusal::from_error(&compromised),
			Some(KeyRefusal::Compromised)
		);
		assert_eq!(KeyRefusal::from_error(&retired), Some(KeyRefusal::Retired));
		assert_eq!(KeyRefusal::from_error(&undeclared), None);
		// A key refusal is not an answer about the DNS name, so it does not
		// overwrite what canopy last said about it.
		assert_eq!(Refusal::from_error(&retired), None);
	}

	#[test]
	fn the_problem_type_decides_the_kind_not_the_status() {
		let undeclared = refused(
			403,
			serde_json::json!({"type": "/errors/dns-name-undeclared", "title": "needs declaring"}),
		);
		let refusal = Refusal::from_error(&undeclared).unwrap();
		assert_eq!(refusal.kind, RefusalKind::Undeclared);
		assert_eq!(refusal.reason, "needs declaring");

		let denied = refused(
			403,
			serde_json::json!({"type": "/errors/dns-name-denied", "title": "denied"}),
		);
		assert_eq!(
			Refusal::from_error(&denied).unwrap().kind,
			RefusalKind::Denied
		);

		// Also a 403, and an ordinary failure.
		let not_entitled = refused(
			403,
			serde_json::json!({"type": "/errors/name-not-entitled", "title": "no grant"}),
		);
		assert_eq!(
			Refusal::from_error(&not_entitled).unwrap().kind,
			RefusalKind::Other
		);

		let mismatch = refused(
			409,
			serde_json::json!({"type": "/errors/dns-name-type-mismatch", "title": "this machine hosts tamanu-central"}),
		);
		let refusal = Refusal::from_error(&mismatch).unwrap();
		assert_eq!(refusal.kind, RefusalKind::Other);
		assert!(refusal.reason.contains("tamanu-central"));
	}

	#[test]
	fn an_answer_not_about_the_dns_name_is_not_a_refusal() {
		for (status, slug) in [
			(401, "auth-failed"),
			(403, "auth-insufficient-permissions"),
			(403, "auth-tailnet-node-not-permitted"),
			(400, "bad-request"),
			(404, "resource-not-found"),
			(409, "name-management-paused"),
			(412, "device-has-no-server"),
			(429, "rate-limited"),
		] {
			let err = refused(
				status,
				serde_json::json!({"type": format!("/errors/{slug}"), "title": slug}),
			);
			assert_eq!(Refusal::from_error(&err), None, "{status} {slug}");
		}
	}

	#[test]
	fn a_conflict_is_an_answer_about_the_dns_name() {
		let err = refused(
			409,
			serde_json::json!({"type": "/errors/conflict", "title": "no zone covers it"}),
		);
		assert_eq!(
			Refusal::from_error(&err).unwrap().kind,
			RefusalKind::Conflict
		);
	}

	#[test]
	fn a_body_that_is_not_a_problem_document_is_not_a_refusal() {
		let err = Error::Http(CanopyHttpError {
			status: http::StatusCode::FORBIDDEN,
			path: "/certificates/request".into(),
			body: "nope".into(),
		});
		assert_eq!(Refusal::from_error(&err), None);
	}

	#[test]
	fn a_server_fault_is_not_a_refusal() {
		let err = refused(
			500,
			serde_json::json!({"type": "/errors/dns-name-undeclared", "title": "boom"}),
		);
		assert!(Refusal::from_error(&err).is_none());
	}

	fn held(name: &str) -> HeldCertificate {
		HeldCertificate::builder()
			.key_fingerprint("ff".to_string())
			.key_must_be_replaced(false)
			.name(name.to_string())
			.revoked(false)
			.usable(true)
			.build()
	}

	fn flat(domains: &[&str], tls: bool, paused: bool) -> Entitlements {
		Entitlements::builder()
			.applications(vec![])
			.certificates(vec![])
			.domains(domains.iter().map(|d| (*d).to_string()).collect::<Vec<_>>())
			.may_manage_dns(false)
			.may_manage_tls(tls)
			.paused(paused)
			.registered_names(vec![])
			.build()
	}

	fn may(e: &Entitlement, name: &str) -> bool {
		e.applications.iter().any(|app| app.may_certify(name))
	}

	#[test]
	fn a_server_with_no_grants_gets_an_empty_answer_not_an_error() {
		// Asking what one may do is not a privileged act, so nothing about the
		// empty answer reads as a failure — and it carries no application, so
		// nothing files a result against one that is not there.
		let e = Entitlement::from_wire(&flat(&[], false, false));
		assert!(e.applications.is_empty());
		assert!(!e.holds_tls_grant());
		assert!(!may(&e, "app.example.com"));
		assert!(!e.fully_paused());
	}

	#[test]
	fn a_single_application_machine_is_answered_in_the_flat_fields() {
		let e = Entitlement::from_wire(&flat(&["example.com"], true, false));
		assert_eq!(e.applications.len(), 1);
		assert!(may(&e, "app.example.com"));
		assert!(!may(&e, "app.elsewhere.test"));
	}

	#[test]
	fn a_name_outside_the_groups_domains_is_not_acted_on() {
		let e = Entitlement::from_wire(&flat(&["example.com"], true, false));
		assert!(!e.covers("app.elsewhere.test"));
		assert!(!may(&e, "app.elsewhere.test"));
	}

	#[test]
	fn a_paused_server_asks_for_nothing_while_it_is_paused() {
		let e = Entitlement::from_wire(&flat(&["example.com"], true, true));
		assert!(e.fully_paused());
		assert!(!may(&e, "app.example.com"));
		// It still holds the grant, which is what keeps the pause distinct from
		// a withdrawal for anything reading the two apart.
		assert!(e.holds_tls_grant());
		// And what it collected is still within reach, which is what the
		// delivery endpoint turns on.
		assert!(e.covers("app.example.com"));
	}

	fn applications() -> Entitlements {
		let one = ApplicationEntitlements::builder()
			.certificates(vec![held("a.one.test")])
			.domains(vec!["one.test".to_string()])
			.may_manage_dns(false)
			.may_manage_tls(true)
			.paused(false)
			.registered_names(vec!["a.one.test".to_string()])
			.type_("tamanu-central".parse().unwrap())
			.build();
		let two = ApplicationEntitlements::builder()
			.certificates(vec![])
			.domains(vec!["two.test".to_string()])
			.may_manage_dns(true)
			.may_manage_tls(false)
			.paused(false)
			.registered_names(vec![])
			.type_("tamanu-facility".parse().unwrap())
			.build();
		Entitlements::builder()
			.applications(vec![one, two])
			.certificates(vec![])
			.domains(vec![])
			.may_manage_dns(false)
			.may_manage_tls(false)
			.paused(false)
			.registered_names(vec![])
			.build()
	}

	#[test]
	fn a_machine_with_an_applications_list_answers_for_each_and_for_the_machine() {
		// Which application a name is for is decided elsewhere; the entitlement
		// answers for each entry and for the machine as a whole.
		let e = Entitlement::from_wire(&applications());
		assert_eq!(e.applications.len(), 2);
		assert!(may(&e, "a.one.test"));
		// two.test holds DNS but not TLS, so it is covered but not certifiable.
		assert!(e.covers("b.two.test"));
		assert!(!may(&e, "b.two.test"));
		assert!(e.holds_tls_grant());
		assert!(e.holds_dns_grant());
		assert_eq!(e.domains(), vec!["one.test", "two.test"]);
	}

	#[test]
	fn what_is_held_is_still_attributed_per_application() {
		// Asking as the machine and reporting per application sit together: the
		// answer says which application declares each name.
		let e = Entitlement::from_wire(&applications());
		let central = e.for_type("tamanu-central").unwrap();
		assert!(central.covers("a.one.test"));
		assert!(!central.covers("b.two.test"));
		assert!(central.certificate("a.one.test").is_some());

		let facility = e.for_type("tamanu-facility").unwrap();
		assert!(facility.certificate("a.one.test").is_none());
		assert!(!facility.may_manage_tls);
	}

	#[test]
	fn a_single_application_answer_matches_whatever_type_asks_for_it() {
		// There is one application and the flat answer is about it, so a
		// reporter running for that application finds its entry without canopy
		// having named a type.
		let e = Entitlement::from_wire(&flat(&["example.com"], true, false));
		assert!(e.for_type("tamanu-central").is_some());
		assert!(e.for_type("tamanu-facility").is_some());
	}

	#[test]
	fn one_application_paused_leaves_the_others_acting() {
		let mut e = Entitlement::from_wire(&applications());
		e.applications[0].paused = true;
		assert!(!e.fully_paused());
		assert!(!may(&e, "a.one.test"));
		assert!(e.for_type("tamanu-facility").unwrap().may_manage_dns);
	}
}
