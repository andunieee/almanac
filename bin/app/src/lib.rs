//! The Almanac app (Freya, over app_core): the desktop window and the Android activity's
//! native side. Everything it does happens in app_core; this draws what that says, and reports
//! what the user does back to it.

mod ask;
mod dictation;
mod entries;
mod join;
mod ledger_view;
mod ledgers;
pub mod model;
mod peers;
pub mod platform;
mod reports;
mod scan;
mod state;
pub mod theme;
pub mod widgets;

use freya::prelude::*;
pub use almanac_i18n::Language;
use almanac_i18n::t;

use crate::{
    ask::AskScreen,
    dictation::DictationBar,
    entries::EntriesScreen,
    join::{JoinScreen, OpenedInvite},
    ledger_view::DrawnView,
    ledgers::LedgersScreen,
    model::{Model, Snapshot, use_model},
    peers::PeersScreen,
    platform::use_insets,
    reports::ReportsScreen,
    state::StateScreen,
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
    /// what it speaks until the user picks a language; the device's when missing
    pub language: Option<Language>,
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
    let mut opening = use_state(String::new);
    use_hook(move || {
        spawn(async move {
            almanac_i18n::set_device(match options.language {
                Some(language) => language,
                None => platform::language().await,
            });
            let bluetooth = match options.bluetooth {
                Some(bluetooth) => bluetooth,
                None => platform::bluetooth().await,
            };
            let data_dir = options.data_dir.or_else(platform::data_dir);
            let name = match options.name {
                Some(name) => name,
                None => platform::device_name().await,
            };
            let (said, mut heard) = futures_channel::mpsc::unbounded();
            spawn(async move {
                while let Some(step) = futures_util::StreamExt::next(&mut heard).await {
                    opening.set(step);
                }
            });
            let said = move |step| {
                let _ = said.unbounded_send(step);
            };
            match model::open(data_dir, name, bluetooth, said).await {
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
            .child(text(t!("cannot-open-app", why = err.as_str())))
            .into(),
        (None, None) => rect()
            .expanded()
            .center()
            .padding(24.)
            .spacing(16.)
            .child(CircularLoader::new())
            .child(
                label()
                    .width(Size::fill())
                    .text_align(TextAlign::Center)
                    .font_size(12.)
                    .color(p.text_muted)
                    .text(opening.read().clone()),
            )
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

/// A tab of the selected ledger.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    Views,
    Entries,
    State,
    Reports,
    Ask,
    Peers,
}

impl Section {
    const ALL: [Section; 6] = [
        Section::Views,
        Section::Entries,
        Section::State,
        Section::Reports,
        Section::Ask,
        Section::Peers,
    ];

    fn name(self) -> String {
        match self {
            Section::Views => t!("tab-views"),
            Section::Entries => t!("tab-entries"),
            Section::State => t!("tab-state"),
            Section::Reports => t!("tab-reports"),
            Section::Ask => t!("tab-ask"),
            Section::Peers => t!("tab-peers"),
        }
    }
}

/// Where the user is: a tab of the selected ledger, or the settings, over them, or joining a
/// ledger from the settings.
#[derive(Clone, Copy, PartialEq)]
pub struct Nav {
    section: State<Section>,
    settings: State<bool>,
    joining: State<bool>,
}

impl Nav {
    /// Shows the selected ledger's state module, leaving the settings.
    pub fn show_view(mut self) {
        self.settings.set(false);
        self.joining.set(false);
        self.section.set(Section::Views);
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
        let mut section = use_state(|| Section::Views);
        let mut settings = use_state(|| false);
        let mut joining = use_state(|| false);
        let nav = use_provide_context(|| Nav {
            section,
            settings,
            joining,
        });
        let no_ledgers = self.0.read().as_ref().is_some_and(|s| s.ledgers.is_empty());
        let joining_one = self
            .0
            .read()
            .as_ref()
            .is_some_and(|s| !s.joining.is_empty());
        let mut opened = platform::use_opened();
        let on_key = move |e: Event<KeyboardEventData>| {
            if platform::is_back(&e.key) {
                if opened.peek().is_some() {
                    opened.set(None);
                } else if joining() {
                    joining.set(false);
                } else if settings() {
                    settings.set(false);
                } else if section() != Section::Views {
                    section.set(Section::Views);
                } else {
                    platform::leave();
                }
            }
        };

        let titled = |back: Option<Btn>, name: String| {
            rect()
                .horizontal()
                .width(Size::fill())
                .padding((8., 4.))
                .cross_align(Alignment::center())
                .maybe_child(back)
                .child(
                    label()
                        .font_size(18.)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text(name),
                )
        };
        let (header, tabs, content): (Element, Option<Rect>, Element) = if opened.read().is_some() {
            let back = Btn::new(t!("back-not-now"))
                .text()
                .on_press(move |()| opened.set(None));
            (
                titled(Some(back), t!("join-a-ledger")).into(),
                None,
                OpenedInvite.into(),
            )
        } else if settings() && joining() {
            let back = Btn::new(t!("back"))
                .text()
                .on_press(move |()| joining.set(false));
            (
                titled(Some(back), t!("join-a-ledger")).into(),
                None,
                JoinScreen.into(),
            )
        } else if joining_one {
            (
                titled(None, t!("joining-a-ledger")).into(),
                None,
                JoiningScreen.into(),
            )
        } else if !settings() && no_ledgers {
            let header = titled(None, t!("join-a-ledger"))
                .content(Content::flex())
                .child(rect().width(Size::flex(1.)));
            let header = header.child(
                Btn::new(t!("settings"))
                    .text()
                    .on_press(move |()| nav.open_settings()),
            );
            (header.into(), None, JoinScreen.into())
        } else if settings() {
            let header = rect()
                .horizontal()
                .width(Size::fill())
                .padding((8., 4.))
                .cross_align(Alignment::center())
                .child(
                    Btn::new(t!("back"))
                        .text()
                        .on_press(move |()| settings.set(false)),
                )
                .child(
                    label()
                        .font_size(18.)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text(t!("settings")),
                );
            (header.into(), None, SettingsScreen.into())
        } else {
            // asking needs the model the ledger's leader lends
            let can_ask = self.0.read().as_ref().is_some_and(|s| s.ask.model);
            let sections: Vec<Section> = Section::ALL
                .into_iter()
                .filter(|s| *s != Section::Ask || can_ask)
                .collect();
            let shown = Some(section())
                .filter(|s| sections.contains(s))
                .unwrap_or(Section::Views);
            let labels: Vec<String> = sections.iter().map(|s| s.name()).collect();
            let selected = sections.iter().position(|s| *s == shown).unwrap_or(0);
            let content: Element = match shown {
                Section::Views => ViewScreen.into(),
                Section::Entries => EntriesScreen.into(),
                Section::State => StateScreen.into(),
                Section::Reports => ReportsScreen.into(),
                Section::Ask => AskScreen.into(),
                Section::Peers => PeersScreen.into(),
            };
            let header = rect()
                .horizontal()
                .width(Size::fill())
                .padding((0., 4., 0., 0.))
                .cross_align(Alignment::center())
                .content(Content::flex())
                .child(rect().width(Size::flex(1.)).child(LedgerPicker {
                    on_picked: EventHandler::new(move |()| section.set(Section::Views)),
                }))
                .child(
                    Btn::new(t!("settings"))
                        .text()
                        .on_press(move |()| nav.open_settings()),
                );
            (
                header.into(),
                Some(tab_bar(&p, &labels, selected, move |i| {
                    section.set(sections[i])
                })),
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
                                    // starts over in another language when it's picked
                                    .key(almanac_i18n::current())
                                    .child(content),
                            ),
                    ),
            )
    }
}

/// What holds for the whole device rather than the selected ledger: the ledgers it holds, and
/// joining another.
#[derive(PartialEq)]
struct SettingsScreen;

impl Component for SettingsScreen {
    fn render(&self) -> impl IntoElement {
        let mut nav = use_nav();
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(heading(t!("ledgers")))
            .child(
                button_row().child(
                    Btn::new(t!("join-a-ledger"))
                        .outline()
                        .on_press(move |()| nav.joining.set(true)),
                ),
            )
            .child(LedgersScreen)
            .child(heading(t!("language")))
            .child(LanguagePicker)
    }
}

#[derive(PartialEq)]
struct LanguagePicker;

impl Component for LanguagePicker {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let picked = almanac_i18n::picked();
        let name = |language: Option<Language>| match language {
            Some(language) => language.name().to_string(),
            None => t!("language-device"),
        };
        let choices = [None].into_iter().chain(Language::ALL.map(Some));
        Select::new()
            .cursor(CursorIcon::Pointer)
            .selected_item(name(picked))
            .children(choices.map(|language| {
                let model = model.clone();
                MenuItem::new()
                    .selected(language == picked)
                    .on_press(move |_| {
                        model.pick_language(language);
                    })
                    .child(name(language))
                    .into_element()
            }))
    }
}

/// While a ledger is joined, until its entries first came: it shows once they did.
#[derive(PartialEq)]
struct JoiningScreen;

impl Component for JoiningScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let (status, me) = model
            .read()
            .as_ref()
            .map(|s| (s.view.status.clone(), s.peers.node_id.clone()))
            .unwrap_or_default();
        rect()
            .width(Size::fill())
            .spacing(16.)
            .cross_align(Alignment::center())
            .child(CircularLoader::new())
            .child(note(
                if status.is_empty() {
                    t!("joining")
                } else {
                    status
                },
                p.text_muted,
            ))
            .child(small(t!("device-id"), p.text_muted))
            .child(code(me, p.text))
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
            .unwrap_or_else(|| t!("no-ledger-name"));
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
                    .cursor(CursorIcon::Pointer)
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

/// The selected ledger's view, which can be switched to its others, what went wrong with it
/// lately, and dictation into it.
#[derive(PartialEq)]
struct ViewScreen;

impl Component for ViewScreen {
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
                .child(text(t!("no-ledger-open")))
                .child(
                    button_row()
                        .child(Btn::new(t!("manage-ledgers")).on_press(move |()| nav.open_settings())),
                );
        }
        let switch = (view.views.len() > 1).then(|| {
            button_row().children(view.views.iter().map(|name| {
                let selected = view.view_name.as_ref() == Some(name);
                let (model, ledger, name) = (
                    model.clone(),
                    view.ledger_id.clone().unwrap_or_default(),
                    name.clone(),
                );
                let button = Btn::new(name.clone()).on_press(move |()| {
                    model.select_view(&ledger, &name);
                });
                if selected { button } else { button.outline() }.into_element()
            }))
        });
        rect()
            .width(Size::fill())
            .spacing(16.)
            .maybe_child(switch)
            .map(view.halted.clone(), |el, halted| {
                el.child(
                    tinted_card(p.error, p.on_error)
                        .child(SelectableText::new().width(Size::fill()).span(halted)),
                )
            })
            .maybe(view.dictation && !view.tree.root.is_empty(), |el| {
                el.child(DictationBar)
            })
            .child(DrawnView {
                revision: model.app.view_engine().map_or(0, |view| view.revision()),
            })
            .maybe(!view.status.is_empty(), |el| {
                el.child(note(view.status.clone(), p.text_muted))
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
