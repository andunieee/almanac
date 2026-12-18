//! Range-based set reconciliation of entry logs.
//!
//! Two peers find out which entry versions the other is missing without exchanging their whole
//! logs. Each sends fingerprints of key ranges; ranges whose fingerprints match are in sync,
//! ranges that differ are split into smaller ranges, and small enough ranges are answered with
//! their key list. Versions never change once made (edits and deletes are new versions), and
//! a version's key covers its contents, so keys are all that needs comparing.
//!
//! The protocol alternates [`Turn`]s and is transport agnostic: a session ends when a peer
//! receives an empty turn and has nothing left to send.

use almanac_common::entry::Entry;
use serde::{Deserialize, Serialize};

pub type Fingerprint = [u8; 16];

/// Ranges with at most this many keys are answered with their keys instead of being split.
pub const KEYS_THRESHOLD: usize = 32;
/// Number of sub-ranges a range with mismatching fingerprints is split into.
pub const SPLIT_BUCKETS: usize = 16;

/// A version key (see [`Entry::version_key`]), or a range bound.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Key(#[serde(with = "serde_bytes")] pub Vec<u8>);

impl Key {
    /// below every key
    pub fn min() -> Key {
        Key(Vec::new())
    }

    /// above every key (they're shorter)
    pub fn max() -> Key {
        Key(vec![0xff; almanac_common::entry::VERSION_KEY_LEN + 1])
    }

    pub fn of(entry: &Entry) -> Key {
        Key(entry.version_key().to_vec())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Mode {
    Fingerprint(Fingerprint),
    Keys(Vec<Key>),
}

/// Keys in `lower..upper` (upper exclusive).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub lower: Key,
    pub upper: Key,
    pub mode: Mode,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    /// ranges still being reconciled
    pub ranges: Vec<Range>,
    /// versions the sender is missing, to be included in the next turn
    pub want: Vec<Key>,
    /// versions the receiver is missing, or that were asked for
    pub entries: Vec<Entry>,
}

impl Turn {
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty() && self.want.is_empty() && self.entries.is_empty()
    }
}

/// Order-independent fingerprint of a set of keys: the sum of their hashes, hashed with the
/// count.
pub fn fingerprint(keys: &[Key]) -> Fingerprint {
    let mut sum = [0u64; 4];
    for key in keys {
        let hash = blake3::hash(&key.0);
        for (lane, chunk) in sum.iter_mut().zip(hash.as_bytes().chunks_exact(8)) {
            *lane = lane.wrapping_add(u64::from_le_bytes(chunk.try_into().unwrap()));
        }
    }
    let mut hasher = blake3::Hasher::new();
    for lane in sum {
        hasher.update(&lane.to_le_bytes());
    }
    hasher.update(&(keys.len() as u64).to_le_bytes());
    hasher.finalize().as_bytes()[..16].try_into().unwrap()
}

/// Where the reconciler reads the local keys from.
pub trait KeySource {
    /// Keys in `lower..upper`, in order.
    fn keys(&self, lower: &Key, upper: &Key) -> anyhow::Result<Vec<Key>>;
}

/// What to do after processing a peer's ranges.
#[derive(Debug, Default)]
pub struct Outcome {
    /// ranges to send back
    pub ranges: Vec<Range>,
    /// versions we're missing
    pub want: Vec<Key>,
    /// versions the peer is missing
    pub send: Vec<Key>,
}

/// The ranges that open a session.
pub fn initial_ranges(source: &impl KeySource) -> anyhow::Result<Vec<Range>> {
    let keys = source.keys(&Key::min(), &Key::max())?;
    Ok(vec![describe(Key::min(), Key::max(), keys)])
}

