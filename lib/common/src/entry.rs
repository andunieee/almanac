use crate::rmp_json;
use serde::{Deserialize, Serialize};
use serde_json;

/// Identifies a peer: the first 8 bytes of its iroh public key. On entries it says who made
/// them (which their signatures prove), and on stored entries who they came from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PeerPrefix(pub [u8; 8]);

impl PeerPrefix {
    pub const LEN: usize = 8;

    /// The prefix of a full public key (or anything longer than 8 bytes).
    pub fn of(key: &[u8]) -> PeerPrefix {
        let mut prefix = [0u8; 8];
        let n = key.len().min(8);
        prefix[..n].copy_from_slice(&key[..n]);
        PeerPrefix(prefix)
    }

    pub fn to_hex(&self) -> String {
        to_hex(&self.0)
    }
}

impl std::fmt::Debug for PeerPrefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PeerPrefix({})", self.to_hex())
    }
}

impl std::fmt::Display for PeerPrefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl std::str::FromStr for PeerPrefix {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = from_hex(s).ok_or(ParseIdError)?;
        Ok(PeerPrefix(bytes.try_into().map_err(|_| ParseIdError)?))
    }
}

/// Globally unique id of an entry, made by the peer that creates it: from the most significant
/// bit, 33 bits of seconds since the unix epoch (when the event happened), 15 bits of a hybrid
/// logical clock counter (orders events of the same second), and 16 random bits (tell apart the
/// events different peers create at the same time). Ids sort by when their events happened,
/// which is the order entries are applied in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntryId(pub u64);

impl EntryId {
    pub const SECS_BITS: u32 = 33;
    pub const COUNTER_BITS: u32 = 15;
    pub const RANDOM_BITS: u32 = 16;
    pub const MAX_SECS: u64 = (1 << Self::SECS_BITS) - 1;
    pub const MAX_COUNTER: u16 = (1 << Self::COUNTER_BITS) - 1;
    pub const LEN: usize = 8;

    pub fn new(secs: u64, counter: u16, random: u16) -> EntryId {
        let secs = secs.min(Self::MAX_SECS);
        let counter = (counter & Self::MAX_COUNTER) as u64;
        EntryId(
            secs << (Self::COUNTER_BITS + Self::RANDOM_BITS)
                | counter << Self::RANDOM_BITS
                | random as u64,
        )
    }

    /// The lowest id of a second.
    pub fn first_of(secs: u64) -> EntryId {
        EntryId::new(secs, 0, 0)
    }

    /// When the event happened, in seconds since the unix epoch.
    pub fn secs(&self) -> u64 {
        self.0 >> (Self::COUNTER_BITS + Self::RANDOM_BITS)
    }

    pub fn counter(&self) -> u16 {
        ((self.0 >> Self::RANDOM_BITS) as u16) & Self::MAX_COUNTER
    }

    pub fn random(&self) -> u16 {
        self.0 as u16
    }

    /// Big-endian, so that byte order is id order.
    pub fn to_bytes(&self) -> [u8; 8] {
        self.0.to_be_bytes()
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<EntryId> {
        Some(EntryId(u64::from_be_bytes(
            bytes.get(..8)?.try_into().ok()?,
        )))
    }
}

impl std::fmt::Debug for EntryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EntryId({self})")
    }
}

/// 16 hex digits.
impl std::fmt::Display for EntryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl std::str::FromStr for EntryId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() || s.len() > 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ParseIdError);
        }
        u64::from_str_radix(s, 16)
            .map(EntryId)
            .map_err(|_| ParseIdError)
    }
}

#[derive(thiserror::Error, Debug)]
#[error("invalid id, expected hex digits")]
pub struct ParseIdError;

/// Makes entry ids: a hybrid logical clock, which never goes back even if the wall clock does,
/// and stays ahead of the ids seen from other peers.
#[cfg(feature = "ids")]
#[derive(Debug, Default, Clone)]
pub struct Hlc {
    secs: u64,
    counter: u16,
}

#[cfg(feature = "ids")]
impl Hlc {
    /// How far ahead of the wall clock observed ids may push the clock, in seconds. Ids beyond
    /// that are events dated in the future, which say nothing about the time now.
    pub const MAX_DRIFT: u64 = 60;

    pub fn new() -> Hlc {
        Hlc::default()
    }

