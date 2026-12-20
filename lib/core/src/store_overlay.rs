use std::any::Any;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::Arc;

use crate::store::{ReadTxn, Store, Table, Visitor, WriteTxn};

/// The changes made to one table on top of what's under it: rows written (`None` for those
/// deleted), and prefixes cleared, which hide every row under them that's below.
#[derive(Default, Clone)]
struct Changes {
    rows: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// no row of `rows` is under one of these: clearing drops them
    cleared: Vec<Vec<u8>>,
}

/// What a key is, as far as one layer of changes knows.
enum Found<'a> {
    Row(&'a [u8]),
    Gone,
    /// the layer doesn't change it: it's what's under it
    Under,
}

impl Changes {
    fn find(&self, key: &[u8]) -> Found<'_> {
        match self.rows.get(key) {
            Some(Some(value)) => Found::Row(value),
            Some(None) => Found::Gone,
            None if self.cleared_at(key).is_some() => Found::Gone,
            None => Found::Under,
        }
    }

    /// The prefix cleared that `key` is under, if any.
    fn cleared_at(&self, key: &[u8]) -> Option<&[u8]> {
        self.cleared
            .iter()
            .find(|p| key.starts_with(p))
            .map(Vec::as_slice)
    }

    fn put(&mut self, key: &[u8], value: Option<&[u8]>) {
        self.rows.insert(key.to_vec(), value.map(<[u8]>::to_vec));
    }

    fn clear(&mut self, prefix: &[u8]) {
        self.rows.retain(|k, _| !k.starts_with(prefix));
        if self.cleared_at(prefix).is_none() {
            self.cleared.retain(|p| !p.starts_with(prefix));
            self.cleared.push(prefix.to_vec());
        }
    }

    /// Puts `newer`'s changes on top of these.
    fn merge(&mut self, newer: Changes) {
        // its rows came after its clears, which dropped the ones before
        for prefix in &newer.cleared {
            self.clear(prefix);
        }
        self.rows.extend(newer.rows);
    }
}

type Layer = [Changes; Table::ALL.len()];

fn index(table: Table) -> usize {
    Table::ALL.iter().position(|t| *t == table).unwrap()
}

/// The first key after every key under `prefix`, if there is one.
pub(crate) fn after_prefix(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut next = prefix.to_vec();
    while let Some(last) = next.pop() {
        if last < u8::MAX {
            next.push(last + 1);
            return Some(next);
        }
    }
    None
}

/// Visits the rows of `table` from `from`, as `layers` (newest first) have them on top of
/// `base`. What a layer cleared is skipped in what's under it without reading it, so a table
/// cleared and written again costs what was written, not what it had.
fn visit(
    layers: &[&Layer],
    base: &dyn ReadTxn,
    table: Table,
    from: &[u8],
    f: &mut Visitor<'_>,
) -> anyhow::Result<()> {
    let layers: Vec<&Changes> = layers.iter().map(|l| &l[index(table)]).collect();
    let find = |key: &[u8]| {
        for layer in &layers {
            match layer.find(key) {
                Found::Under => continue,
                found => return found,
            }
        }
        Found::Under
    };
    // the keys the layers have rows for, in order, each once
    let mut keys: Vec<&Vec<u8>> = layers
        .iter()
        .flat_map(|l| l.rows.range(from.to_vec()..).map(|(k, _)| k))
        .collect();
    keys.sort();
    keys.dedup();
    let mut keys = keys.into_iter().peekable();

    let mut stopped = false;
    let mut cursor = Some(from.to_vec());
    while let Some(start) = cursor.take() {
        base.visit(table, &start, &mut |key, value| {
            while let Some(written) = keys.next_if(|k| k.as_slice() < key) {
                if let Found::Row(row) = find(written)
                    && f(written, row).is_break()
                {
                    stopped = true;
                    return ControlFlow::Break(());
                }
            }
            keys.next_if(|k| k.as_slice() == key);
            let flow = match find(key) {
                Found::Row(row) => f(key, row),
                Found::Under => f(key, value),
                Found::Gone => {
                    // past what a layer cleared, if that's why
                    if let Some(prefix) = layers.iter().find_map(|l| l.cleared_at(key)) {
                        cursor = after_prefix(prefix);
                        return ControlFlow::Break(());
                    }
                    ControlFlow::Continue(())
                }
            };
            stopped = flow.is_break();
            flow
        })?;
        if stopped {
            return Ok(());
        }
    }
    for written in keys {
        if let Found::Row(row) = find(written)
            && f(written, row).is_break()
        {
            break;
        }
    }
    Ok(())
}

/// A read transaction of another store, kept open with the store it reads.
struct Pinned {
    // dropped before the store it borrows
    txn: Box<dyn ReadTxn>,
    _store: Arc<dyn Any>,
}

/// A store over another store's contents as they were when it was made, which writes to
/// memory only: what it's given to read stays as it was, whatever is written here, and what's
/// written here is gone once it's dropped. To run a ledger as it is without touching it (a
/// simulation of it), with no copy of what it has.
///
/// It stays on the thread that made it, and keeps a read transaction of the store under it open while it lives, which the stores
/// it's made over keep their pages for.
#[derive(Clone)]
pub struct OverlayStore {
    base: Rc<Pinned>,
    layer: Rc<RefCell<Layer>>,
}

pub struct OverlayRead {
    store: OverlayStore,
}

pub struct OverlayWrite {
    store: OverlayStore,
    changes: RefCell<Layer>,
}

/// Has no rows.
struct Nothing;

impl ReadTxn for Nothing {
    fn visit(&self, _: Table, _: &[u8], _: &mut Visitor<'_>) -> anyhow::Result<()> {
        Ok(())
    }
}

