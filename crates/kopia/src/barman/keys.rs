//! The keys an archive is encrypted to and opened with, and the keyed
//! checksums derived from them.

// spec: WAL#keys

use std::{
	cell::Cell,
	collections::BTreeMap,
	fmt,
	io::{self, BufRead, Write},
	str::FromStr,
};

use age::{DecryptError, Decryptor, Encryptor, stream::StreamReader, x25519};
use age_core::format::{FileKey, Stanza};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};
use snafu::Snafu;

type HmacSha256 = Hmac<Sha256>;

const CHECKSUM_INFO: &[u8] = b"canopy-wal-checksum-v1";

/// A string that is not an age X25519 key of the kind expected.
#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[snafu(display("not an age X25519 {kind}: {reason}"))]
pub struct InvalidKey {
	kind: &'static str,
	reason: &'static str,
}

/// An empty set of recipients or identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Snafu)]
#[snafu(display("at least one {kind} is required"))]
pub struct NoKeys {
	kind: &'static str,
}

/// A recipient's key id: the first 8 bytes of the SHA-256 of its public key,
/// shown as 16 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyId([u8; 8]);

impl KeyId {
	fn of(public: &[u8; 32]) -> Self {
		let digest = Sha256::digest(public);
		let mut id = [0; 8];
		id.copy_from_slice(&digest[..8]);
		Self(id)
	}
}

impl fmt::Display for KeyId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&hex::encode(self.0))
	}
}

impl fmt::Debug for KeyId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "KeyId({self})")
	}
}

impl FromStr for KeyId {
	type Err = InvalidKeyId;

	/// Parses 16 lowercase hex characters.
	fn from_str(s: &str) -> Result<Self, Self::Err> {
		let mut id = [0; 8];
		if s.len() != 16 || s.bytes().any(|b| b.is_ascii_uppercase()) {
			return InvalidKeyIdSnafu.fail();
		}
		hex::decode_to_slice(s, &mut id).map_err(|_| InvalidKeyId)?;
		Ok(Self(id))
	}
}

/// A string that is not 16 lowercase hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Snafu)]
#[snafu(display("not a key id"))]
pub struct InvalidKeyId;

/// Keyed checksums of one content, as lowercase hex, by key id.
pub type Checksums = BTreeMap<KeyId, String>;

/// A public key objects are encrypted to.
#[derive(Clone)]
pub struct Recipient {
	age: x25519::Recipient,
	public: [u8; 32],
}

impl Recipient {
	pub fn key_id(&self) -> KeyId {
		KeyId::of(&self.public)
	}

	/// The key its checksums are made under: HKDF-SHA-256 over the public key,
	/// no salt, info `canopy-wal-checksum-v1`.
	pub(crate) fn checksum_key(&self) -> [u8; 32] {
		let mut key = [0; 32];
		Hkdf::<Sha256>::new(None, &self.public)
			.expand(CHECKSUM_INFO, &mut key)
			.expect("32 bytes is a valid HKDF-SHA-256 output length");
		key
	}
}

impl From<x25519::Recipient> for Recipient {
	fn from(age: x25519::Recipient) -> Self {
		let (_, data) = bech32::decode(&age.to_string())
			.expect("an age recipient's encoding decodes as bech32");
		let public = data
			.try_into()
			.expect("an age X25519 recipient is a 32-byte public key");
		Self { age, public }
	}
}

impl FromStr for Recipient {
	type Err = InvalidKey;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		s.parse::<x25519::Recipient>()
			.map(Self::from)
			.map_err(|reason| InvalidKey {
				kind: "recipient",
				reason,
			})
	}
}

impl fmt::Display for Recipient {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.age.fmt(f)
	}
}

impl fmt::Debug for Recipient {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Recipient({})", self.age)
	}
}

impl PartialEq for Recipient {
	fn eq(&self, other: &Self) -> bool {
		self.public == other.public
	}
}

impl Eq for Recipient {}