    /// An id for an event happening now (`now` is the wall clock, in seconds).
    pub fn next(&mut self, now: u64) -> EntryId {
        if now > self.secs {
            self.secs = now.min(EntryId::MAX_SECS);
            self.counter = 0;
        } else if self.counter == EntryId::MAX_COUNTER {
            // out of counter: borrow from the next second
            self.secs += 1;
            self.counter = 0;
        } else {
            self.counter += 1;
        }
        EntryId::new(self.secs, self.counter, fastrand::u16(..))
    }

    /// An id for an event at `secs`: the clock's when that's now, otherwise one with a random
    /// counter, as the clock has nothing to say about other times.
    pub fn at(&mut self, secs: u64, now: u64) -> EntryId {
        if secs == now {
            return self.next(now);
        }
        EntryId::new(secs, fastrand::u16(..), fastrand::u16(..))
    }

    /// An id for something happening now that has to sort after `min`: the clock's next one,
    /// or, when `min` is ahead of it (dated too far in the future to be observed), one right
    /// after `min`, which leaves the clock as it was.
    pub fn next_after(&mut self, min: EntryId, now: u64) -> EntryId {
        let id = self.next(now);
        if id > min {
            return id;
        }
        let (secs, counter) = if min.counter() == EntryId::MAX_COUNTER {
            (min.secs() + 1, 0)
        } else {
            (min.secs(), min.counter() + 1)
        };
        EntryId::new(secs, counter, fastrand::u16(..))
    }

    /// The newest time the clock gave out or saw, as an id.
    pub fn latest(&self) -> EntryId {
        EntryId::new(self.secs, self.counter, 0)
    }

    /// Moves the clock past an id made elsewhere, unless it's too far in the future.
    pub fn observe(&mut self, id: EntryId, now: u64) {
        if id.secs() > now + Self::MAX_DRIFT {
            return;
        }
        if (id.secs(), id.counter()) > (self.secs, self.counter) {
            self.secs = id.secs();
            self.counter = id.counter();
        }
    }
}

/// One version of an entry. Entries are never changed in place: editing one adds a version
/// with the same id and a newer `version`, and deleting one adds a `void` version. Every peer
/// keeps every version; the newest one (by version, then author, then content) is the entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// says when the event happened (see [`Entry::when`])
    pub id: EntryId,
    /// When this version was published, from its author's clock like ids are (so it sorts
    /// after every version its author had seen), whereas the id says when the event happened.
    /// An entry made as its event happens is published then: its first version is its id.
    pub version: EntryId,
    /// who made this version
    pub author: PeerPrefix,
    pub kind: String,
    pub values: Vec<(String, rmpv::Value)>,
    /// this version deletes the entry: it has no kind nor values, and isn't applied
    pub void: bool,
    /// its author's signature of the rest, for the ledger it's in; state modules get versions
    /// without it
    #[serde(default)]
    pub signature: Option<Signature>,
    /// When the event happened by, if it isn't known to the second: it happened sometime from
    /// [`Entry::when`] until this, in seconds since the unix epoch (e.g. 14:00 to 15:00 is
    /// "around 14h", a day's midnight to the next one is that day). Always after `when`. None
    /// when it happened at `when` exactly, and then it takes no room: it's last for that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
}

/// An ed25519 signature of a version by its author, with the author's public key (its iroh
/// key), which versions only name by its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    #[serde(with = "serde_bytes")]
    pub key: [u8; 32],
    #[serde(with = "serde_bytes")]
    pub bytes: [u8; 64],
}

/// Bytes of a version key: version, id, author, content hash.
pub const VERSION_KEY_LEN: usize = 8 + 8 + 8 + 8;

impl Entry {
    /// When the event happened, in seconds since the unix epoch.
    pub fn when(&self) -> u64 {
        self.id.secs()
    }

    /// Whether its time makes sense: it doesn't end before it starts.
    pub fn valid_time(&self) -> bool {
        valid_until(self.when(), self.until)
    }

    /// Identifies this version among all versions of all entries, and sorts them by when they
    /// were published. The content hash settles versions that are otherwise the same, which
    /// only a misbehaving peer makes.
    pub fn version_key(&self) -> [u8; VERSION_KEY_LEN] {
        let mut key = [0u8; VERSION_KEY_LEN];
        key[..8].copy_from_slice(&self.version.to_bytes());
        key[8..16].copy_from_slice(&self.id.to_bytes());
        key[16..24].copy_from_slice(&self.author.0);
        key[24..].copy_from_slice(&self.content_hash());
        key
    }