/// Processes the ranges received from the peer.
pub fn reconcile(source: &impl KeySource, incoming: &[Range]) -> anyhow::Result<Outcome> {
    let mut outcome = Outcome::default();
    for range in incoming {
        let mine = source.keys(&range.lower, &range.upper)?;
        match &range.mode {
            Mode::Fingerprint(theirs) => {
                if fingerprint(&mine) == *theirs {
                    continue;
                }
                if mine.len() <= KEYS_THRESHOLD {
                    outcome
                        .ranges
                        .push(describe(range.lower.clone(), range.upper.clone(), mine));
                } else {
                    split(&range.lower, &range.upper, mine, &mut outcome.ranges);
                }
            }
            Mode::Keys(theirs) => {
                // the peer told us everything it has in this range: settle it here
                let mut theirs = theirs.iter().peekable();
                let mut mine = mine.into_iter().peekable();
                loop {
                    match (mine.peek(), theirs.peek()) {
                        (None, None) => break,
                        (Some(my_key), Some(their_key)) if my_key == *their_key => {
                            mine.next();
                            theirs.next();
                        }
                        (Some(my_key), Some(their_key)) if my_key > *their_key => {
                            outcome.want.push(theirs.next().unwrap().clone());
                        }
                        (Some(_), _) => outcome.send.push(mine.next().unwrap()),
                        (None, Some(_)) => outcome.want.push(theirs.next().unwrap().clone()),
                    }
                }
            }
        }
    }
    Ok(outcome)
}

/// The range `lower..upper` that has `keys`: by them, if they're few, or else by their
/// fingerprint.
pub fn describe(lower: Key, upper: Key, keys: Vec<Key>) -> Range {
    let mode = if keys.len() <= KEYS_THRESHOLD {
        Mode::Keys(keys)
    } else {
        Mode::Fingerprint(fingerprint(&keys))
    };
    Range { lower, upper, mode }
}

