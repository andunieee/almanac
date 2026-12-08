# Signed entries and quorums: implementation guide

Status as of 2026-12-01. *Ledger* is a working name for what devices share: a program, its log,
and the quorum that says who may write to it.

| Part | Status |
|---|---|
| 1. Signed versions | done |
| 2. Quorum documents | to do |
| 3. Rules as CEL expressions | to do |
| 4. Devices that were offline across a quorum change | to do |
| 5. Joining a server-managed ledger | to do |
| 6. Peer-to-peer ledgers | later; keep in mind |

## 1. Signed versions (done)

Every version (`common::entry::Entry`) carries:

- `quorum: u64`: the quorum version its author made it under, 0 until there are quorums.
- `signature: Option<Signature>`: the author's ed25519 public key (its iroh key, 32 bytes)
  and the signature (64 bytes).

The signature covers `Entry::signed_bytes()`. That's the messagepack encoding of a fixed tag
followed by id, version, author prefix, quorum, kind, values and void. It includes everything
except the signature itself.

- **Signing:** `ribolita::Author` wraps the device's iroh secret key
  (`ribolita_node::net::author_of`). `RunEnvironment::new` takes one, and every version made
  here (add, edit, delete, revert) is signed.
- **Verifying:** `ribolita::verify` runs on every version `store_log` receives. Versions that
  fail are left out and logged:
  - bad signature
  - key whose prefix isn't the `author`
  - void version with contents
  - unsigned and published after `UNSIGNED_UNTIL` (2026-12-02), or unsigned and naming a
    quorum
- **Keys:** the signature and the quorum aren't part of the version key. Keys and sync
  reconciliation are unchanged. Section 4 shows why that matters.
- **Programs** get `Entry::program_bytes()`, which is the six fields they had before. Programs
  built before this change keep working, and rebuilt ones read it too (the new fields default).
- **Store format 2.** Opening an older store:
  - moves the log out of the `entries` table, where it lived before the tables were renamed
    (the old `ids` table is left unused on disk)
  - rebuilds the index
  - signs the unsigned versions this device authored, which doesn't change their keys.
    Versions by other devices stay unsigned until their authors migrate; they're accepted
    because they predate `UNSIGNED_UNTIL`.
- **Wire:** the ALPN is now `ribolita/sync/5`, so old and new nodes don't talk.

**Known gap:** signatures don't name the ledger. Someone holding two ledgers can copy a
version from one into the other. Once ledgers have one id on every device (today program ids
can differ, see `aliases` in the server), add that id to `signed_bytes`.

## 2. Quorum documents

A quorum is a document the server signs. It says who's in a ledger and what each member may
write:

```text
Quorum {
    ledger: LedgerId,
    version: u64,               // strictly increasing, from 1
    issued_at: u64,             // seconds
    server: [u8; 32],           // the key that signs every version of it
    mode: Managed,              // later: PeerToPeer (section 6)
    program: ModuleHash,        // the module to run; its WASM is fetched separately by hash
    accepts: Vec<Accepted>,     // older versions whose entries are still valid
    members: Vec<Member>,
}
Accepted { version: u64, until: Option<u64> }   // entries stamped with it, published up to `until`
Member { key: [u8; 32], name: String, rule: String /* CEL */, joined_at: u64 }
SignedQuorum { quorum: Quorum, signature: [u8; 64] }
```

- **Storage:** every version, in `Meta` under `quorum:` ++ big-endian version. The newest
  verified one is the current one. Keep old ones: they show the history, and peers ask for
  them.
- **Trust anchor:** the `server` key from the join QR (section 5). A quorum whose `server` or
  signature doesn't match is ignored. Only the server issues versions.
- **Exchange:** a new `Request::Quorum { ledger, have: u64 }` on the sync ALPN is answered with
  the newest `SignedQuorum` if it's newer than `have`. Peers ask for it before syncing entries,
  so a device that can't reach the server still gets the newest quorum from any peer that has
  it. After a quorum change, peers send `Request::QuorumChanged`, like `CatalogChanged`.
- **Connections:** the per-program API keys (`server/src/sync.rs`) go away. `Host::accept` and
  `Host::authorize` let a peer sync a ledger only if its key is a member. Pending devices
  (section 5) may only fetch the quorum.

### Validation happens when entries are applied, not when they're stored

`store_log` keeps checking signatures only. Whether a member was allowed to write a version is
decided when it's applied. The rule is in `run_entries`, before `execute`.

A version is valid under the current quorum `Q` if all of these hold:

1. its author's key is in `Q.members`
2. its `quorum` stamp is `Q.version`, or an `Accepted` entry of `Q.accepts` whose `until`, if
   set, is at or after the version's publishing time (`version.secs()`)
3. the member's `rule` in `Q` accepts it (section 3)

Notes on this rule:

- Rules always come from the *current* quorum. The stamp only says whether the author knew a
  recent enough quorum. So the outcome depends only on (log, current quorum), and every peer
  with the same quorum reaches the same state.
- An invalid version is a no-op and is recorded under `failed:`, exactly like a program
  rejection. It stays in the log and still syncs.
- Versions made here are checked the same way first, so `add`/`edit` fail right away
  (`RunError::Rejected`).
- A new current quorum invalidates the state, the same way a new module does:
  `META_MODULE` → also record the quorum version that built the state, and `replay()` when it
  differs. If replaying everything gets too slow, replay from the snapshot before the oldest
  entry whose validity changed. As a first version, replay everything.
- Versions from before quorums (`quorum == 0`) are valid while `Q.accepts` contains version 0.
  The first quorum of an existing ledger should accept 0 with an `until` of its issue date.

