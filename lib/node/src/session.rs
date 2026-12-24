//! Runs a sync session (see [`almanac::sync`]) over any byte stream.
//!
//! Frames are a little-endian `u32` length followed by messagepack. Peers alternate [`Turn`]s,
//! the initiator first. A peer that receives an empty turn and has nothing left to send ends
//! the session by closing its side; the other peer then reads end-of-stream.
//!
//! Each peer first says the cutoff of its config and whether its log is settled against it (see
//! [`almanac::Cutoff`]), which makes the session one of two kinds:
//!
//! - Two settled peers sync what's made since the cutoff: each takes what it lacks, and keeps
//!   what the rule allows.
//! - Otherwise, if their cutoffs are the same, they reconcile what's made before it. A peer
//!   that isn't settled takes what it lacks as it is; when the other is settled, it also drops
//!   what the other doesn't have, and then it may be settled. A settled peer takes nothing.
//!
//! Peers whose configs differ don't sync until they follow the same one.
//!
//! A peer can't keep a session going forever: it fails once the peer sent ranges in more turns
//! than any reconciliation needs ([`MAX_RANGE_TURNS`]), or sent too many turns that bring
//! nothing ([`MAX_IDLE_TURNS`]). Each version is sent once per session, however often it's
//! asked for.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use almanac::sync::{self, Key, KeySource, Turn};
use almanac::{Cutoff, RunEnvironment, Store};
use almanac_common::entry::PeerPrefix;
use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub type SharedEnv<S> = Arc<Mutex<RunEnvironment<S>>>;

/// Big enough for a state module's WASM.
const MAX_FRAME: usize = 64 * 1024 * 1024;
/// Entries per turn; the rest are sent in later turns.
const MAX_ENTRIES_PER_TURN: usize = 256;
/// The most turns of the peer's that carry ranges. Each round trip splits a range into
/// [`sync::SPLIT_BUCKETS`] until it holds [`sync::KEYS_THRESHOLD`] keys, so even 2^64 keys take
/// about 15 levels, the peer sending ranges on half of them: only a malicious peer sends more.
const MAX_RANGE_TURNS: usize = 64;
/// The most turns of the peer's that bring nothing: no ranges, no new versions, and nothing
/// to send back. An honest peer only sends one when a version it sends got here some other
/// way meanwhile.
const MAX_IDLE_TURNS: usize = 16;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncStats {
    /// entries received that were new and got stored
    pub received: usize,
    pub sent: usize,
    /// what the session did besides
    pub outcome: Outcome,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// both logs were settled: everything synced
    #[default]
    Synced,
    /// this peer's log was settled from the peer's, or tried to: it syncs again
    Settled(bool),
    /// the peer's log was settled from this one's
    Taught,
    /// their configs differ, or neither log is settled: nothing was synced
    Skipped,
}

/// What each peer says first.
#[derive(Debug, Serialize, serde::Deserialize)]
struct Hello {
    cutoff: Option<Cutoff>,
    settled: bool,
}

/// Which part this peer has in a session.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// both are settled: what's made since the cutoff syncs
    New,
    /// what's made before the cutoff is reconciled: this peer is settled, the peer is
    /// (`settled`), or neither is
    Old { mine: bool, theirs: bool },
}

pub async fn write_frame<T: Serialize>(
    w: &mut (impl AsyncWrite + Unpin),
    frame: &T,
) -> anyhow::Result<()> {
    let bytes = rmp_serde::to_vec(frame)?;
    anyhow::ensure!(bytes.len() <= MAX_FRAME, "sync frame too large");
    w.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

/// Reads the next frame, or `None` at end of stream.
pub async fn read_frame<T: DeserializeOwned>(
    r: &mut (impl AsyncRead + Unpin),
) -> anyhow::Result<Option<T>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let len = u32::from_le_bytes(len) as usize;
    anyhow::ensure!(len <= MAX_FRAME, "sync frame too large");
    let mut bytes = vec![0u8; len];
    r.read_exact(&mut bytes).await?;
    Ok(Some(rmp_serde::from_slice(&bytes)?))
}

fn lock<S: Store>(env: &SharedEnv<S>) -> std::sync::MutexGuard<'_, RunEnvironment<S>> {
    env.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reconciles the local log with the peer's over `r`/`w`. Received versions are stored as
