//! The admin app (Freya), for the desktop: it founds ledgers and leads them. It's a peer like the
//! apps (see [`admin`] for what it does), drawn in their look; it shows no entries nor states,
//! only what a ledger's leader decides:
//!
//! - its programs, as files of Rust, which a model edits too, in a conversation beside them, until
//!   they're published (see [`programs`]);
//! - its members and their roles, its rule, and the models it lends its apps (see [`ledger`]);
//! - the accounts with providers of models (see [`models`]) and the peers (see [`peers`]);
//! - the bucket its ledgers are backed up in (see [`backup`]).
//!
//! It's drawn with the apps' widgets but in a look of its own (see [`palette`]): cool slate around
//! amber, square corners and a sidebar, so it's never taken for an app.

pub mod admin;
pub mod backup;
mod backups;
mod chat;
mod ledger;
pub mod model;
mod models;
mod peers;
mod programs;

use freya::prelude::*;
use almanac_app::{
    theme::{Base, Palette, use_init_palette_with, use_palette},
    widgets::*,
};

use crate::model::{Model, Snapshot, use_model};
use almanac_write::setup::Setup;

/// The setup it was opened to found a ledger from, if there's one: its address or its file.
pub static SETUP: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Where the admin keeps its data: `DATA_DIR`, or `almanac-admin` in the platform's data
/// directory.
fn data_dir() -> std::path::PathBuf {
    std::env::var_os("DATA_DIR")
        .map(Into::into)
        .or_else(|| dirs::data_dir().map(|d| d.join("almanac-admin")))
        .unwrap_or_else(|| "almanac-admin".into())
}

/// The admin's look: slate greys around amber, with square corners, unlike the apps' green.
pub fn palette(dark: bool) -> Palette {
    let c = |light: u32, darkv: u32| Color::new(if dark { darkv } else { light });
    Palette::from_base(
        dark,
        Base {
            bg: c(0xFFF2F3F7, 0xFF0E111B),
            surface: c(0xFFFFFFFF, 0xFF161A28),
            surface_alt: c(0xFFE4E6EE, 0xFF1F2436),
            border: c(0xFFC7CBD8, 0xFF30364D),
            text: c(0xFF151927, 0xFFE2E5EF),
            text_muted: c(0xFF525A70, 0xFF98A0B8),
            accent: c(0xFFB45309, 0xFFF5A524),
            card_radius: 4.,
            button_radius: 4.,
        },
    )
}

/// The whole admin: opens it, then shows it, or what kept it from opening.
pub fn app() -> impl IntoElement {
    let p = use_init_palette_with(palette);
    let snapshot = use_state(|| None::<Snapshot>);
    let selected = use_state(|| None::<String>);
    let mut model = use_state(|| None::<Model>);
    let mut failed = use_state(|| None::<String>);
    use_hook(move || {
        spawn(async move {
            let name = almanac_common::default_name(
                &gethostname::gethostname().to_string_lossy(),
                "admin",
            );
            match model::open(data_dir(), name) {
                Ok((admin, changes)) => {
                    let opened = Model::new(admin, snapshot, selected);
                    model.set(Some(opened.clone()));
                    opened.follow(changes).await;
                }
                Err(err) => failed.set(Some(err)),
            }
        });
    });

    let body: Element = match (&*model.read(), &*failed.read()) {
        (Some(model), _) => Shell(model.clone()).into(),
        (None, Some(err)) => rect()
            .expanded()
            .padding(24.)
            .child(text(format!("Couldn't open the admin: {err}")))
            .into(),
        (None, None) => rect()
            .expanded()
            .center()
            .child(CircularLoader::new())
            .into(),
    };
    rect()
        .expanded()
        .background(p.bg)
        .color(p.text)
        .font_size(14.)
        .child(body)
}

const SECTIONS: [&str; 5] = ["Programs", "Ledger", "Models", "Peers", "Backups"];
/// the section that's of use without ledgers: they may be restored in it
const BACKUPS: usize = 4;
const SIDEBAR_WIDTH: f32 = 200.;

#[derive(PartialEq)]
struct Shell(Model);