Don't filter at store time. A peer with an older quorum would drop versions by members it
doesn't know yet, and its log would never converge. If spam from non-members becomes a problem,
drop versions whose key was never in *any* quorum version known here, and accept that they're
fetched again once the quorum arrives.

## 3. Rules as CEL expressions

Each member has one CEL expression. The `cel` crate (0.15) is already compiled in through
`hypereffect`.

Bindings, all derived from the log and the quorum, never from the clock or the device:

| name | value |
|---|---|
| `entry` | the version: `id`, `version`, `when` (secs), `kind`, `values` (map), `void`, `quorum` |
| `previous` | the version it replaces (the newest before it), or `null` for a new entry |
| `creator` | the name of the member who made the entry's first version |
| `author` | the author's `name` and `key` (hex) |

Examples:

```cel
entry.kind in ['sale', 'refund']                                    // create these kinds only
previous == null                                                    // never edit or delete
!entry.void || creator == author.name                               // delete only your own
previous == null || previous.kind in ['sale'] && creator == author.name
true                                                                // anything (admins)
```

- Compile every rule once per quorum version. A rule that doesn't compile rejects everything,
  and the dashboard refuses to issue such a quorum.
- Evaluate it with a cost limit, like WASM fuel.

## 4. Devices that were offline across a quorum change

Device D has quorum v4 and makes versions stamped v4 while offline. Meanwhile the server issues
v5 (members changed, rules changed). v5 may or may not accept v4.

When D reconnects, to the server or to any peer that has v5:

1. **Get the quorum first.** `Request::Quorum`, verify it, store v5, make it current. Replay:
   D's own state now shows which of its versions v5 rejects.
2. **Pull entries before pushing.** Sync normally. D learns about versions others published
   while it was away.
3. **Re-stamp D's own stale versions.** Take every version D authored that is the newest of its
   entry and whose stamp v5 doesn't accept:
   - If v5 rejects it on its merits (D isn't a member any more, or its rule refuses it), drop
     it: leave it in the log as a no-op, and show the user which entries were rejected.
   - If it would be valid with a fresh stamp, re-stamp it: a new version with the same id,
     kind, values and void, stamped v5, signed again.
4. **Push.** The re-stamped versions sync like any other.

The re-stamp is a new version, with a version id placed right after the original's:

- same second and counter
- random bits strictly greater than the original's
- if the original's random bits are `0xffff`, the next counter instead

Why not just re-sign in place: signature and stamp aren't in the version key. A re-signed
version would have the original's key, so a peer that already got the v4 copy, say from D
over BLE, would never fetch the v5 one. Reconciliation goes by keys. Their logs would differ
forever.

Why not publish the re-stamp *now*: that would make D's week-old edit beat edits others made in
between. Placing it right after the original keeps D's edit exactly as old as it was. It beats
the original, which matters because the newest version is the entry, and it loses to anything
that already beat the original.

Notes:

- Re-stamping is mechanical. D needs nothing beyond v5 and its own log. It can happen
  automatically on quorum change, or behind a button that lists what would be re-stamped and
  what was rejected.
- The v4 versions stay in every log as superseded no-ops, which keeps the log append-only.
- Revoked devices can't re-stamp into a quorum they're not in, and they can't backdate their
  way past `until` either. A stamp of v4 with `until` set means "made while v4 was current,"
  but publishing times are the author's claim. A revoked device can still forge a v4 stamp
  dated before `until`. If that matters, don't let v5 accept v4 at all when revoking: make the
  revoking quorum accept nothing older.

## 5. Joining a server-managed ledger

1. The server dashboard shows a QR code:
   `ribolita://join?server=<endpoint id>&ledger=<id>&invite=<one-time code>`.
2. The device scans it, connects over iroh, and sends `Request::Join { ledger, invite, name }`.
   `name` is the one it picked for itself.
3. The server records it as pending. The dashboard lists it with its key, so the admin can check
   it against the device's screen. The admin approves it, gives it a name and a rule, and the
   server issues the next quorum version with it as a member.
4. The device, still connected, gets `QuorumChanged`, fetches the quorum, finds itself in it,
   and starts syncing: with the server, and with any member it finds over mDNS or BLE.

The dashboard is a hyperb app served from the server's iroh endpoint
(`hyperb://<endpoint id>/admin`, hyperb SPEC §1.4). It covers:

- pending devices, approval
- names and rules
- revoking members
- the accepted older versions
- uploading a new module, which issues a new quorum version

Admin access needs its own check, e.g. admin keys in the server's config, which the hyperb
renderer's iroh key is checked against.

## 6. Peer-to-peer ledgers (later)

Not built now. To avoid ruling it out:

- The quorum gets `mode: PeerToPeer { admins: Vec<key> }`. With several writers, it becomes a
  CRDT, e.g. Automerge, in which every change is signed by an admin and applied only if valid.
  Automerge has neither signatures nor access control built in.
- A u64 version doesn't order concurrent changes. Entries would stamp the hash of the quorum
  state (its heads) instead.
  - Open decision: change `quorum: u64` to opaque bytes now, so it doesn't take another store
    format later?
  - Validation rule 2 then becomes "the stamp is a state the current one descends from and
    accepts".
- Keep validation depending only on (log, current quorum). That's what lets peers converge
  without a server.

## Open questions

- The final name for "ledger".
- `quorum` on entries: a u64 or opaque bytes (section 6)?
- Re-stamp automatically, or only after the user confirms?
- Should replaying after a quorum change start from a snapshot rather than from scratch?