/// A private key objects are opened with. Its secret never appears in
/// `Debug` output.
#[derive(Clone)]
pub struct Identity {
	age: x25519::Identity,
	recipient: Recipient,
}

impl Identity {
	/// The public half, whose key id and checksum key the identity's checks
	/// use.
	pub fn recipient(&self) -> &Recipient {
		&self.recipient
	}
}

impl From<x25519::Identity> for Identity {
	fn from(age: x25519::Identity) -> Self {
		let recipient = age.to_public().into();
		Self { age, recipient }
	}
}

impl FromStr for Identity {
	type Err = InvalidKey;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		s.parse::<x25519::Identity>()
			.map(Self::from)
			.map_err(|reason| InvalidKey {
				kind: "identity",
				reason,
			})
	}
}

impl fmt::Debug for Identity {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Identity")
			.field("recipient", &self.recipient)
			.finish_non_exhaustive()
	}
}

/// One or more recipients, each counted once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipients(Vec<Recipient>);

impl Recipients {
	pub fn new(recipients: impl IntoIterator<Item = Recipient>) -> Result<Self, NoKeys> {
		let mut unique: Vec<Recipient> = Vec::new();
		for recipient in recipients {
			if !unique.contains(&recipient) {
				unique.push(recipient);
			}
		}
		if unique.is_empty() {
			return NoKeysSnafu { kind: "recipient" }.fail();
		}
		Ok(Self(unique))
	}

	pub fn iter(&self) -> impl Iterator<Item = &Recipient> {
		self.0.iter()
	}

	pub(crate) fn checksummer(&self) -> Checksummer {
		Checksummer(
			self.0
				.iter()
				.map(|recipient| {
					(
						recipient.key_id(),
						HmacSha256::new_from_slice(&recipient.checksum_key())
							.expect("HMAC accepts any key length"),
					)
				})
				.collect(),
		)
	}

	/// Encrypt what is written to the returned writer to every recipient,
	/// writing the age file to `sink`. The writer's `finish` completes it.
	pub(crate) fn encrypt<W: Write>(&self, sink: W) -> io::Result<age::stream::StreamWriter<W>> {
		Encryptor::with_recipients(self.0.iter().map(|r| &r.age as &dyn age::Recipient))
			.map_err(io::Error::other)?
			.wrap_output(sink)
	}
}

/// One or more identities.
#[derive(Debug, Clone)]
pub struct Identities(Vec<Identity>);

impl Identities {
	pub fn new(identities: impl IntoIterator<Item = Identity>) -> Result<Self, NoKeys> {
		let mut unique: Vec<Identity> = Vec::new();
		for identity in identities {
			if !unique
				.iter()
				.any(|held| held.recipient == identity.recipient)
			{
				unique.push(identity);
			}
		}
		if unique.is_empty() {
			return NoKeysSnafu { kind: "identity" }.fail();
		}
		Ok(Self(unique))
	}

	pub fn iter(&self) -> impl Iterator<Item = &Identity> {
		self.0.iter()
	}

	/// Read the age header from `source` and open it with whichever identity
	/// it is encrypted to, returning that identity and the plaintext reader.
	pub(crate) fn open<R: BufRead>(
		&self,
		source: R,
	) -> Result<(&Identity, StreamReader<R>), OpenError> {
		let decryptor = Decryptor::new_buffered(source).map_err(OpenError::Undecryptable)?;
		let opened = Cell::new(None);
		let tracked: Vec<Tracked<'_>> = self
			.0
			.iter()
			.enumerate()
			.map(|(index, identity)| Tracked {
				identity: &identity.age,
				index,
				opened: &opened,
			})
			.collect();
		let reader = decryptor
			.decrypt(tracked.iter().map(|t| t as &dyn age::Identity))
			.map_err(|err| match err {
				DecryptError::NoMatchingKeys => OpenError::Unopenable,
				err => OpenError::Undecryptable(err),
			})?;
		let index = opened
			.get()
			.expect("a successful decryption was opened by one of the identities");
		Ok((&self.0[index], reader))
	}
}

