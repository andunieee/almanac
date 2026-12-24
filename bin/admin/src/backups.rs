//! Backups: the bucket this device's ledgers are backed up in, and putting them back from it.

use freya::prelude::*;
use almanac_app::{theme::use_palette, widgets::*};

use crate::{admin::Publishing, backup::BucketForm, model::use_model};

#[derive(PartialEq)]
pub struct BackupsScreen;

impl Component for BackupsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let view = (model.read().as_ref())
            .map(|s| s.backup.clone())
            .unwrap_or_default();
        let bucket = use_state(|| view.bucket.clone());
        let url = use_state(|| view.url.clone());
        let region = use_state(|| view.region.clone());
        let key_id = use_state(|| view.key_id.clone());
        let mut secret = use_state(String::new);
        let which = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let mut restoring = use_state(|| false);
        let mut restored = use_state(|| None::<Result<String, String>>);

        let save = {
            let model = model.clone();
            move |()| {
                let form = BucketForm {
                    bucket: bucket.peek().clone(),
                    url: url.peek().clone(),
                    region: region.peek().clone(),
                    key_id: key_id.peek().clone(),
                    secret: secret.peek().clone(),
                };
                let failed = model.attempt(|a| a.backups.set(form));
                if failed.is_none() {
                    secret.set(String::new());
                }
                problem.set(failed);
            }
        };
        let stop = {
            let model = model.clone();
            move |()| problem.set(model.attempt(|a| a.backups.stop()))
        };
        let now = {
            let model = model.clone();
            move |()| model.admin.backups.now()
        };
        let restore = {
            let model = model.clone();
            move |()| {
                let model = model.clone();
                restoring.set(true);
                restored.set(None);
                spawn(async move {
                    let result = model.admin.restore(which.peek().clone()).await;
                    restoring.set(false);
                    restored.set(Some(result));
                    model.refresh();
                });
            }
        };
        let busy = view.status == Publishing::Busy;
        let said = match view.status.clone() {
            Publishing::Idle => None,
            Publishing::Busy => Some(note("Backing up…", p.text_muted)),
            Publishing::Done(Ok(done)) => Some(note(done, p.text_muted)),
            Publishing::Done(Err(err)) => Some(note(err, p.error)),
        };
        rect()
            .width(Size::fill())
            .spacing(16.)
            .child(
                card(&p)
                    .child(title("Backups"))
                    .child(small(
                        "Every ledger here is backed up whole, as text, in a bucket of Amazon S3, \
                         Backblaze B2 or anything that speaks S3's protocol, every hour while \
                         this is open, if it changed. Keep the bucket private: it has the entries \
                         and the keys of the models the ledgers lend.",
                        p.text_muted,
                    ))
                    .child(Field::new(bucket).label("Bucket".to_string()))
                    .child(
                        Field::new(url)
                            .label("The service's address (none for Amazon's)".to_string())
                            .placeholder("https://s3.us-west-004.backblazeb2.com".to_string()),
                    )
                    .child(Field::new(region).label("Region".to_string()))
                    .child(Field::new(key_id).label("The API key's id".to_string()))
                    .child(
                        Field::new(secret)
                            .label(if view.on {
                                "Its secret (empty to keep the one there is)".to_string()
                            } else {
                                "Its secret".to_string()
                            })
                            .password(true),
                    )
                    .child(
                        button_row()
                            .child(Btn::new("Save and back up").enabled(!busy).on_press(save))
                            .maybe(view.on, |row| {
                                row.child(
                                    Btn::new("Back up now")
                                        .outline()
                                        .enabled(!busy)
                                        .on_press(now),
                                )
                                .child(Btn::new("Stop backing up").text().on_press(stop))
                            }),
                    )
                    .maybe_child(failure(&p, problem.read().clone()))
                    .maybe_child(said)
                    .maybe_child(
                        (view.last.clone())
                            .map(|last| small(format!("Last backed up {last}."), p.text_muted)),
                    ),
            )
            .maybe(view.on, |el| {
                el.child(
                    card(&p)
                        .child(title("Restore"))
                        .child(small(
                            "Puts back the ledgers in the bucket that aren't here. To lead them \
                             again this device needs the key it had, iroh.key in its data \
                             directory, which backups don't have: keep a copy of it.",
                            p.text_muted,
                        ))
                        .child(Field::new(which).label(
                            "Another device's key, or a day like 2026-12-20 (none for this \
                             device's newest)"
                                .to_string(),
                        ))
                        .child(
                            button_row().child(
                                Btn::new(if restoring() { "Restoring…" } else { "Restore" })
                                    .outline()
                                    .enabled(!restoring())
                                    .on_press(restore),
                            ),
                        )
                        .maybe_child(restored.read().clone().map(|result| match result {
                            Ok(done) => note(done, p.text_muted),
                            Err(err) => note(err, p.error),
                        })),
                )
            })
    }
}
