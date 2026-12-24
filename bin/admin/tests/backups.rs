//! Ledgers backed up in a bucket by one admin, and restored from it by others.

use almanac_admin::{
    admin::{Admin, Publishing},
    backup::BucketForm,
};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

#[test]
fn ledgers_are_backed_up_and_restored() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (bucket, objects) = runtime.block_on(almanac_backup::testing::bucket());
    let form = |secret: &str| BucketForm {
        bucket: bucket.bucket.clone(),
        url: bucket.endpoint.clone(),
        region: String::new(),
        key_id: bucket.key_id.clone(),
        secret: secret.into(),
    };
    let open = |dir: &Path| Admin::open(dir.into(), "Desk".into(), Arc::new(|| {})).unwrap();
    let backed_up = |admin: &Admin| {
        let start = Instant::now();
        loop {
            let view = admin.backups.view();
            if let (Publishing::Done(result), Some(_)) = (view.status, view.last) {
                return result.unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(60), "it never did");
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let admin = open(dirs[0].path());
    let id = runtime.block_on(admin.found("Flat".into())).unwrap();
    assert!(admin.backups.set(form("")).is_err());
    assert!(!admin.backups.view().on);
    admin.backups.set(form("secret")).unwrap();
    assert_eq!(backed_up(&admin), "Backed up 1 ledger.");
    let has = |end: &str| objects.lock().unwrap().keys().any(|k| k.ends_with(end));
    assert!(has(".txt.gz") && has(".wasm"));

    // with the same key, it's the leader still
    let key = dirs[0].path().join("iroh.key");
    std::fs::copy(key, dirs[1].path().join("iroh.key")).unwrap();
    let same = open(dirs[1].path());
    same.backups.set(form("secret")).unwrap();
    let said = runtime.block_on(same.restore(String::new())).unwrap();
    assert_eq!(said, "Restored 1 ledger.");
    assert!(same.ledger_view(&id).unwrap().leads);

    // with another, it has to say whose, and isn't a member
    let other = open(dirs[2].path());
    other.backups.set(form("secret")).unwrap();
    assert!(runtime.block_on(other.restore(String::new())).is_err());
    let node = admin.peers().node_id;
    let said = runtime.block_on(other.restore(node)).unwrap();
    assert!(said.contains("isn't a member of Flat"), "{said}");
    assert!(!other.ledger_view(&id).unwrap().leads);
}