/// Why an age file could not be opened.
#[derive(Debug)]
pub(crate) enum OpenError {
	/// None of the identities is a recipient of it.
	Unopenable,
	/// Its header is malformed or does not authenticate.
	Undecryptable(DecryptError),
}

/// An identity that records which of a set opened a file.
struct Tracked<'a> {
	identity: &'a x25519::Identity,
	index: usize,
	opened: &'a Cell<Option<usize>>,
}

impl age::Identity for Tracked<'_> {
	fn unwrap_stanza(&self, stanza: &Stanza) -> Option<Result<FileKey, DecryptError>> {
		self.unwrap_stanzas(std::slice::from_ref(stanza))
	}

	fn unwrap_stanzas(&self, stanzas: &[Stanza]) -> Option<Result<FileKey, DecryptError>> {
		let unwrapped = self.identity.unwrap_stanzas(stanzas);
		if matches!(unwrapped, Some(Ok(_))) {
			self.opened.set(Some(self.index));
		}
		unwrapped
	}
}

/// HMAC-SHA-256 of one content under several recipients' checksum keys at
/// once.
pub(crate) struct Checksummer(Vec<(KeyId, HmacSha256)>);

impl Checksummer {
	pub(crate) fn update(&mut self, data: &[u8]) {
		for (_, mac) in &mut self.0 {
			mac.update(data);
		}
	}

	pub(crate) fn finish(self) -> Checksums {
		self.0
			.into_iter()
			.map(|(id, mac)| (id, hex::encode(mac.finalize().into_bytes())))
			.collect()
	}
}

/// Fixed values for the key id and checksum key derivation, computed
/// independently of this library, so that another implementation of it can
/// be tested against the same values.
///
/// Outside the crate's versioned interface: they may change in any release.
#[cfg(any(test, feature = "unstable-test-vectors"))]
pub mod test_vectors {
	/// An X25519 identity.
	pub const IDENTITY: &str =
		"AGE-SECRET-KEY-1J4JCTPCNP249C92H4V5NKW0GTSCDE70SPXWAZRD8CPUJ7QS8CPEQ8L7DDC";
	/// [`IDENTITY`]'s recipient.
	pub const RECIPIENT: &str = "age1mw6h5hh4pjvjrajyyl3z2gzqacflwjf788qz7r4q6m478a6d4uhqpmn75z";
	/// [`RECIPIENT`]'s 32-byte public key, as hex.
	pub const PUBLIC_KEY: &str = "dbb57a5ef50c9921f64427e2252040ee13f7493e39c02f0ea0d6ebe3f74daf2e";
	/// [`RECIPIENT`]'s key id.
	pub const KEY_ID: &str = "22e8664c721457ba";
	/// [`RECIPIENT`]'s checksum key, as hex.
	pub const CHECKSUM_KEY: &str =
		"eb3d8ba785c6faa006e1d5017b0ee3a6bcf782606e7e5270f3ea68de247251ef";
	/// A content to checksum.
	pub const INPUT: &[u8] = b"The quick brown fox jumps over the lazy dog";
	/// The checksum of [`INPUT`] under [`CHECKSUM_KEY`].
	pub const CHECKSUM: &str = "eac9374cfc11c3ce8bedb109415538d27b65c6d58c440760c1ea4aa15bd7fbdb";
}

#[cfg(test)]
mod tests {
	use std::io::Read as _;

	use super::{test_vectors::*, *};

	fn recipient() -> Recipient {
		RECIPIENT.parse().unwrap()
	}

	#[test]
	fn vectors_key_id() {
		let recipient = recipient();
		assert_eq!(hex::encode(recipient.public), PUBLIC_KEY);
		assert_eq!(recipient.key_id().to_string(), KEY_ID);
		assert_eq!(KEY_ID.parse::<KeyId>().unwrap(), recipient.key_id());
	}