/// coming from `peer`, but not applied: call [`RunEnvironment::catch_up`] afterwards. `received`
/// is told how many came so far, as they come.
pub async fn sync_session<S: Store + 'static>(
    env: &SharedEnv<S>,
    mut r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
    initiator: bool,
    peer: PeerPrefix,
    received: impl Fn(usize),
) -> anyhow::Result<SyncStats> {
    let mut stats = SyncStats::default();
    let mine = {
        let env = lock(env);
        Hello {
            cutoff: env.config().cutoff,
            settled: env.settled()?,
        }
    };
    write_frame(&mut w, &mine).await?;
    let Some(theirs) = read_frame::<Hello>(&mut r).await? else {
        anyhow::bail!("peer closed the sync session early");
    };
    if mine.cutoff != theirs.cutoff {
        w.shutdown().await.ok();
        stats.outcome = Outcome::Skipped;
        return Ok(stats);
    }
    let part = match (mine.settled, theirs.settled) {
        (true, true) => Part::New,
        (mine, theirs) => Part::Old { mine, theirs },
    };
    let keys = |env: &RunEnvironment<S>, lower: &Key, upper: &Key| match part {
        Part::New => env.keys(lower, upper),
        Part::Old { .. } => env.standing().keys(lower, upper),
    };
    let reconcile = |env: &RunEnvironment<S>, ranges: &[sync::Range]| match part {
        Part::New => sync::reconcile(env, ranges),
        Part::Old { .. } => sync::reconcile(&env.standing(), ranges),
    };
    let (takes, drops) = match part {
        Part::New => (true, false),
        Part::Old { mine, theirs } => (!mine, !mine && theirs),
    };
    // what this peer has that a settled peer doesn't, which it drops
    let mut extra: Vec<Key> = Vec::new();
    let mut outbox: VecDeque<Key> = VecDeque::new();
    // what's been queued to send, so nothing is sent twice
    let mut queued: HashSet<Key> = HashSet::new();
    let (mut range_turns, mut idle_turns) = (0, 0);

    if initiator {
        let all = keys(&lock(env), &Key::min(), &Key::max())?;
        let ranges = vec![sync::describe(Key::min(), Key::max(), all)];
        write_frame(
            &mut w,
            &Turn {
                ranges,
                ..Turn::default()
            },
        )
        .await?;
    }

    let mut sent_empty = false;
    loop {
        let Some(turn) = read_frame::<Turn>(&mut r).await? else {
            anyhow::ensure!(sent_empty, "peer closed the sync session early");
            break;
        };
        if turn.is_empty() && outbox.is_empty() {
            break;
        }

        if !turn.ranges.is_empty() {
            range_turns += 1;
            anyhow::ensure!(
                range_turns <= MAX_RANGE_TURNS,
                "peer sent ranges in more than {MAX_RANGE_TURNS} turns"
            );
        }
        let mut stored = 0;
        let reply = {
            let mut env = lock(env);
            if !turn.entries.is_empty() && takes {
                let settling = part != Part::New;
                stored = (env.store_log(turn.entries, peer, settling)?).len();
                stats.received += stored;
            }
            let outcome = reconcile(&env, &turn.ranges)?;
            let fresh = turn.want.into_iter().chain(outcome.send);
            match drops {
                true => extra.extend(fresh),
                false => outbox.extend(fresh.filter(|key| queued.insert(key.clone()))),
            }
            let keys: Vec<Key> = outbox
                .drain(..outbox.len().min(MAX_ENTRIES_PER_TURN))
                .collect();
            let reply = Turn {
                ranges: outcome.ranges,
                want: outcome.want,
                entries: env.log_for_sync(&keys)?,
            };
            if turn.ranges.is_empty() && stored == 0 && reply.is_empty() {
                idle_turns += 1;
                anyhow::ensure!(
                    idle_turns <= MAX_IDLE_TURNS,
                    "peer sent more than {MAX_IDLE_TURNS} turns that bring nothing"
                );
            }
            reply
        };
        if stored > 0 {
            received(stats.received);
        }
        stats.sent += reply.entries.len();
        sent_empty = reply.is_empty();
        write_frame(&mut w, &reply).await?;
    }

    w.shutdown().await.ok();
    stats.outcome = match part {
        Part::New => Outcome::Synced,
        Part::Old { mine: false, .. } => Outcome::Settled(lock(env).settle_without(&extra)?),
        Part::Old { mine: true, .. } => Outcome::Taught,
    };
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use almanac::{
        Author, MemStore, Query,
        testing::{COUNTER_WAT, modules},
    };
    use almanac_common::entry::Entry;

    fn author(peer: u8) -> Author {
        Author::from_secret([peer; 32])
    }

    fn prefix(peer: u8) -> PeerPrefix {
        author(peer).prefix()
    }

    fn env(peer: u8) -> SharedEnv<MemStore> {
        // all in the same ledger, which peer 1 leads
        let ledger = almanac::testing::ledger(&author(1), COUNTER_WAT.as_bytes());
        let mut env = RunEnvironment::join(
            std::path::Path::new(""),
            &modules(COUNTER_WAT.as_bytes()),
            author(peer),
            ledger,
        )
        .unwrap();
        env.snapshots = almanac::Snapshots {
            every: 50,
            oldest: 400,
            gaps: &[],
        };
        Arc::new(Mutex::new(env))
    }

    async fn sync(a: &SharedEnv<MemStore>, b: &SharedEnv<MemStore>) -> (SyncStats, SyncStats) {
        let (a_io, b_io) = tokio::io::duplex(64 * 1024);
        let (a_r, a_w) = tokio::io::split(a_io);
        let (b_r, b_w) = tokio::io::split(b_io);
        let (pa, pb) = (lock(a).peer(), lock(b).peer());
        let (sa, sb) = tokio::join!(
            sync_session(a, a_r, a_w, true, pb, |_| {}),
            sync_session(b, b_r, b_w, false, pa, |_| {})
        );
        lock(a).catch_up().unwrap();
        lock(b).catch_up().unwrap();
        (sa.unwrap(), sb.unwrap())
    }

    fn all(env: &SharedEnv<MemStore>) -> Vec<Entry> {
        lock(env).entries(Query::ALL).unwrap()
    }

    fn state(env: &SharedEnv<MemStore>) -> String {
        lock(env).state_json("").unwrap().to_string()
    }

    #[tokio::test]
    async fn devices_converge() {
        let (a, b, c) = (env(1), env(2), env(3));
        // created on different devices at interleaved times, so every merge rolls back
        for i in 0..700u64 {
            let (target, kind) = match i % 3 {
                0 => (&a, "a"),
                1 => (&b, "bb"),
                _ => (&c, "ccc"),
            };
            lock(target)
                .add(kind.into(), vec![], Some(1000 + i))
                .unwrap();
        }

        let (sa, sb) = sync(&a, &b).await;
        assert_eq!(sa.received, sb.sent);
        assert_eq!(sa.received + sb.received, 700 / 3 * 2 + 1);
        sync(&b, &c).await;
        sync(&c, &a).await;

        assert_eq!(all(&a).len(), 700);
        assert_eq!(all(&a), all(&b));
        assert_eq!(all(&b), all(&c));
        assert_eq!(state(&a), state(&b));
        assert_eq!(state(&b), state(&c));
        assert_eq!(lock(&a).state_json("c").unwrap(), 700);

        // nothing left to exchange
        let (sa, sb) = sync(&a, &b).await;
        assert_eq!((sa.received, sb.received), (0, 0));
    }

    #[tokio::test]
    async fn edits_and_deletes_converge() {
        let (a, b, c) = (env(1), env(2), env(3));
        let x = lock(&a).add("x".into(), vec![], Some(10)).unwrap();
        let y = lock(&a).add("y".into(), vec![], Some(20)).unwrap();
        sync(&a, &b).await;

        // both edit `x` offline: the one published last wins on both. b also deletes `y`
        let (from_a, _) = lock(&a).edit(x.id, None, "from-a".into(), vec![]).unwrap();
        let (from_b, _) = lock(&b).edit(x.id, None, "from-b".into(), vec![]).unwrap();
        lock(&b).delete(y.id).unwrap();
        sync(&b, &a).await;

        assert_eq!(all(&a), all(&b));
        assert_eq!(state(&a), state(&b));
        let kinds: Vec<String> = all(&a).into_iter().map(|e| e.kind).collect();
        // within the same second their clocks' random bits settle it
        let last = std::cmp::max_by_key(from_a, from_b, |e| e.version_key());
        assert_eq!(kinds, vec![last.kind]);
        assert!(lock(&a).get_entry(y.id).unwrap().unwrap().void);

        // every version travels, and peers remember who handed them each one
        sync(&a, &c).await;
        let history = lock(&c).history(x.id).unwrap();
        assert_eq!(history.len(), 3);
        assert!(history.iter().all(|v| v.from == prefix(1)));
        let authors: Vec<PeerPrefix> = history.iter().map(|v| v.entry.author).collect();
        assert_eq!(authors[0], prefix(1));
        assert_eq!(authors[2], last.author);
        assert_eq!(all(&a), all(&c));
    }

    #[tokio::test]
    async fn logs_settle_before_they_sync() {
        let (a, b, c) = (env(1), env(2), env(3));
        lock(&a).add("a".into(), vec![], Some(10)).unwrap();
        sync(&a, &b).await;
        // b makes a version the leader never gets before it changes the rule
        lock(&b).add("bb".into(), vec![], Some(20)).unwrap();
        // a second later, so the leader's clock is past it
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        {
            let mut a = lock(&a);
            a.reconfigure(|c| c.rule = "true || false".into(), &Default::default())
                .unwrap();
        }
        let lineage = lock(&a).lineage().clone();
        for env in [&b, &c] {
            lock(env).follow(lineage.clone(), &Default::default()).unwrap();
        }
        assert!(!lock(&b).settled().unwrap() && !lock(&c).settled().unwrap());

        // two unsettled logs take what the other has from before, and drop nothing
        let (sb, _) = sync(&b, &c).await;
        assert_eq!(sb.outcome, Outcome::Settled(false));
        assert_eq!(all(&c).len(), 2);

        // the leader's stands: c takes nothing new from it, and drops what it doesn't have
        let (sc, sa) = sync(&c, &a).await;
        assert_eq!((sc.outcome, sa.outcome), (Outcome::Settled(true), Outcome::Taught));
        assert_eq!(all(&c), all(&a));
        assert_eq!(state(&c), state(&a));

        // settled, they sync what's made since
        lock(&c).add("ccc".into(), vec![], None).unwrap();
        let (sc, _) = sync(&c, &a).await;
        assert_eq!((sc.outcome, sc.sent), (Outcome::Synced, 1));
        assert_eq!(all(&a).len(), 2);
        // and with b only once it's settled too
        lock(&a).add("a".into(), vec![], None).unwrap();
        let (sb, _) = sync(&b, &a).await;
        assert_eq!(sb.outcome, Outcome::Settled(true));
        sync(&b, &a).await;
        assert_eq!(all(&b), all(&a));
    }

    /// The other end of a session with `env`, which this side drives by hand: `env` answers
    /// (it doesn't initiate).
    fn answering(
        env: &SharedEnv<MemStore>,
        from: PeerPrefix,
    ) -> (
        tokio::task::JoinHandle<anyhow::Result<SyncStats>>,
        tokio::io::DuplexStream,
    ) {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let env = env.clone();
        let session = tokio::spawn(async move {
            let (r, w) = tokio::io::split(theirs);
            sync_session(&env, r, w, false, from, |_| {}).await
        });
        (session, ours)
    }

    /// Says hello by hand, as a settled peer with the same config, and reads the other end's.
    async fn greet(io: &mut (impl AsyncRead + AsyncWrite + Unpin)) {
        let hello = Hello {
            cutoff: None,
            settled: true,
        };
        write_frame(io, &hello).await.unwrap();
        let theirs = read_frame::<Hello>(io).await.unwrap().unwrap();
        assert!(theirs.cutoff.is_none() && theirs.settled);
    }

    #[tokio::test]
    async fn a_peer_that_hangs_up_early_fails_the_session() {
        let a = env(1);
        lock(&a).add("a".into(), vec![], Some(10)).unwrap();
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(ours);
        // the other end reads the opening turn and goes away without answering
        let peer = tokio::spawn(async move {
            let mut io = theirs;
            greet(&mut io).await;
            read_frame::<Turn>(&mut io).await.unwrap().unwrap()
        });
        let result = sync_session(&a, r, w, true, prefix(2), |_| {}).await;
        assert!(!peer.await.unwrap().ranges.is_empty());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("closed the sync session early"), "{err}");
    }

    #[tokio::test]
    async fn asking_for_what_it_lacks_gets_nothing() {
        let a = env(1);
        lock(&a).add("a".into(), vec![], Some(10)).unwrap();
        let (session, mut io) = answering(&a, prefix(2));
        greet(&mut io).await;
        let unknown = Key(vec![0x42; almanac_common::entry::VERSION_KEY_LEN]);
        let ask = Turn {
            want: vec![unknown],
            ..Turn::default()
        };
        write_frame(&mut io, &ask).await.unwrap();
        // it has nothing to send for it, and nothing else to say
        let reply = read_frame::<Turn>(&mut io).await.unwrap().unwrap();
        assert!(reply.is_empty());
        write_frame(&mut io, &Turn::default()).await.unwrap();
        assert!(read_frame::<Turn>(&mut io).await.unwrap().is_none());
        assert_eq!(session.await.unwrap().unwrap(), SyncStats::default());
    }

    #[tokio::test]
    async fn forged_versions_are_left_out() {
        let (a, b) = (env(1), env(2));
        let mut forged = lock(&a).add("a".into(), vec![], Some(10)).unwrap();
        forged.kind = "bb".into();
        let (session, mut io) = answering(&b, prefix(1));
        greet(&mut io).await;
        let push = Turn {
            entries: vec![forged],
            ..Turn::default()
        };
        write_frame(&mut io, &push).await.unwrap();
        let reply = read_frame::<Turn>(&mut io).await.unwrap().unwrap();
        assert!(reply.is_empty());
        write_frame(&mut io, &Turn::default()).await.unwrap();
        assert!(read_frame::<Turn>(&mut io).await.unwrap().is_none());
        assert_eq!(session.await.unwrap().unwrap().received, 0);
        lock(&b).catch_up().unwrap();
        assert!(all(&b).is_empty());
    }

    #[tokio::test]
    async fn more_than_a_turn_of_entries_travels_in_several() {
        let (a, b) = (env(1), env(2));
        let n = MAX_ENTRIES_PER_TURN * 2 + 1;
        for i in 0..n as u64 {
            lock(&a).add("a".into(), vec![], Some(1000 + i)).unwrap();
        }
        // told that b has nothing, a sends all it has, a turn's worth at a time, as long as b
        // answers
        let (session, mut io) = answering(&a, prefix(2));
        greet(&mut io).await;
        let open = Turn {
            ranges: vec![sync::Range {
                lower: Key::min(),
                upper: Key::max(),
                mode: sync::Mode::Keys(Vec::new()),
            }],
            ..Turn::default()
        };
        write_frame(&mut io, &open).await.unwrap();
        let mut sizes = Vec::new();
        while let Some(turn) = read_frame::<Turn>(&mut io).await.unwrap() {
            assert!(turn.ranges.is_empty() && turn.want.is_empty());
            if turn.entries.is_empty() {
                break;
            }
            sizes.push(turn.entries.len());
            lock(&b).store_log(turn.entries, prefix(1), false).unwrap();
            write_frame(&mut io, &Turn::default()).await.unwrap();
        }
        assert_eq!(sizes, [MAX_ENTRIES_PER_TURN, MAX_ENTRIES_PER_TURN, 1]);
        assert_eq!(session.await.unwrap().unwrap().sent, n);
        lock(&b).catch_up().unwrap();
        assert_eq!(all(&a), all(&b));
    }

    #[tokio::test]
    async fn a_peer_that_never_settles_is_turned_away() {
        let a = env(1);
        for i in 0..100 {
            lock(&a).add("a".into(), vec![], Some(10 + i)).unwrap();
        }
        let (session, mut io) = answering(&a, prefix(2));
        greet(&mut io).await;
        // it sends the same fingerprint that never matches, however often it's split
        let mut turns = 0;
        let err = loop {
            let turn = Turn {
                ranges: vec![sync::Range {
                    lower: Key::min(),
                    upper: Key::max(),
                    mode: sync::Mode::Fingerprint([0; 16]),
                }],
                ..Turn::default()
            };
            if write_frame(&mut io, &turn).await.is_err()
                || read_frame::<Turn>(&mut io).await.unwrap_or(None).is_none()
            {
                break session.await.unwrap().unwrap_err().to_string();
            }
            turns += 1;
        };
        assert_eq!(turns, MAX_RANGE_TURNS);
        assert!(err.contains("ranges in more than"), "{err}");
    }

    #[tokio::test]
    async fn a_peer_that_asks_again_and_again_is_turned_away() {
        let a = env(1);
        let entry = lock(&a).add("a".into(), vec![], Some(10)).unwrap();
        let (session, mut io) = answering(&a, prefix(2));
        greet(&mut io).await;
        // it gets the version the first time it asks, and nothing after
        let mut got = 0;
        let err = loop {
            let turn = Turn {
                want: vec![Key::of(&entry)],
                ..Turn::default()
            };
            if write_frame(&mut io, &turn).await.is_err() {
                break session.await.unwrap().unwrap_err().to_string();
            }
            match read_frame::<Turn>(&mut io).await.unwrap_or(None) {
                Some(reply) => got += reply.entries.len(),
                None => break session.await.unwrap().unwrap_err().to_string(),
            }
        };
        assert_eq!(got, 1);
        assert!(err.contains("bring nothing"), "{err}");
    }
}