/// Splits `lower..upper` into buckets of roughly equal sizes, each with its fingerprint.
fn split(lower: &Key, upper: &Key, keys: Vec<Key>, out: &mut Vec<Range>) {
    let bucket_size = keys.len().div_ceil(SPLIT_BUCKETS);
    let mut bucket_lower = lower.clone();
    let mut chunks = keys.chunks(bucket_size).peekable();
    while let Some(chunk) = chunks.next() {
        let bucket_upper = chunks.peek().map_or(upper.clone(), |next| next[0].clone());
        out.push(Range {
            lower: bucket_lower,
            upper: bucket_upper.clone(),
            mode: Mode::Fingerprint(fingerprint(chunk)),
        });
        bucket_lower = bucket_upper;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    struct Peer(BTreeSet<Key>);

    impl KeySource for Peer {
        fn keys(&self, lower: &Key, upper: &Key) -> anyhow::Result<Vec<Key>> {
            Ok(self
                .0
                .range(lower.clone()..upper.clone())
                .cloned()
                .collect())
        }
    }

    fn id(n: u64) -> Key {
        let mut key = n.to_be_bytes().to_vec();
        key.resize(almanac_common::entry::VERSION_KEY_LEN, 7);
        Key(key)
    }

    /// runs a session in memory. Returns the number of non-empty messages sent.
    fn sync(a: &mut Peer, b: &mut Peer) -> usize {
        let mut msg: (Vec<Range>, Vec<Key>, Vec<Key>) =
            (initial_ranges(a).unwrap(), vec![], vec![]);
        let mut to_b = true;
        let mut rounds = 0;
        loop {
            let (ranges, want, entries) = msg;
            if ranges.is_empty() && want.is_empty() && entries.is_empty() {
                return rounds;
            }
            rounds += 1;
            assert!(rounds < 100, "session doesn't terminate");

            let to: &mut Peer = if to_b { &mut *b } else { &mut *a };
            to.0.extend(entries);
            let outcome = reconcile(to, &ranges).unwrap();
            let send = want.into_iter().chain(outcome.send).collect();
            msg = (outcome.ranges, outcome.want, send);
            to_b = !to_b;
        }
    }

    #[test]
    fn converges() {
        let shared: BTreeSet<Key> = (0..5000).map(|i| id(i * 3)).collect();
        let mut a = Peer(shared.clone());
        let mut b = Peer(shared);
        for i in 0..20 {
            a.0.insert(id(i * 1000 + 1));
            b.0.insert(id(i * 777 + 2));
        }

        let rounds = sync(&mut a, &mut b);
        assert_eq!(a.0, b.0);
        assert!(rounds < 12, "took {rounds} rounds");

        // already in sync: one round trip
        assert_eq!(sync(&mut a, &mut b), 1);
    }

    /// Peers whose sets are `shared` plus some keys of their own each converge to their union.
    fn converge(shared: &[Key], mine: &[Key], theirs: &[Key]) -> usize {
        let mut a = Peer(shared.iter().chain(mine).cloned().collect());
        let mut b = Peer(shared.iter().chain(theirs).cloned().collect());
        let union: BTreeSet<Key> = a.0.union(&b.0).cloned().collect();
        let rounds = sync(&mut a, &mut b);
        assert_eq!(a.0, union);
        assert_eq!(b.0, union);
        rounds
    }

    #[test]
    fn settles_ranges_around_the_threshold() {
        let sizes = [
            KEYS_THRESHOLD - 1,
            KEYS_THRESHOLD,
            KEYS_THRESHOLD + 1,
            KEYS_THRESHOLD * SPLIT_BUCKETS,
            KEYS_THRESHOLD * SPLIT_BUCKETS + 1,
        ];
        for n in sizes {
            let keys: Vec<Key> = (0..n as u64).map(|i| id(i * 2)).collect();
            // one side has all of them, the other none
            converge(&[], &keys, &[]);
            converge(&[], &[], &keys);
            // they differ by one key, at either end or in the middle
            for extra in [0, n as u64, 2 * n as u64 + 1] {
                converge(&keys, &[id(extra * 2 + 1)], &[]);
                converge(&keys, &[], &[id(extra * 2 + 1)]);
            }
            // each has the keys at the threshold's edge the other lacks
            let (left, right) = keys.split_at(n / 2);
            converge(&[], left, right);
        }
    }

    #[test]
    fn random_sets_converge() {
        let mut rng = fastrand::Rng::with_seed(7);
        for _ in 0..300 {
            let mut pool: Vec<Key> = (0..rng.usize(0..3000)).map(|_| id(rng.u64(..))).collect();
            pool.sort();
            pool.dedup();
            rng.shuffle(&mut pool);
            let (mine, rest) = pool.split_at(rng.usize(0..=pool.len().min(200)));
            let (theirs, shared) = rest.split_at(rng.usize(0..=rest.len().min(200)));
            let rounds = converge(shared, mine, theirs);
            // a range is split until it holds at most the threshold's keys: a round trip per level
            assert!(rounds <= 12, "took {rounds} rounds");
        }
    }

    #[test]
    fn splits_cover_the_range_in_order() {
        for n in [KEYS_THRESHOLD + 1, 100, 513, 5000] {
            let keys: Vec<Key> = (0..n as u64).map(|i| id(i * 5 + 3)).collect();
            let mut out = Vec::new();
            split(&Key::min(), &Key::max(), keys.clone(), &mut out);
            assert!(!out.is_empty() && out.len() <= SPLIT_BUCKETS);
            assert_eq!(out[0].lower, Key::min());
            assert_eq!(out.last().unwrap().upper, Key::max());
            let peer = Peer(keys.iter().cloned().collect());
            let mut covered = Vec::new();
            for (bucket, next) in out.iter().zip(out.iter().skip(1)) {
                assert_eq!(bucket.upper, next.lower);
            }
            for bucket in &out {
                assert!(bucket.lower < bucket.upper);
                let inside = peer.keys(&bucket.lower, &bucket.upper).unwrap();
                assert!(!inside.is_empty());
                assert_eq!(bucket.mode, Mode::Fingerprint(fingerprint(&inside)));
                covered.extend(inside);
            }
            assert_eq!(covered, keys);
        }
    }

    #[test]
    fn fingerprints_ignore_order_and_tell_sets_apart() {
        let keys: Vec<Key> = (0..50).map(id).collect();
        let mut shuffled = keys.clone();
        fastrand::Rng::with_seed(1).shuffle(&mut shuffled);
        assert_eq!(fingerprint(&keys), fingerprint(&shuffled));
        assert_ne!(fingerprint(&keys), fingerprint(&keys[1..]));
        assert_ne!(fingerprint(&[]), fingerprint(&[Key::min()]));
        // the same key twice isn't the key once
        assert_ne!(fingerprint(&keys[..1]), fingerprint(&[id(0), id(0)]));
    }

    #[test]
    fn empty_peers() {
        let mut a = Peer(BTreeSet::new());
        let mut b = Peer((0..100).map(id).collect());
        sync(&mut a, &mut b);
        assert_eq!(a.0, b.0);
        let mut c = Peer(BTreeSet::new());
        sync(&mut b, &mut c);
        assert_eq!(b.0, c.0);
    }
}