	#[test]
	fn vectors_checksum_key_and_checksum() {
		let recipients = Recipients::new([recipient()]).unwrap();
		assert_eq!(hex::encode(recipient().checksum_key()), CHECKSUM_KEY);
		let mut checksummer = recipients.checksummer();
		checksummer.update(&INPUT[..10]);
		checksummer.update(&INPUT[10..]);
		let checksums = checksummer.finish();
		assert_eq!(checksums.len(), 1);
		assert_eq!(checksums[&recipient().key_id()], CHECKSUM);
	}

	#[test]
	fn vectors_identity_derives_the_same() {
		let identity: Identity = IDENTITY.parse().unwrap();
		assert_eq!(identity.recipient(), &recipient());
		assert_eq!(identity.recipient().to_string(), RECIPIENT);
	}

	#[test]
	fn duplicate_recipients_count_once() {
		let recipients = Recipients::new([recipient(), recipient()]).unwrap();
		assert_eq!(recipients.iter().count(), 1);
		assert_eq!(recipients.checksummer().finish().len(), 1);
	}

	#[test]
	fn empty_sets_are_refused() {
		assert!(Recipients::new([]).is_err());
		assert!(Identities::new([]).is_err());
	}

	#[test]
	fn other_kinds_of_key_are_refused() {
		for key in [
			"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHsKLqeplhpW+uObz5dvMgjz1OxfM/XXUB+VHtZ6isGN",
			"age1tag1qyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqs3290gq",
			"AGE-PLUGIN-YUBIKEY-1QQQQQQ",
			IDENTITY,
			"",
		] {
			assert!(key.parse::<Recipient>().is_err(), "{key}");
		}
		for key in [RECIPIENT, "AGE-PLUGIN-YUBIKEY-1QQQQQQ", ""] {
			assert!(key.parse::<Identity>().is_err(), "{key}");
		}
	}

	#[test]
	fn key_ids_parse_only_lowercase_hex() {
		for bad in [
			"22E8664C721457BA",
			"22e8664c721457b",
			"22e8664c721457bag",
			"",
		] {
			assert!(bad.parse::<KeyId>().is_err(), "{bad}");
		}
	}

	#[test]
	fn identity_debug_hides_the_secret() {
		let identity: Identity = IDENTITY.parse().unwrap();
		let shown = format!("{identity:?} {:?}", Identities::new([identity.clone()]));
		assert!(shown.contains(RECIPIENT), "{shown}");
		assert!(!shown.contains(IDENTITY), "{shown}");
		assert!(!shown.to_lowercase().contains(&IDENTITY.to_lowercase()));
	}

	fn sealed(recipients: &Recipients, plaintext: &[u8]) -> Vec<u8> {
		let mut writer = recipients.encrypt(Vec::new()).unwrap();
		writer.write_all(plaintext).unwrap();
		writer.finish().unwrap()
	}

	#[test]
	fn opens_with_whichever_identity_it_was_encrypted_to() {
		let first = Identity::from(x25519::Identity::generate());
		let second = Identity::from(x25519::Identity::generate());
		let other = Identity::from(x25519::Identity::generate());
		let recipients = Recipients::new([second.recipient().clone()]).unwrap();
		let file = sealed(&recipients, b"segment");

		let identities = Identities::new([first, other.clone(), second.clone()]).unwrap();
		let (opener, mut reader) = identities.open(file.as_slice()).unwrap();
		assert_eq!(opener.recipient(), second.recipient());
		let mut plaintext = Vec::new();
		reader.read_to_end(&mut plaintext).unwrap();
		assert_eq!(plaintext, b"segment");

		let strangers = Identities::new([other]).unwrap();
		assert!(matches!(
			strangers.open(file.as_slice()),
			Err(OpenError::Unopenable)
		));
		assert!(matches!(
			strangers.open(&b"not an age file"[..]),
			Err(OpenError::Undecryptable(_))
		));
	}
}