impl Component for Shell {
    fn render(&self) -> impl IntoElement {
        use_provide_context(|| self.0.clone());
        let p = use_palette();
        let model = use_model();
        let mut section = use_state(|| 0usize);
        let mut founding = use_state(|| SETUP.get().is_some());
        let (ledgers, ledger) = model
            .read()
            .as_ref()
            .map(|s| (s.ledgers.clone(), s.ledger.clone()))
            .unwrap_or_default();

        let picker = (!ledgers.is_empty()).then(|| {
            Select::new()
                .cursor(CursorIcon::Pointer)
                .selected_item(ledger.as_ref().map_or(String::new(), |l| l.name.clone()))
                .children(ledgers.iter().map(|l| {
                    let (model, id) = (model.clone(), l.id.clone());
                    let shown = ledger.as_ref().is_some_and(|s| s.id == l.id);
                    MenuItem::new()
                        .selected(shown)
                        .on_press(move |_| model.select(&id))
                        .child(if l.leads {
                            l.name.clone()
                        } else {
                            format!("{} (a member)", l.name)
                        })
                        .into_element()
                }))
        });
        let brand = rect()
            .width(Size::fill())
            .padding((14., 16.))
            .background(p.accent)
            .color(p.on_accent)
            .child(
                label()
                    .font_size(11.)
                    .font_weight(FontWeight::BOLD)
                    .text("ALMANAC"),
            )
            .child(
                label()
                    .font_size(20.)
                    .font_weight(FontWeight::BOLD)
                    .text("Admin"),
            );

        let content: Element = match (founding() || (ledgers.is_empty() && section() != BACKUPS), section()) {
            (true, _) => scrolled(NewLedger {
                can_cancel: !ledgers.is_empty(),
                on_done: EventHandler::new(move |()| {
                    founding.set(false);
                    section.set(0);
                }),
            }),
            (false, 0) => programs::ProgramsScreen.into(),
            (false, 1) => scrolled(ledger::LedgerScreen),
            (false, 2) => scrolled(models::ModelsScreen),
            (false, BACKUPS) => scrolled(backups::BackupsScreen),
            (false, _) => scrolled(peers::PeersScreen),
        };
        let nav = rect().width(Size::fill()).padding(8.).spacing(2.).children(
            SECTIONS.iter().enumerate().map(|(i, name)| {
                let active =
                    !founding() && (!ledgers.is_empty() || i == BACKUPS) && i == section();
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .padding((8., 12.))
                    .corner_radius(p.button_radius)
                    .maybe(active, |el| el.background(p.accent_soft))
                    .color(if active { p.on_accent_soft } else { p.text })
                    .a11y_role(AccessibilityRole::Tab)
                    .a11y_focusable(true)
                    .cursor(CursorIcon::Pointer)
                    .on_press(move |_| {
                        founding.set(false);
                        section.set(i);
                    })
                    .child(
                        label()
                            .max_lines(1)
                            .font_weight(if active {
                                FontWeight::SEMI_BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text(*name),
                    )
                    .into_element()
            }),
        );
        let sidebar = rect()
            .width(Size::px(SIDEBAR_WIDTH))
            .height(Size::fill())
            .background(p.surface_alt)
            .border(Border::new().fill(p.border).width(1.))
            .content(Content::flex())
            .child(brand)
            .maybe_child(picker.map(|picker| {
                rect()
                    .width(Size::fill())
                    .padding((12., 8., 4., 8.))
                    .spacing(4.)
                    .child(small("Ledger", p.text_muted))
                    .child(picker)
            }))
            .child(nav)
            .child(rect().height(Size::flex(1.)))
            .child(
                rect().width(Size::fill()).padding(8.).child(
                    Btn::new("New ledger…")
                        .outline()
                        .on_press(move |()| founding.set(true)),
                ),
            );
        rect()
            .expanded()
            .horizontal()
            .content(Content::flex())
            .child(sidebar)
            .child(
                rect()
                    .width(Size::flex(1.))
                    .height(Size::fill())
                    .child(content),
            )
    }
}

/// A page of cards, centred and scrolling.
fn scrolled(content: impl Into<Element>) -> Element {
    ScrollView::new()
        .width(Size::fill())
        .height(Size::fill())
        .child(
            rect()
                .width(Size::fill())
                .cross_align(Alignment::center())
                .child(
                    rect()
                        .width(Size::fill())
                        .max_width(Size::px(760.))
                        .padding(16.)
                        .spacing(16.)
                        .child(content),
                ),
        )
        .into()
}

/// Founds a ledger: all it takes is a name, and it may start from a setup, with the programs of
/// one for some use.
#[derive(PartialEq)]
struct NewLedger {
    can_cancel: bool,
    on_done: EventHandler<()>,
}

impl Component for NewLedger {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut name = use_state(String::new);
        let from = use_state(|| SETUP.get().cloned().unwrap_or_default());
        let mut setup = use_state(|| None::<Setup>);
        let mut busy = use_state(|| None::<&'static str>);
        let mut problem = use_state(|| None::<String>);
        let read = {
            let model = model.clone();
            move |()| {
                let model = model.clone();
                busy.set(Some("Reading it…"));
                problem.set(None);
                spawn(async move {
                    match model.admin.setup(from.peek().clone()).await {
                        Ok(read) => {
                            if name.peek().trim().is_empty() {
                                name.set(read.name.clone());
                            }
                            setup.set(Some(read));
                        }
                        Err(err) => problem.set(Some(err)),
                    }
                    busy.set(None);
                });
            }
        };
        use_hook({
            let mut read = read.clone();
            move || {
                if SETUP.get().is_some() {
                    read(());
                }
            }
        });
        let found = {
            let (model, on_done) = (model.clone(), self.on_done.clone());
            move |()| {
                let (model, on_done) = (model.clone(), on_done.clone());
                busy.set(Some("Compiling…"));
                problem.set(None);
                spawn(async move {
                    let named = name.peek().clone();
                    let picked = setup.peek().clone();
                    let founded = match picked {
                        Some(setup) => model.admin.found_from(named, setup).await,
                        None => model.admin.found(named).await,
                    };
                    busy.set(None);
                    match founded {
                        Ok(id) => {
                            model.select(&id);
                            on_done.call(());
                        }
                        Err(err) => problem.set(Some(err)),
                    }
                });
            }
        };
        let on_done = self.on_done.clone();
        let idle = busy.read().is_none();
        let start: Element = match &*setup.read() {
            Some(setup) => rect()
                .width(Size::fill())
                .spacing(4.)
                .child(small("It starts from this setup:", p.text_muted))
                .child(text(setup.name.clone()))
                .child(small(setup.description.clone(), p.text_muted))
                .child(small(
                    setup.files.keys().cloned().collect::<Vec<_>>().join(", "),
                    p.text_muted,
                ))
                .into(),
            None => small(
                "It starts with a state module that counts entries by kind, and a schema, a view \
                 and a report to write before they're published. Or it starts from a setup, which \
                 has them written for some use.",
                p.text_muted,
            )
            .into(),
        };
        card(&p)
            .child(title("New ledger"))
            .child(small(
                "This device leads it, as its only member until it adds others.",
                p.text_muted,
            ))
            .child(
                Field::new(name)
                    .label("Its name".to_string())
                    .enabled(idle)
                    .on_submit({
                        let mut found = found.clone();
                        move |_: String| found(())
                    }),
            )
            .child(start)
            .maybe(setup.read().is_none(), |el| {
                el.child(
                    Field::new(from)
                        .label("A setup's address or file".to_string())
                        .enabled(idle)
                        .on_submit({
                            let mut read = read.clone();
                            move |_: String| read(())
                        }),
                )
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row()
                    .child(
                        Btn::new(busy.read().unwrap_or("Found it"))
                            .enabled(idle)
                            .on_press(found),
                    )
                    .child(if setup.read().is_some() {
                        Btn::new("Without the setup")
                            .outline()
                            .enabled(idle)
                            .on_press(move |()| setup.set(None))
                    } else {
                        Btn::new("Read the setup")
                            .outline()
                            .enabled(idle)
                            .on_press(read)
                    })
                    .maybe(self.can_cancel, |row| {
                        row.child(
                            Btn::new("Cancel")
                                .text()
                                .on_press(move |()| on_done.call(())),
                        )
                    }),
            )
    }
}
