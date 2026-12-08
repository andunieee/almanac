use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use ribolita_common::entry::{Entry, EntryId, PeerPrefix, Signature};

/// Versions published before this (2026-12-02, in seconds) may be unsigned: they were made
/// before there were signatures. Later ones must be signed by their authors.
pub const UNSIGNED_UNTIL: u64 = 1_796_169_600;

/// Who makes the versions made here: a device, by its ed25519 key (its iroh key), which signs
/// them.
#[derive(Clone)]
pub struct Author(SigningKey);

impl Author {
    /// From the 32 bytes of a secret key, as iroh's `SecretKey::to_bytes` gives them.
    pub fn from_secret(secret: [u8; 32]) -> Author {
        Author(SigningKey::from_bytes(&secret))
    }

    pub fn prefix(&self) -> PeerPrefix {
        PeerPrefix::of(&self.public())
    }

    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    /// Makes `entry` this author's, and signs it.
    pub fn sign(&self, entry: &mut Entry) {
        entry.author = self.prefix();
        let bytes = self.0.sign(&entry.signed_bytes()).to_bytes();
        entry.signature = Some(Signature {
            key: self.public(),
            bytes,
        });
    }
}

impl std::fmt::Debug for Author {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Author({})", self.prefix().to_hex())
    }
}

/// Why a version received from a peer isn't stored.
#[derive(thiserror::Error, Debug, PartialEq)]
pub enum InvalidVersion {
    #[error("version {0} of entry {1} isn't signed")]
    Unsigned(EntryId, EntryId),
    #[error("version {0} of entry {1} is signed by someone other than its author")]
    NotTheAuthor(EntryId, EntryId),
    #[error("version {0} of entry {1} has an invalid signature")]
    BadSignature(EntryId, EntryId),
    #[error("version {0} of entry {1} deletes it but has contents")]
    VoidWithContents(EntryId, EntryId),
}

/// Checks that `entry` was made by its author as it is.
pub fn verify(entry: &Entry) -> Result<(), InvalidVersion> {
    let ids = (entry.version, entry.id);
    if entry.void && (!entry.kind.is_empty() || !entry.values.is_empty()) {
        return Err(InvalidVersion::VoidWithContents(ids.0, ids.1));
    }
    let Some(signature) = &entry.signature else {
        return if entry.version.secs() < UNSIGNED_UNTIL && entry.quorum == 0 {
            Ok(())
        } else {
            Err(InvalidVersion::Unsigned(ids.0, ids.1))
        };
    };
    if PeerPrefix::of(&signature.key) != entry.author {
        return Err(InvalidVersion::NotTheAuthor(ids.0, ids.1));
    }
    let bad = || InvalidVersion::BadSignature(ids.0, ids.1);
    let key = VerifyingKey::from_bytes(&signature.key).map_err(|_| bad())?;
    let bytes = ed25519_dalek::Signature::from_bytes(&signature.bytes);
    key.verify_strict(&entry.signed_bytes(), &bytes)
        .map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(secs: u64) -> Entry {
        let id = EntryId::new(secs, 0, 1);
        Entry {
            id,
            version: id,
            author: PeerPrefix::default(),
            kind: "k".into(),
            values: vec![("n".into(), rmpv::Value::from(1))],
            void: false,
            quorum: 0,
            signature: None,
        }
    }

    #[test]
    fn signed_versions_verify_until_changed() {
        let author = Author::from_secret([7; 32]);
        let mut signed = entry(UNSIGNED_UNTIL + 10);
        author.sign(&mut signed);
        assert_eq!(signed.author, author.prefix());
        assert_eq!(verify(&signed), Ok(()));

        let ids = (signed.version, signed.id);
        let mut changed = signed.clone();
        changed.kind = "other".into();
        assert_eq!(
            verify(&changed),
            Err(InvalidVersion::BadSignature(ids.0, ids.1))
        );
        let mut requorum = signed.clone();
        requorum.quorum = 1;
        assert_eq!(
            verify(&requorum),
            Err(InvalidVersion::BadSignature(ids.0, ids.1))
        );
        // signed by someone, claiming to be someone else
        let mut impostor = signed.clone();
        impostor.author = PeerPrefix([3; 8]);
        Author::from_secret([8; 32]).sign(&mut impostor);
        impostor.author = author.prefix();
        assert_eq!(
            verify(&impostor),
            Err(InvalidVersion::NotTheAuthor(ids.0, ids.1))
        );
    }

    #[test]
    fn only_old_versions_may_be_unsigned() {
        assert_eq!(verify(&entry(UNSIGNED_UNTIL - 1)), Ok(()));
        let new = entry(UNSIGNED_UNTIL);
        assert_eq!(
            verify(&new),
            Err(InvalidVersion::Unsigned(new.version, new.id))
        );
        let under_quorum = Entry {
            quorum: 1,
            ..entry(1000)
        };
        assert!(verify(&under_quorum).is_err());
    }
}
