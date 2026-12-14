//! Draws the selected ledger's view with freya-hypereffect, which renders every hypereffect
//! component, its controls in the app's own look. The view runs in this process (app_core's
//! engine), so the host the view draws is that engine rather than a connection to a server.
//! The canvas a model draws on, when asked about the ledger, is drawn the same way.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use freya::prelude::*;
use freya_hypereffect::{
    BadgeProps, ButtonProps, ButtonVariant, CardProps, CheckboxProps, FieldProps, HyperHost,
    HyperView, InputProps, NoticeProps, SharedHost, SharedSkin, Skin, Style, TabsProps, TextProps,
    TextVariant,
};
use rigatonn_app_core::{
    RigatonnApp,
    hypereffect::{
        Log, Value,
        client::{PickedFile, ResolvedTree},
    },
};

use crate::{
    model::use_model,
    theme::palette,
    widgets::{
        Btn, BtnKind, Field, MONO, card, check_row, divider, small, tab_bar, tinted_card, title,
    },
};

/// The view of whichever state module is selected: asked for again on every call, so switching
/// state modules switches what's drawn.
struct LedgerViewHost {
    app: Arc<RigatonnApp>,
}

impl HyperHost for LedgerViewHost {
    fn tree(&self) -> Vec<ResolvedTree> {
        self.app
            .view_engine()
            .map(|view| view.tree())
            .unwrap_or_default()
    }

    fn value(&self, path: &str) -> Option<Value> {
        self.app.view_engine()?.signal(path)
    }

    fn write(&mut self, path: &str, value: Value) {
        if let Some(view) = self.app.view_engine() {
            view.write(path, value);
        }
    }

    fn act(&mut self, id: &str, event: &str) {
        if let Some(view) = self.app.view_engine() {
            view.act(id, event);
        }
    }

    fn pick_files(&mut self, id: &str, files: Vec<PickedFile>) {
        if let Some(view) = self.app.view_engine() {
            view.pick_files(id, files);
        }
    }

    fn revision(&self) -> u64 {
        self.app.view_engine().map_or(0, |view| view.revision())
    }

    fn take_logs(&mut self) -> Vec<Log> {
        self.app
            .view_engine()
            .map(|view| view.take_logs())
            .unwrap_or_default()
    }
}

/// The canvas of the conversation with a model about the selected ledger: asked for again on
/// every call, so a new conversation's is drawn.
struct AskHost {
    app: Arc<RigatonnApp>,
}

impl HyperHost for AskHost {
    fn tree(&self) -> Vec<ResolvedTree> {
        self.app.asking().map(|ask| ask.tree()).unwrap_or_default()
    }

    fn value(&self, path: &str) -> Option<Value> {
        self.app.asking()?.signal(path)
    }

    fn write(&mut self, path: &str, value: Value) {
        if let Some(ask) = self.app.asking() {
            ask.write(path, value);
        }
    }

    fn act(&mut self, id: &str, event: &str) {
        if let Some(ask) = self.app.asking() {
            ask.act(id, event);
        }
    }

    fn revision(&self) -> u64 {
        self.app.asking().map_or(0, |ask| ask.revision())
    }

    fn take_logs(&mut self) -> Vec<Log> {
        self.app
            .asking()
            .map(|ask| ask.take_logs())
            .unwrap_or_default()
    }
}

/// The state module's view drawn with the app's own widgets and type, like the rest of the app.
struct AppSkin;

impl Skin for AppSkin {
    fn text(&self, props: TextProps) -> Element {
        let p = palette();
        // headings and code can be selected and copied, as freya-hypereffect has them
        let selectable = SelectableText::new()
            .span(props.text.clone())
            .width(Size::fill())
            .color(p.text);
        match props.variant {
            TextVariant::H1 => selectable
                .font_size(26.)
                .font_weight(FontWeight::BOLD)
                .into(),
            TextVariant::H2 => selectable
                .font_size(21.)
                .font_weight(FontWeight::BOLD)
                .into(),
            TextVariant::H3 => selectable
                .font_size(17.)
                .font_weight(FontWeight::SEMI_BOLD)
                .into(),
            TextVariant::Code => selectable.font_family(MONO).font_size(13.).into(),
            TextVariant::Caption => small(props.text, p.text_muted).into(),
            TextVariant::Body => label()
                .width(Size::fill())
                .font_size(15.)
                .color(p.text)
                .text(props.text)
                .into(),
        }
    }