    /// What its author signs: everything but the signature, after a tag that keeps it from
    /// passing for anything else signed with the same key, and the id of the ledger it's in,
    /// which keeps it from being copied into another.
    pub fn signed_bytes(&self, ledger: &[u8; 32]) -> Vec<u8> {
        rmp_serde::to_vec(&(
            "rigatonn version",
            serde_bytes::Bytes::new(ledger),
            self.id,
            self.until,
            self.version,
            self.author,
            &self.kind,
            &self.values,
            self.void,
        ))
        .expect("entries always encode")
    }

    /// How state modules get it: without the signature, which is no business of theirs.
    pub fn process_bytes(&self) -> Vec<u8> {
        let (id, version, author, kind, values, void) = (
            self.id,
            self.version,
            self.author,
            &self.kind,
            &self.values,
            self.void,
        );
        match self.until {
            None => rmp_serde::to_vec(&(id, version, author, kind, values, void)),
            // the fields go by their place: the signature's is kept, empty
            Some(until) => rmp_serde::to_vec(&(
                id,
                version,
                author,
                kind,
                values,
                void,
                None::<Signature>,
                until,
            )),
        }
        .expect("entries always encode")
    }

    fn content_hash(&self) -> [u8; 8] {
        let content = rmp_serde::to_vec(&(self.until, &self.kind, &self.values, self.void))
            .expect("entry contents always encode");
        // FNV-1a: stable everywhere, and only has to tell apart contents of the same version
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in content {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash.to_be_bytes()
    }
}

/// An entry version as a peer stores it: with who it came from and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredEntry {
    pub entry: Entry,
    /// the peer it was received from (this peer for the versions it made)
    pub from: PeerPrefix,
    /// when it was stored here, in seconds since the unix epoch
    pub stored_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryValueOutput {
    pub key: String,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryOutput {
    pub id: String,
    pub when: u64,
    /// see [`Entry::until`]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    pub version: String,
    pub author: String,
    pub kind: String,
    pub values: Vec<EntryValueOutput>,
    pub void: bool,
}

pub fn values_to_json(values: &[(String, rmpv::Value)]) -> Vec<EntryValueOutput> {
    values
        .iter()
        .map(|(key, value)| EntryValueOutput {
            key: key.clone(),
            value: rmp_json::rmp_value_to_json_value(value),
        })
        .collect()
}

pub fn entry_to_json(entry: Entry) -> EntryOutput {
    EntryOutput {
        id: entry.id.to_string(),
        when: entry.when(),
        until: entry.until,
        version: entry.version.to_string(),
        author: entry.author.to_hex(),
        values: values_to_json(&entry.values),
        kind: entry.kind,
        void: entry.void,
    }
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.void {
            return writeln!(f, "Entry {} v{} (deleted)", self.id, self.version);
        }
        write!(
            f,
            "Entry {} v{} [{}] at {}",
            self.id,
            self.version,
            self.kind,
            self.when()
        )?;
        match self.until {
            Some(until) => writeln!(f, " until {until}")?,
            None => writeln!(f)?,
        }

        if self.values.is_empty() {
            writeln!(f, "  values: (none)")?;
        } else {
            writeln!(f, "  values:")?;

            // Calculate the maximum key length for alignment
            let max_key_len = self.values.iter().map(|(k, _)| k.len()).max().unwrap_or(0);

            for (key, value) in &self.values {
                writeln!(f, "    {:width$} = {}", key, value, width = max_key_len)?;
            }
        }

        Ok(())
    }
}

/// Whether an event from `when` until `until` (seconds) ends after it starts, if it ends.
pub fn valid_until(when: u64, until: Option<u64>) -> bool {
    until.is_none_or(|until| until > when)
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

// trait to define conversion from rmpv::Value
pub trait FromValue {
    fn from_value(value: &rmpv::Value) -> Option<Self>
    where
        Self: Sized;
}

// implementations for basic types
impl FromValue for bool {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Boolean(b) => Some(*b),
            _ => None,
        }
    }
}

impl FromValue for i64 {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Integer(i) => i.as_i64(),
            _ => None,
        }
    }
}

impl FromValue for u64 {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Integer(i) => i.as_u64(),
            _ => None,
        }
    }
}

impl FromValue for i32 {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Integer(i) => i.as_i64().and_then(|v| v.try_into().ok()),
            _ => None,
        }
    }
}

impl FromValue for u32 {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Integer(i) => i.as_u64().and_then(|v| v.try_into().ok()),
            _ => None,
        }
    }
}

impl FromValue for f64 {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::F32(f) => Some(*f as f64),
            rmpv::Value::F64(f) => Some(*f),
            rmpv::Value::Integer(i) => i.as_f64(),
            _ => None,
        }
    }
}

