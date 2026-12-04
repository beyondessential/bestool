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

use age::{DecryptError, Decryptor, Encryptor, pq, stream::StreamReader};
use age_core::{
	format::{FileKey, Stanza},
	primitives::bech32_decode,
};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};
use snafu::Snafu;

type HmacSha256 = Hmac<Sha256>;

const CHECKSUM_INFO: &[u8] = b"canopy-wal-checksum-v1";

/// A string that is not an age post-quantum key of the kind expected.
#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[snafu(display("not an age post-quantum {kind}: {reason}"))]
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
	fn of(public: &[u8]) -> Self {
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
	age: pq::Recipient,
	public: Box<[u8]>,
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

impl From<pq::Recipient> for Recipient {
	fn from(age: pq::Recipient) -> Self {
		let public = bech32_decode(
			&age.to_string(),
			|_| (),
			|_| Ok(()),
			|_, bytes| Ok(bytes.collect()),
		)
		.expect("an age recipient's encoding decodes as bech32");
		Self { age, public }
	}
}

impl FromStr for Recipient {
	type Err = InvalidKey;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		s.parse::<pq::Recipient>()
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
	age: pq::Identity,
	recipient: Recipient,
}

impl Identity {
	/// The public half, whose key id and checksum key the identity's checks
	/// use.
	pub fn recipient(&self) -> &Recipient {
		&self.recipient
	}
}

impl From<pq::Identity> for Identity {
	fn from(age: pq::Identity) -> Self {
		let recipient = age.to_public().into();
		Self { age, recipient }
	}
}

impl FromStr for Identity {
	type Err = InvalidKey;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		s.parse::<pq::Identity>()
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
	identity: &'a pq::Identity,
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
	/// A hybrid post-quantum identity.
	pub const IDENTITY: &str =
		"AGE-SECRET-KEY-PQ-15QHGYRSKD6RDNLQ7RPPHTMZGGRCFJ6CMAP4FW78P3VXL5L63UQHSKALLVS";
	/// [`IDENTITY`]'s recipient.
	pub const RECIPIENT: &str = "age1pq19y6xkrr6d9xnwqjrgqhmwwekxnnvp43qk06l8y45gp837wcupm5qa40qrlnxrdk3k4cwday9effcp5tt5wv\
		lj7xnvx5hmd5r00kqwg6utjk0485cze78m42gwyr8lurkq9dc52z4lx8a67xgwu3ykfhu9u5r2ed2qvpv79e7ngjyg\
		p6xgjjfjeqkajxmcyf2fc45h0s4wmtu8yrcaxeh8k7rrxvvh3rgn58pympvm0rk2x52j53nkv3fvm05c92hy3r2zpz\
		9qwm8y6xnpf7699rcpqef78pds4drslyr0vem4yhwxkfherp8842f60kz02lmkhvdlgp9nq9capgsp9th9fpjt9xcc\
		y7ul6v2sp2m062kkfkl5f8tz2s32azaudgp86k6f6tkdgfvp3k7nztys22jgk2m8t53eyyghpz0f5w0j7uvrks5cpt\
		syr3hafvywy57ha9fd8pjwr9evtd5kzyu7nq6lya25ksj04wudvh6lptkn62tyhjutssvywtj8j2txk0zj5cwknu8c\
		pzp8j3ycjn6nd5ulpp6mufv4alpdmx5g85wjeqs85yeens86xxug7el23c8jsugal9tmky2h36qrdvjn3pyvjj60fj\
		c3yy92a0txqyq8g0x5pf6ujpauq6gkp5qhslzk34hfvt9cggdufefdslyegmpefpqn9qv2dkypueyvjchs23zywkvf\
		d3663adtl4gcm7f3hw5ngczrpzy9ad8jauxmplqejpmsuqwk93tzyfjygc4qugey7575966zjecq3jf7gyy8c7e0ua\
		mzpveg0r9p2nvnw3xa3kuy74fsr2vv6jsd3z3wa340q4f5crp0xtxx48wy5n54yszlvvv0sjlznj2r2hy2m969ejxd\
		9q803m6c64dgscfm5aqxee88vx6pgvpj7gvy8rpc52d33uvg4t906xrqgr4vgdpzqqp32u28wyty6r8z9nfy89dnq3\
		qfvm5dhtmtmef8jgcrw9avjnvqvgc5ch9kj5e54rmck5dueuj45ngf28cxzen90ladsertemd43pc0wxy43ejc3z5h\
		qgrdh9pfg5n78nug7pkds4mv5t6mcqnznnv3pthdxllq28n7pl77z2h78jcpjff345ndp7l8xdaxxk2djyu9n4uhev\
		59rp4wtqdx2rc5rc9txyrrzljzyzqljavkur63agpzhtzp9fdsjzysfrwxwj6fjfhfm2xwpx4kvetj74s7qpqfajgl\
		uxy9uhysh23pfvfm6t6m8qhxqy4wqc8c7na3zh9t9g9cxqg2xvgp9f0y7990gxdm7au3kk8t7zfe3prkcnfegl46sa\
		2mxr4twem4wm7w9lk5w689eyl04uhmpnmejvc8qwspdguq6rgnk69lze42p6sklvtxk3ar7c69n54wce8gum2zpz7y\
		f3dgstquwdq8d96ph9jzhaetyrapf789ep3g67hnmm048kqsezu8jdw6gu2atw802g2gvc62vlpva64vmc95kcp5jw\
		ntrzv52hzl4t4q9fy8e3pwluu883qhzuag9p2gzkp0gsuzqfuvf4hwfaqwxdmp3tp2pmr2wxcvqtr7xlpuw52mcdsz\
		47kzk3gk6txc5g7ct9tn9c68aj6fwaswnyfw6g4ngu706n28gy4zj9vg7pgh3v30qwd79ffr6z5hdx5t05mm3z2pvt\
		envpmzlaq5usqz69rds9t3kfmwltqt408z3njz8a3g3yqa66t465shhkfdnms8ncf3vy4ljs54s4u842z3l89hys70\
		wjuqcmmgq9mccz5esrstvkxc9wxmqj55t5vh4hjnfp9wp60zzvxm4wjkfxsnexxdnlqx4hdwtt0c4yn8nz9nrl8gf8\
		r03eqxddkuenq3ymmyzn9j3mkqrkcqmvxga66hd2w8lntq9p2lzu46cgq8muzdu04epw8";
	/// [`RECIPIENT`]'s public key, as hex.
	pub const PUBLIC_KEY: &str = "29346b0c7a694d370243402fb73b3634e6c0d620b3f5f392b4404f1f3b1c0ee80ed5e01fe661b6d1b570e6f485\
		ca5380d16ba399f978d361a97db6837bec07235c5cacfa9e98167c7dd54871067ff076015b8a2855f98fdd78c8\
		77224b26fc2f283565aa0302cf173e9a2444074644a4996416ec8dbc112a4e2b4bbe1576d7c39078e9b373dbc3\
		1998cbc4689d0e126c2cdbc7651a8a95233b322966df4c15572446a1044503b67268d30a7da2947808329f1c2d\
		855a387c837b33ba92ee35937c8c273d549d3ec27abfbb5d8dfa025980b8e8510095772a432594d8c13dcfe98a\
		8055b7e956b26dfa24eb12a115745de35013eada4e9766a12c0c6de98964829524595b3ae91c9088b844f4d1cf\
		97b8c1da14c057020e37ea5847129ebf4a969c3270cb962db4b089cf4c1af93aaa5a127d5dc6b2faf85769e94b\
		25e5c5c20c239723c94b359e29530eb4f87c04413ca24c4a7a9b69cf843adf12caf7e16ecd441e8e964103d099\
		cce07d18dc47b3f5470794388efcabdd88abc7401b5929c42464a5a7a65889085575eb300803a1e6a053ae483d\
		e0348b0680bc3e2b46b74b165c210de27296c3e4ca361ca4209940c536c40f32464b1782a2223acc4b63ad47ad\
		5fea8c6fc98ddd49a302184442f5a797786d87e0cc83b8700eb162b11132223150711927a9ea175a14b3804649\
		f20843e3d97f3bb1059943c650aa6c9ba26ec6dc27aa980d4c66a506c45177635782a9a606179966354ee25274\
		a9202fb18c7c25f14e4a1aae456cba2e646694077c77ac6aad44309dd3a0367273b0da0a1819790c21c61c514d\
		8c78c455657e8c302075621a1100018ab8a3b88b268671166921cad982204b3746dd7b5ef293c9181b8bd64a6c\
		03118a62e5b4a99a547bc5a8de6792ad2684a8f830b332bffd6c3235e76dac4387b8c4ac732c4454b81036dca1\
		4a293f1e7c478366c2bb6517ade01314e6c8857769bff028f3f07fef0957f1e580c9298d693687df399bd31aca\
		6c89c2cebcbe59428c3572c0d32878a0f055988318bf211040fcbacb707a8f50115d620952d848448246e33a5a\
		4c9374ed46704d5b332b97ab0f00204f648ff0c42f2e485d510a589de97ad9c173009570307c7a7d88ae559505\
		c1808519880952f278a57a0cddfbbc8dac75f849cc423b6269ca3f5d43aad98755bb3babb7e717f6a3b472e49f\
		7d797d867bcc998381d00b51c068689db45f8b3550750b7d8b35a3d1fb1a2ce95763274736a1045e2262d44160\
		e39a03b4ba0dcb215fb95907d0a7c72e43146bd79ef6fa9ec08645c3c9aed238aeadc77a90a4331a533e167755\
		66f05a5b01a49d358c4ca2ae2fd575015243e62177f9c39e20b8b9d4142a40ac17a21c1013c626b7727a0719bb\
		0c56150763538d860163f1be1e3a8ade1b0157d615a28b6966c511ec2cab9971a3f65a4bbb074c89769159a39e\
		7ea6a3a095148ac47828bc591781cdf15291e854bb4d45be9bdc44a0b1799b03b17fa0a7200168a36c0ab8d93b\
		77d605d5e71467211fb144480eeb4baea90bdec96cf703cf098b095fca14ac2bc3d5428fce5b921e7ba5c0637b\
		400bbc6054cc0705b2c6c15c6d8254a2e8cbd6f29a4257074f10986dd5d2b24d09e4c66cfe0356ed72d6fc5493\
		3cc4598fe7424e37c720335b6e66608937b20a659477600ed806d864775abb54e3fe6b0142af8b95d61003ef82\
		6f";
	/// [`RECIPIENT`]'s key id.
	pub const KEY_ID: &str = "9a17eb579404847f";
	/// [`RECIPIENT`]'s checksum key, as hex.
	pub const CHECKSUM_KEY: &str =
		"f59d31f3e840876c9d0c4985e2b5912598378b74452e56f831e9404ae1ef77ff";
	/// A content to checksum.
	pub const INPUT: &[u8] = b"The quick brown fox jumps over the lazy dog";
	/// The checksum of [`INPUT`] under [`CHECKSUM_KEY`].
	pub const CHECKSUM: &str = "00add3432aa2606a32878e370d14043be75d4d5762ea73945e7b5f50c92bfb9a";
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
		assert_eq!(hex::encode(&recipient.public), PUBLIC_KEY);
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

	/// An X25519 identity and its recipient, refused like any other kind.
	const X25519_IDENTITY: &str =
		"AGE-SECRET-KEY-1J4JCTPCNP249C92H4V5NKW0GTSCDE70SPXWAZRD8CPUJ7QS8CPEQ8L7DDC";
	const X25519_RECIPIENT: &str = "age1mw6h5hh4pjvjrajyyl3z2gzqacflwjf788qz7r4q6m478a6d4uhqpmn75z";

	#[test]
	fn other_kinds_of_key_are_refused() {
		for key in [
			X25519_RECIPIENT,
			"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHsKLqeplhpW+uObz5dvMgjz1OxfM/XXUB+VHtZ6isGN",
			"age1tag1qyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqs3290gq",
			"AGE-PLUGIN-YUBIKEY-1QQQQQQ",
			IDENTITY,
			"",
		] {
			assert!(key.parse::<Recipient>().is_err(), "{key}");
		}
		for key in [X25519_IDENTITY, RECIPIENT, "AGE-PLUGIN-YUBIKEY-1QQQQQQ", ""] {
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
		let first = Identity::from(pq::Identity::generate());
		let second = Identity::from(pq::Identity::generate());
		let other = Identity::from(pq::Identity::generate());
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
