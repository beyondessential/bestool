//! A postgres WAL archive in object storage, encrypted, in a layout that
//! follows barman-cloud's.
//!
//! The layout layer here makes no requests: it names and classifies keys,
//! does segment and timeline arithmetic, parses timeline history files, and
//! works out how far an archive replays. Objects are zstd-compressed, then
//! encrypted with age to one or more X25519 recipients, each recording a
//! keyed checksum. The [`Client`] makes the signed requests to the store,
//! over which [`archive`], [`fetch`], [`list`] and [`servers`] work on an
//! archive.

// spec: WAL

#[cfg(any(test, feature = "unstable-test-vectors"))]
pub use self::keys::test_vectors;
pub use self::{
	archive::{ArchiveError, ArchiveOutcome, ReadProgress, archive},
	client::{
		Client, Error, ListedObject, Listing, Object, ObjectBody, ObjectMeta, PutOutcome,
		SetupError, UploadedPart,
	},
	destination::{Destination, InvalidServerName, ServerName, ServerRoot},
	fetch::{Corruption, FetchError, FetchOutcome, fetch},
	history::{
		HistoryError, HistoryProblem, PathStep, SwitchPoint, TimelineHistory, latest_timeline,
	},
	keys::{
		Checksums, Identities, Identity, InvalidKey, InvalidKeyId, KeyId, NoKeys, Recipient,
		Recipients,
	},
	layout::{ArchivedObject, Classified, SUFFIX, classify, key},
	listing::{list, servers},
	name::{
		InvalidSegmentSize, InvalidWalName, InvalidWalPosition, SegmentName, SegmentRange,
		SegmentSize, Timeline, WalFile, WalPosition,
	},
	reach::{Gap, ReachError, Reachability, Reached, Start, reachability},
};

mod archive;
mod client;
mod codec;
mod destination;
mod fetch;
mod history;
mod keys;
mod layout;
mod listing;
mod name;
mod reach;
mod transfer;
