//! The Rigatonn app (Freya, over app_core): the desktop window and the Android activity's
//! native side. Everything it does happens in app_core; this draws what that says, and reports
//! what the user does back to it.

mod dictation;
mod entries;
pub mod model;
mod peers;
pub mod platform;
mod program_ui;
mod programs;
mod scan;
mod theme;
mod widgets;

use freya::prelude::*;

use crate::{
    dictation::{AssistantSettings, DictationBar},
    entries::EntriesScreen,
    model::{Model, Snapshot, use_model},
    peers::PeersScreen,
    platform::use_insets,
    program_ui::ProgramUiView,
    programs::LedgersScreen,
    theme::{use_init_palette, use_palette},
    widgets::*,
};

/// How to open the app, as root context; the platform's defaults without it.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// where its data lives
    pub data_dir: Option<String>,
    /// whether to reach peers over Bluetooth; asked of the platform when missing
    pub bluetooth: Option<bool>,
    /// what the device goes by until it's renamed; the platform's name for it when missing
    pub name: Option<String>,
}

/// The whole app: opens it, then shows it, or what kept it from opening.
pub fn app() -> impl IntoElement {
    platform::use_init_platform();
    let p = use_init_palette();
    let insets = use_insets();
    let pan = platform::use_keyboard_pan(insets);
    let options = use_try_consume::<Options>().unwrap_or_default();
    let snapshot = use_state(|| None::<Snapshot>);
    let mut model = use_state(|| None::<Model>);
    let mut failed = use_state(|| None::<String>);
    use_hook(move || {
        spawn(async move {
            let bluetooth = match options.bluetooth {
                Some(bluetooth) => bluetooth,
                None => platform::bluetooth().await,
            };
            let data_dir = options.data_dir.or_else(platform::data_dir);
            let name = match options.name {
                Some(name) => name,
                None => platform::device_name().await,
            };
            match model::open(data_dir, name, bluetooth) {
                Ok((app, changes)) => {
                    let opened = Model::new(app, snapshot);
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
            .child(text(format!("Couldn't open the app: {err}")))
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
        .padding((insets.top, insets.right, insets.bottom, insets.left))
        .child(rect().expanded().offset_y(-pan).child(body))
}

const SECTIONS: [&str; 3] = ["Program", "Entries", "Peers"];

/// Where the user is: a tab of the selected ledger, or the settings, over them.
#[derive(Clone, Copy, PartialEq)]
pub struct Nav {
    section: State<usize>,
    settings: State<bool>,
}

impl Nav {
    /// Shows the selected ledger's program, leaving the settings.
    pub fn show_program(mut self) {
        self.settings.set(false);
        self.section.set(0);
    }

    pub fn open_settings(mut self) {
        self.settings.set(true);
    }
}

pub fn use_nav() -> Nav {
    use_consume::<Nav>()
}

#[derive(PartialEq)]
struct Shell(Model);

impl Component for Shell {
    fn render(&self) -> impl IntoElement {
        use_provide_context(|| self.0.clone());
        let p = use_palette();
        let mut section = use_state(|| 0usize);
        let mut settings = use_state(|| false);
        let nav = use_provide_context(|| Nav { section, settings });
        let on_key = move |e: Event<KeyboardEventData>| {
            if platform::is_back(&e.key) {
                if settings() {
                    settings.set(false);
                } else if section() != 0 {
                    section.set(0);
                } else {
                    platform::leave();
                }
            }
        };

        let (header, tabs, content): (Element, Option<Rect>, Element) = if settings() {
            let header = rect()
                .horizontal()
                .width(Size::fill())
                .padding((8., 4.))
                .cross_align(Alignment::center())
                .child(
                    Btn::new("‹ Back")
                        .text()
                        .on_press(move |()| settings.set(false)),
                )
                .child(
                    label()
                        .font_size(18.)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text("Settings"),
                );
            (header.into(), None, SettingsScreen.into())
        } else {
            let labels: Vec<String> = SECTIONS.iter().map(|s| s.to_string()).collect();
            let content: Element = match section() {
                0 => ProgramScreen.into(),
                1 => EntriesScreen.into(),
                _ => PeersScreen.into(),
            };
            let header = rect()
                .horizontal()
                .width(Size::fill())
                .padding((0., 4., 0., 0.))
                .cross_align(Alignment::center())
                .content(Content::flex())
                .child(rect().width(Size::flex(1.)).child(LedgerPicker {
                    on_picked: EventHandler::new(move |()| section.set(0)),
                }))
                .child(
                    Btn::new("Settings")
                        .text()
                        .on_press(move |()| nav.open_settings()),
                );
            (
                header.into(),
                Some(tab_bar(&p, &labels, section(), move |i| section.set(i))),
                content,
            )
        };

        rect()
            .expanded()
            .content(Content::flex())
            .on_global_key_down(on_key)
            .child(header)
            .maybe_child(tabs)
            .child(
                ScrollView::new()
                    .width(Size::fill())
                    .height(Size::flex(1.))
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
                    ),
            )
    }
}

/// What holds for the whole device rather than the selected ledger: the ledgers it holds, and
/// the model dictation uses.
#[derive(PartialEq)]
struct SettingsScreen;

impl Component for SettingsScreen {
    fn render(&self) -> impl IntoElement {
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(heading("Ledgers"))
            .child(LedgersScreen)
            .child(heading("Dictation"))
            .child(AssistantSettings)
    }
}

/// The selected ledger's name, which opens a menu to switch to another.
#[derive(PartialEq)]
struct LedgerPicker {
    on_picked: EventHandler<()>,
}

impl Component for LedgerPicker {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let snapshot = model.read();
        let Some(snapshot) = snapshot.as_ref() else {
            return rect();
        };
        let name = snapshot
            .view
            .ledger
            .clone()
            .unwrap_or_else(|| "No ledger".into());
        let current = label()
            .font_size(18.)
            .font_weight(FontWeight::SEMI_BOLD)
            .text(name);
        rect()
            .width(Size::fill())
            .padding((8., 12.))
            .child(if snapshot.ledgers.is_empty() {
                current.into_element()
            } else {
                Select::new()
                    .selected_item(current)
                    .children(snapshot.ledgers.iter().map(|ledger| {
                        let (model, id, on_picked) =
                            (model.clone(), ledger.id.clone(), self.on_picked.clone());
                        MenuItem::new()
                            .selected(ledger.selected)
                            .on_press(move |_| {
                                model.select_ledger(&id);
                                on_picked.call(());
                            })
                            .child(ledger.name.clone())
                            .into_element()
                    }))
                    .into_element()
            })
    }
}

/// The UI of the selected ledger's program, which can be switched to its other programs, what
/// went wrong with it lately, and dictation into it.
#[derive(PartialEq)]
struct ProgramScreen;

impl Component for ProgramScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let snapshot = model.read();
        let Some(snapshot) = snapshot.as_ref() else {
            return rect();
        };
        let view = &snapshot.view;
        if view.ledger.is_none() {
            return rect()
                .width(Size::fill())
                .spacing(12.)
                .child(text(
                    "No ledger open. Start one with a program (a .wasm file) in the settings, \
                     or get one a peer shares with this device on the Peers tab.",
                ))
                .child(
                    button_row()
                        .child(Btn::new("Manage ledgers").on_press(move |()| nav.open_settings())),
                );
        }
        let switch = (view.programs.len() > 1).then(|| {
            button_row().children(view.programs.iter().map(|program| {
                let selected = view.program_id.as_ref() == Some(&program.id);
                let (model, ledger, id) = (
                    model.clone(),
                    view.ledger_id.clone().unwrap_or_default(),
                    program.id.clone(),
                );
                let button = Btn::new(program.name.clone()).on_press(move |()| {
                    model.select_program(&ledger, &id);
                });
                if selected { button } else { button.outline() }.into_element()
            }))
        });
        rect()
            .width(Size::fill())
            .spacing(16.)
            .maybe_child(switch)
            .map(view.halted.clone(), |el, halted| {
                el.child(tinted_card(p.error, p.on_error).child(text(halted)))
            })
            .maybe(!view.ui.root.is_empty(), |el| el.child(DictationBar))
            .child(ProgramUiView {
                revision: model.app.program_ui().map_or(0, |ui| ui.revision()),
            })
            .maybe(!view.status.is_empty(), |el| {
                el.child(small(view.status.clone(), p.text_muted))
            })
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(droid_app: winit::platform::android::activity::AndroidApp) {
    use freya::android::AndroidPlugin;
    use winit::{event_loop::EventLoop, platform::android::EventLoopBuilderExtAndroid};

    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    platform::android::init(droid_app.clone());
    let event_loop = EventLoop::builder()
        .with_android_app(droid_app.clone())
        .build()
        .expect("the event loop");
    launch(
        LaunchConfig::new()
            .with_plugin(AndroidPlugin::new(droid_app))
            .with_window(WindowConfig::new(app))
            .with_event_loop(event_loop),
    )
}