impl FromValue for f32 {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::F32(f) => Some(*f),
            rmpv::Value::F64(f) => Some(*f as f32),
            rmpv::Value::Integer(i) => i.as_f64().map(|v| v as f32),
            _ => None,
        }
    }
}

impl FromValue for String {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::String(s) => Some(s.as_str().unwrap_or("").to_string()),
            _ => None,
        }
    }
}

impl FromValue for Vec<u8> {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Binary(b) => Some(b.clone()),
            _ => None,
        }
    }
}

// Implementation for Vec<T> where T: FromValue
impl<T: FromValue> FromValue for Vec<T> {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Array(arr) => {
                let mut result = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(converted) = T::from_value(item) {
                        result.push(converted);
                    } else {
                        return None; // If any item fails to convert, return None
                    }
                }
                Some(result)
            }
            _ => None,
        }
    }
}

// Implementation for Option<T> where T: FromValue
impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: &rmpv::Value) -> Option<Self> {
        match value {
            rmpv::Value::Nil => Some(None),
            _ => T::from_value(value).map(Some).or(Some(None)),
        }
    }
}

impl Entry {
    pub fn get_value<R: FromValue>(&self, name: &str) -> Option<R> {
        for (k, v) in &self.values {
            if k == name {
                return R::from_value(v);
            }
        }
        None
    }

    // Helper method to get the raw rmpv::Value if needed
    pub fn get_raw_value(&self, name: &str) -> Option<&rmpv::Value> {
        for (k, v) in &self.values {
            if k == name {
                return Some(v);
            }
        }
        None
    }

    // Convenience methods for common operations
    pub fn get_string(&self, name: &str) -> Option<String> {
        self.get_value::<String>(name)
    }

    pub fn get_i64(&self, name: &str) -> Option<i64> {
        self.get_value::<i64>(name)
    }

    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.get_value::<bool>(name)
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get_value::<f64>(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmpv::Value;

    fn entry(values: Vec<(String, Value)>) -> Entry {
        Entry {
            id: EntryId::new(12345, 0, 1),
            version: EntryId::new(12345, 0, 1),
            author: PeerPrefix::default(),
            kind: "test".to_string(),
            values,
            void: false,
            signature: None,
            until: None,
        }
    }

    #[test]
    fn programs_read_entries_without_their_signatures() {
        let signed = Entry {
            signature: Some(Signature {
                key: [1; 32],
                bytes: [2; 64],
            }),
            ..entry(vec![("n".into(), Value::Integer(1.into()))])
        };
        let read: Entry = rmp_serde::from_slice(&signed.process_bytes()).unwrap();
        assert_eq!(
            read,
            Entry {
                signature: None,
                ..signed.clone()
            }
        );
        // the signature covers the ledger
        assert_ne!(signed.signed_bytes(&[1; 32]), signed.signed_bytes(&[2; 32]));
    }

    #[test]
    fn approximate_times_are_signed_and_read() {
        let exact = entry(vec![]);
        let around = Entry {
            until: Some(12345 + 3600),
            ..exact.clone()
        };
        let read: Entry = rmp_serde::from_slice(&around.process_bytes()).unwrap();
        assert_eq!(read.until, Some(12345 + 3600));
        assert_ne!(exact.signed_bytes(&[1; 32]), around.signed_bytes(&[1; 32]));
        assert_ne!(exact.version_key(), around.version_key());
        assert!(around.valid_time() && exact.valid_time());
        assert!(
            !Entry {
                until: Some(12345),
                ..exact.clone()
            }
            .valid_time()
        );
        // an exact time takes no room
        let stored = |e: &Entry| rmp_serde::to_vec(e).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<Entry>(&stored(&around)).unwrap(),
            around
        );
        assert_eq!(
            stored(&around).len(),
            stored(&exact).len() + rmp_serde::to_vec(&around.until.unwrap()).unwrap().len()
        );
    }