    fn notice(&self, props: NoticeProps) -> Element {
        let (background, color) = palette().tone(props.tone);
        tinted_card(background, color)
            .map(props.title, |el, t| el.child(title(t)))
            .child(label().width(Size::fill()).text(props.text))
            .into()
    }

    fn badge(&self, props: BadgeProps) -> Element {
        let (background, color) = palette().tone(props.tone);
        rect()
            .padding((2., 8.))
            .corner_radius(6.)
            .background(background)
            .color(color)
            .child(
                label()
                    .font_size(12.)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .text(props.text),
            )
            .into()
    }

    fn divider(&self) -> Element {
        divider(&palette()).into()
    }

    fn field(&self, props: FieldProps) -> Element {
        let p = palette();
        rect()
            .width(Size::fill())
            .spacing(4.)
            .map(props.label, |el, l| el.child(small(l, p.text_muted)))
            .child(props.control)
            .map(props.error, |el, e| el.child(small(e, p.error)))
            .into()
    }

    fn tabs(&self, props: TabsProps) -> Element {
        let labels: Vec<String> = props.tabs.iter().map(|t| t.label.clone()).collect();
        let index = props
            .tabs
            .iter()
            .position(|t| t.value == props.selected)
            .unwrap_or(0);
        let (tabs, on_select, enabled) = (props.tabs, props.on_select, props.enabled);
        tab_bar(&palette(), &labels, index, move |i: usize| {
            if enabled && let Some(tab) = tabs.get(i) {
                on_select.call(tab.value.clone());
            }
        })
        .into()
    }

    fn button(&self, props: ButtonProps) -> Element {
        let on_press = props.on_press;
        Btn::new(props.label)
            .kind(match props.variant {
                ButtonVariant::Primary => BtnKind::Filled,
                ButtonVariant::Secondary => BtnKind::Outline,
                ButtonVariant::Plain => BtnKind::Text,
                ButtonVariant::Danger => BtnKind::Danger,
            })
            .enabled(props.enabled)
            .on_press(move |()| on_press.call(()))
            .into()
    }

    fn card(&self, props: CardProps) -> Element {
        card(&palette())
            .spacing(props.style.space_medium)
            .map(props.title, |el, t| el.child(title(t)))
            .children(props.children)
            .into()
    }

    fn input(&self, props: InputProps) -> Element {
        let InputProps {
            value,
            placeholder,
            multiline,
            password,
            enabled,
            on_change,
            on_commit,
            on_submit,
        } = props;
        let field = Field::new(WritableSetter::new(value, move |text| on_change.call(text)))
            .placeholder((!placeholder.is_empty()).then_some(placeholder))
            .password(password)
            .multiline(multiline)
            .enabled(enabled)
            .on_blur(move |()| on_commit.call(()));
        if multiline {
            field.into()
        } else {
            field.on_submit(move |text| on_submit.call(text)).into()
        }
    }

    fn checkbox(&self, props: CheckboxProps) -> Element {
        let on_toggle = props.on_toggle;
        check_row(
            &palette(),
            props.checked,
            props.switch,
            props.enabled,
            props.label,
            move |_| on_toggle.call(()),
        )
        .into()
    }
}

/// The state module's view. `revision` is its engine's, so it's drawn again whenever the state module
/// sent something.
#[derive(PartialEq)]
pub struct DrawnView {
    pub revision: u64,
}

impl Component for DrawnView {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let host = use_hook(|| -> SharedHost {
            Rc::new(RefCell::new(LedgerViewHost {
                app: model.app.clone(),
            }))
        });
        let skin = use_hook(|| -> SharedSkin { Rc::new(AppSkin) });
        let rev = use_state(|| 0u64);
        HyperView::new(host, rev).skin(skin).style(Style {
            space_medium: 10.,
            ..Style::default()
        })
    }
}

/// The canvas a model draws on when asked about the ledger. `revision` is its conversation's, so
/// it's drawn again whenever the model drew.
#[derive(PartialEq)]
pub struct AskCanvas {
    pub revision: u64,
}

impl Component for AskCanvas {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let host = use_hook(|| -> SharedHost {
            Rc::new(RefCell::new(AskHost {
                app: model.app.clone(),
            }))
        });
        let skin = use_hook(|| -> SharedSkin { Rc::new(AppSkin) });
        let rev = use_state(|| 0u64);
        HyperView::new(host, rev).skin(skin).style(Style {
            space_medium: 10.,
            ..Style::default()
        })
    }
}