impl OverlayStore {
    /// Over what `store` has now.
    pub fn over<S: Store + 'static>(store: Arc<S>) -> anyhow::Result<Self> {
        // SAFETY: the transaction borrows the store, which `Pinned` keeps alive behind the Arc
        // (so it never moves) and drops after the transaction
        let borrowed: &'static S = unsafe { &*Arc::as_ptr(&store) };
        let txn: Box<dyn ReadTxn> = Box::new(borrowed.read()?);
        Ok(Self::on(Pinned { txn, _store: store }))
    }

    /// Over nothing: a store in memory.
    pub fn empty() -> Self {
        Self::on(Pinned {
            txn: Box::new(Nothing),
            _store: Arc::new(()),
        })
    }

    fn on(base: Pinned) -> Self {
        OverlayStore {
            base: Rc::new(base),
            layer: Rc::default(),
        }
    }

    fn layer(&self) -> std::cell::Ref<'_, Layer> {
        self.layer.borrow()
    }
}

impl ReadTxn for OverlayRead {
    fn visit(&self, table: Table, from: &[u8], f: &mut Visitor<'_>) -> anyhow::Result<()> {
        let layer = self.store.layer();
        visit(&[&layer], &*self.store.base.txn, table, from, f)
    }
}

impl ReadTxn for OverlayWrite {
    fn visit(&self, table: Table, from: &[u8], f: &mut Visitor<'_>) -> anyhow::Result<()> {
        let layer = self.store.layer();
        let changes = self.changes.borrow();
        visit(&[&changes, &layer], &*self.store.base.txn, table, from, f)
    }
}

impl WriteTxn for OverlayWrite {
    fn put(&self, table: Table, key: &[u8], value: &[u8]) -> anyhow::Result<()> {
        self.changes.borrow_mut()[index(table)].put(key, Some(value));
        Ok(())
    }

    fn delete(&self, table: Table, key: &[u8]) -> anyhow::Result<()> {
        self.changes.borrow_mut()[index(table)].put(key, None);
        Ok(())
    }

    fn delete_prefix(&self, table: Table, prefix: &[u8]) -> anyhow::Result<()> {
        self.changes.borrow_mut()[index(table)].clear(prefix);
        Ok(())
    }

    fn commit(self) -> anyhow::Result<()> {
        let mut layer = self.store.layer.borrow_mut();
        for (table, changes) in self.changes.into_inner().into_iter().enumerate() {
            layer[table].merge(changes);
        }
        Ok(())
    }
}

impl Store for OverlayStore {
    type Read<'a> = OverlayRead;
    type Write<'a> = OverlayWrite;

    fn open(_path: &std::path::Path) -> anyhow::Result<Self> {
        Ok(Self::empty())
    }

    fn read(&self) -> anyhow::Result<OverlayRead> {
        Ok(OverlayRead {
            store: self.clone(),
        })
    }

    fn write(&self) -> anyhow::Result<OverlayWrite> {
        Ok(OverlayWrite {
            store: self.clone(),
            changes: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemStore;

    fn rows(txn: &impl ReadTxn, table: Table) -> Vec<(String, String)> {
        txn.scan(table, b"")
            .unwrap()
            .into_iter()
            .map(|(k, v)| (String::from_utf8(k).unwrap(), String::from_utf8(v).unwrap()))
            .collect()
    }

    fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn writes_on_top_and_leaves_what_is_under_as_it_was() {
        let base = Arc::new(MemStore::default());
        let txn = base.write().unwrap();
        for (k, v) in [("a", "1"), ("b/1", "2"), ("b/2", "3"), ("c", "4")] {
            txn.put(Table::State, k.as_bytes(), v.as_bytes()).unwrap();
        }
        txn.commit().unwrap();

        let overlay = OverlayStore::over(base.clone()).unwrap();
        // what the base gets after the overlay is made isn't seen
        let txn = base.write().unwrap();
        txn.put(Table::State, b"z", b"late").unwrap();
        txn.commit().unwrap();

        let txn = overlay.write().unwrap();
        txn.put(Table::State, b"a", b"one").unwrap();
        txn.delete(Table::State, b"c").unwrap();
        txn.put(Table::State, b"bb", b"5").unwrap();
        // not committed yet: only the transaction sees it
        assert_eq!(
            rows(&txn, Table::State),
            pairs(&[("a", "one"), ("b/1", "2"), ("b/2", "3"), ("bb", "5")])
        );
        assert_eq!(rows(&overlay.read().unwrap(), Table::State).len(), 4);
        txn.commit().unwrap();

        let txn = overlay.write().unwrap();
        txn.delete_prefix(Table::State, b"b/").unwrap();
        txn.put(Table::State, b"b/3", b"6").unwrap();
        txn.commit().unwrap();
        let read = overlay.read().unwrap();
        assert_eq!(
            rows(&read, Table::State),
            pairs(&[("a", "one"), ("b/3", "6"), ("bb", "5")])
        );
        assert_eq!(read.get(Table::State, b"b/1").unwrap(), None);
        assert_eq!(
            read.range(Table::State, b"b", b"c", 1).unwrap(),
            vec![(b"b/3".to_vec(), b"6".to_vec())]
        );

        let txn = overlay.write().unwrap();
        txn.delete_prefix(Table::State, b"").unwrap();
        txn.put(Table::State, b"x", b"7").unwrap();
        txn.commit().unwrap();
        assert_eq!(
            rows(&overlay.read().unwrap(), Table::State),
            pairs(&[("x", "7")])
        );

        assert_eq!(
            rows(&base.read().unwrap(), Table::State),
            pairs(&[
                ("a", "1"),
                ("b/1", "2"),
                ("b/2", "3"),
                ("c", "4"),
                ("z", "late")
            ])
        );
    }
}
