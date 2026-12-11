//! Runs a sync session (see [`rigatonn::sync`]) over any byte stream.
//!
//! Frames are a little-endian `u32` length followed by messagepack. Peers alternate [`Turn`]s,
//! the initiator first. A peer that receives an empty turn and has nothing left to send ends
//! the session by closing its side; the other peer then reads end-of-stream.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rigatonn::sync::{self, Key, Turn};
use rigatonn::{RunEnvironment, Store};
use rigatonn_common::entry::PeerPrefix;
use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub type SharedEnv<S> = Arc<Mutex<RunEnvironment<S>>>;

/// Big enough for a program's WASM.
const MAX_FRAME: usize = 64 * 1024 * 1024;
/// Entries per turn; the rest are sent in later turns.
const MAX_ENTRIES_PER_TURN: usize = 256;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncStats {
    /// entries received that were new and got stored
    pub received: usize,
    pub sent: usize,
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
/// coming from `peer`, but not applied: call [`RunEnvironment::catch_up`] afterwards.
pub async fn sync_session<S: Store + 'static>(
    env: &SharedEnv<S>,
    mut r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
    initiator: bool,
    peer: PeerPrefix,
) -> anyhow::Result<SyncStats> {
    let mut stats = SyncStats::default();
    let mut outbox: VecDeque<Key> = VecDeque::new();

    if initiator {
        let ranges = sync::initial_ranges(&*lock(env))?;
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

        let reply = {
            let mut env = lock(env);
            if !turn.entries.is_empty() {
                stats.received += env.store_log(turn.entries, peer)?.len();
            }
            let outcome = sync::reconcile(&*env, &turn.ranges)?;
            outbox.extend(turn.want);
            outbox.extend(outcome.send);
            let keys: Vec<Key> = outbox
                .drain(..outbox.len().min(MAX_ENTRIES_PER_TURN))
                .collect();
            Turn {
                ranges: outcome.ranges,
                want: outcome.want,
                entries: env.log_for_sync(&keys)?,
            }
        };
        stats.sent += reply.entries.len();
        sent_empty = reply.is_empty();
        write_frame(&mut w, &reply).await?;
    }

    w.shutdown().await.ok();
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigatonn::{
        Author, MemStore, Query,
        testing::{COUNTER_WAT, PROGRAM, modules},
    };
    use rigatonn_common::entry::Entry;

    fn author(peer: u8) -> Author {
        Author::from_secret([peer; 32])
    }

    fn prefix(peer: u8) -> PeerPrefix {
        author(peer).prefix()
    }

    fn env(peer: u8) -> SharedEnv<MemStore> {
        // all in the same ledger, which peer 1 leads
        let ledger = rigatonn::testing::ledger(&author(1), COUNTER_WAT.as_bytes());
        let mut env = RunEnvironment::join(
            std::path::Path::new(""),
            &modules(COUNTER_WAT.as_bytes()),
            author(peer),
            ledger,
        )
        .unwrap();
        env.snapshot_interval = 50;
        Arc::new(Mutex::new(env))
    }

    async fn sync(a: &SharedEnv<MemStore>, b: &SharedEnv<MemStore>) -> (SyncStats, SyncStats) {
        let (a_io, b_io) = tokio::io::duplex(64 * 1024);
        let (a_r, a_w) = tokio::io::split(a_io);
        let (b_r, b_w) = tokio::io::split(b_io);
        let (pa, pb) = (lock(a).peer(), lock(b).peer());
        let (sa, sb) = tokio::join!(
            sync_session(a, a_r, a_w, true, pb),
            sync_session(b, b_r, b_w, false, pa)
        );
        lock(a).catch_up().unwrap();
        lock(b).catch_up().unwrap();
        (sa.unwrap(), sb.unwrap())
    }

    fn all(env: &SharedEnv<MemStore>) -> Vec<Entry> {
        lock(env).entries(Query::ALL).unwrap()
    }

    fn state(env: &SharedEnv<MemStore>) -> String {
        lock(env).state_json(&PROGRAM, "").unwrap().to_string()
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
                .add(&PROGRAM, kind.into(), vec![], Some(1000 + i))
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
        assert_eq!(lock(&a).state_json(&PROGRAM, "c").unwrap(), 700);

        // nothing left to exchange
        let (sa, sb) = sync(&a, &b).await;
        assert_eq!((sa.received, sb.received), (0, 0));
    }

    #[tokio::test]
    async fn edits_and_deletes_converge() {
        let (a, b, c) = (env(1), env(2), env(3));
        let x = lock(&a)
            .add(&PROGRAM, "x".into(), vec![], Some(10))
            .unwrap();
        let y = lock(&a)
            .add(&PROGRAM, "y".into(), vec![], Some(20))
            .unwrap();
        sync(&a, &b).await;

        // both edit `x` offline: the one published last wins on both. b also deletes `y`
        let (from_a, _) = lock(&a)
            .edit(&PROGRAM, x.id, None, "from-a".into(), vec![])
            .unwrap();
        let (from_b, _) = lock(&b)
            .edit(&PROGRAM, x.id, None, "from-b".into(), vec![])
            .unwrap();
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
}
