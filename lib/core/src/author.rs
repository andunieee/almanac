use crate::ids::LedgerId;
use crate::ledger::{Config, Handover, SignedConfig};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use rigatonn_common::entry::{Entry, EntryId, PeerPrefix, Signature};

/// Who makes the versions made here: a device, by its ed25519 key (its iroh key), which signs
/// them, and the configs of the ledgers it leads.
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

    /// Makes `entry` this author's, and signs it as a version of `ledger`.
    pub fn sign(&self, entry: &mut Entry, ledger: &LedgerId) {
        entry.author = self.prefix();
        let bytes = self.0.sign(&entry.signed_bytes(&ledger.0)).to_bytes();
        entry.signature = Some(Signature {
            key: self.public(),
            bytes,
        });
    }

    /// Signs a config, as the leader of its term.
    pub fn sign_config(&self, config: Config) -> SignedConfig {
        let signature = self.0.sign(&config.signed_bytes()).to_bytes();
        SignedConfig { config, signature }
    }

    /// Takes the leadership `offer` offers this author, which leads the next term.
    pub fn take(&self, offer: SignedConfig) -> Handover {
        let taken = self.0.sign(&Handover::signed_bytes(&offer)).to_bytes();
        Handover { offer, taken }
    }
}

impl std::fmt::Debug for Author {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Author({})", self.prefix().to_hex())
    }
}

/// Checks a signature by `key` of `bytes`.
pub(crate) fn signed_by(key: &[u8; 32], bytes: &[u8], signature: &[u8; 64]) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(key) else {
        return false;
    };
    key.verify_strict(bytes, &ed25519_dalek::Signature::from_bytes(signature))
        .is_ok()
}

/// Why a version received from a peer isn't stored.
#[derive(thiserror::Error, Debug, PartialEq)]
pub enum InvalidVersion {
    #[error("version {0} of entry {1} isn't signed")]
    Unsigned(EntryId, EntryId),
    #[error("version {0} of entry {1} is signed by someone other than its author")]
    NotTheAuthor(EntryId, EntryId),
    #[error("version {0} of entry {1} has an invalid signature, or is of another ledger")]
    BadSignature(EntryId, EntryId),
    #[error("version {0} of entry {1} deletes it but has contents")]
    VoidWithContents(EntryId, EntryId),
    #[error("version {0} of entry {1} ends before it starts")]
    EndsBeforeItStarts(EntryId, EntryId),
}

/// Checks that `entry` was made by its author as it is, in `ledger`.
pub fn verify(entry: &Entry, ledger: &LedgerId) -> Result<(), InvalidVersion> {
    let ids = (entry.version, entry.id);
    if entry.void && (!entry.kind.is_empty() || !entry.values.is_empty() || entry.until.is_some()) {
        return Err(InvalidVersion::VoidWithContents(ids.0, ids.1));
    }
    if !entry.valid_time() {
        return Err(InvalidVersion::EndsBeforeItStarts(ids.0, ids.1));
    }
    let signature = entry
        .signature
        .as_ref()
        .ok_or(InvalidVersion::Unsigned(ids.0, ids.1))?;
    if PeerPrefix::of(&signature.key) != entry.author {
        return Err(InvalidVersion::NotTheAuthor(ids.0, ids.1));
    }
    if !signed_by(
        &signature.key,
        &entry.signed_bytes(&ledger.0),
        &signature.bytes,
    ) {
        return Err(InvalidVersion::BadSignature(ids.0, ids.1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEDGER: LedgerId = LedgerId([5; 32]);

    fn entry(secs: u64) -> Entry {
        let id = EntryId::new(secs, 0, 1);
        Entry {
            id,
            version: id,
            author: PeerPrefix::default(),
            kind: "k".into(),
            values: vec![("n".into(), rmpv::Value::from(1))],
            void: false,
            signature: None,
            until: None,
        }
    }

    #[test]
    fn signed_versions_verify_until_changed() {
        let author = Author::from_secret([7; 32]);
        let mut signed = entry(1000);
        author.sign(&mut signed, &LEDGER);
        assert_eq!(signed.author, author.prefix());
        assert_eq!(verify(&signed, &LEDGER), Ok(()));

        let ids = (signed.version, signed.id);
        let mut changed = signed.clone();
        changed.kind = "other".into();
        assert_eq!(
            verify(&changed, &LEDGER),
            Err(InvalidVersion::BadSignature(ids.0, ids.1))
        );
        // copied into another ledger
        assert_eq!(
            verify(&signed, &LedgerId([6; 32])),
            Err(InvalidVersion::BadSignature(ids.0, ids.1))
        );
        // signed by someone, claiming to be someone else
        let mut impostor = signed.clone();
        Author::from_secret([8; 32]).sign(&mut impostor, &LEDGER);
        impostor.author = author.prefix();
        assert_eq!(
            verify(&impostor, &LEDGER),
            Err(InvalidVersion::NotTheAuthor(ids.0, ids.1))
        );
        // an end before the start, signed as it is
        let mut backwards = entry(1000);
        backwards.until = Some(999);
        author.sign(&mut backwards, &LEDGER);
        assert_eq!(
            verify(&backwards, &LEDGER),
            Err(InvalidVersion::EndsBeforeItStarts(
                backwards.version,
                backwards.id
            ))
        );
        let unsigned = entry(1000);
        assert_eq!(
            verify(&unsigned, &LEDGER),
            Err(InvalidVersion::Unsigned(ids.0, ids.1))
        );
    }
}