    #[test]
    fn test_get_value() {
        let entry = entry(vec![
            ("name".to_string(), Value::String("Alice".into())),
            ("age".to_string(), Value::Integer(30.into())),
            ("height".to_string(), Value::F64(5.8)),
            ("active".to_string(), Value::Boolean(true)),
            (
                "scores".to_string(),
                Value::Array(vec![
                    Value::Integer(85.into()),
                    Value::Integer(92.into()),
                    Value::Integer(78.into()),
                ]),
            ),
            ("data".to_string(), Value::Binary(vec![1, 2, 3, 4])),
            ("empty".to_string(), Value::Nil),
        ]);

        // Test string extraction
        let name: Option<String> = entry.get_value("name");
        assert_eq!(name, Some("Alice".to_string()));

        // Test integer extraction
        let age: Option<i64> = entry.get_value("age");
        assert_eq!(age, Some(30));

        // Test float extraction
        let height: Option<f64> = entry.get_value("height");
        assert_eq!(height, Some(5.8));

        // Test boolean extraction
        let active: Option<bool> = entry.get_value("active");
        assert_eq!(active, Some(true));

        // Test array extraction
        let scores: Option<Vec<i64>> = entry.get_value("scores");
        assert_eq!(scores, Some(vec![85, 92, 78]));

        // Test binary data extraction
        let data: Option<Vec<u8>> = entry.get_value("data");
        assert_eq!(data, Some(vec![1, 2, 3, 4]));

        // Test Option<T> extraction for nil values
        let empty: Option<Option<String>> = entry.get_value("empty");
        assert_eq!(empty, Some(None));

        // Test non-existent key
        let missing: Option<String> = entry.get_value("missing");
        assert_eq!(missing, None);

        // Test type mismatch
        let wrong_type: Option<bool> = entry.get_value("name");
        assert_eq!(wrong_type, None);

        // Test convenience methods
        assert_eq!(entry.get_string("name"), Some("Alice".to_string()));
        assert_eq!(entry.get_i64("age"), Some(30));
        assert_eq!(entry.get_bool("active"), Some(true));
        assert_eq!(entry.get_f64("height"), Some(5.8));
    }

    #[test]
    fn id_layout() {
        let id = EntryId::new(EntryId::MAX_SECS, EntryId::MAX_COUNTER, 0xffff);
        assert_eq!(id.0, u64::MAX);
        let id = EntryId::new(1_700_000_000, 5, 0xabcd);
        assert_eq!(
            (id.secs(), id.counter(), id.random()),
            (1_700_000_000, 5, 0xabcd)
        );
        assert_eq!(id.to_string().parse::<EntryId>().unwrap(), id);
        assert_eq!(EntryId::from_bytes(&id.to_bytes()), Some(id));
        assert!("xyz".parse::<EntryId>().is_err());
        assert!("0123456789abcdef0".parse::<EntryId>().is_err());
        // ids sort by time first
        assert!(EntryId::new(10, 9, 0xffff) < EntryId::new(11, 0, 0));
    }

    #[cfg(feature = "ids")]
    #[test]
    fn hlc_is_monotonic() {
        let mut hlc = Hlc::new();
        let a = hlc.next(100);
        // the wall clock went back
        let b = hlc.next(90);
        assert!(b > a && b.secs() == 100 && b.counter() == 1);
        // ahead of what others made, but not of the far future
        hlc.observe(EntryId::new(120, 7, 0), 100);
        let c = hlc.next(100);
        assert_eq!((c.secs(), c.counter()), (120, 8));
        hlc.observe(EntryId::new(10_000, 0, 0), 100);
        assert_eq!(hlc.next(100).secs(), 120);
        // backdated events keep their time
        assert_eq!(hlc.at(50, 100).secs(), 50);
        // after an id the clock didn't observe, without moving the clock
        let far = EntryId::new(10_000, EntryId::MAX_COUNTER, 0);
        let after = hlc.next_after(far, 100);
        assert!(after > far && after.secs() == 10_001);
        assert_eq!(hlc.next(100).secs(), 120);
        assert!(hlc.next_after(EntryId::new(50, 0, 0), 100).secs() == 120);
    }

    #[test]
    fn versions_sort_by_when_they_were_published() {
        let original = entry(vec![]);
        let edit = Entry {
            version: EntryId::new(20000, 0, 0),
            author: PeerPrefix([9; 8]),
            ..original.clone()
        };
        let other_edit = Entry {
            kind: "other".into(),
            ..edit.clone()
        };
        // an older entry's newer version
        let older = Entry {
            id: EntryId::new(100, 0, 0),
            version: EntryId::new(15000, 0, 0),
            ..original.clone()
        };
        assert!(original.version_key() < older.version_key());
        assert!(older.version_key() < edit.version_key());
        assert_ne!(edit.version_key(), other_edit.version_key());
        assert_eq!(edit.version_key()[..8], edit.version.to_bytes());
        assert_eq!(edit.version_key()[8..16], original.id.to_bytes());

        let bytes = rmp_serde::to_vec(&edit).unwrap();
        assert_eq!(rmp_serde::from_slice::<Entry>(&bytes).unwrap(), edit);
    }
}
