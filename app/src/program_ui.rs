//! Draws the selected program's UI with freya-hypereffect, which renders every hypereffect
//! component, its controls in the app's own look. The program runs in this process (app_core's
//! engine), so the host the view draws is that engine rather than a connection to a server.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use app_core::{
    RigatonnApp,
    hypereffect::{
        Log, Value,
        client::{PickedFile, ResolvedTree},
    },
};
use freya::prelude::*;
use freya_hypereffect::{
    ButtonProps, ButtonVariant, CardProps, CheckboxProps, HyperHost, HyperView, InputProps,
    SharedHost, SharedSkin, Skin, Style,
};

use crate::{
    model::use_model,
    theme::palette,
    widgets::{Btn, BtnKind, Field, card, check_row, title},
};

/// The UI of whichever program is selected: asked for again on every call, so switching
/// programs switches what's drawn.
struct ProgramHost {
    app: Arc<RigatonnApp>,
}

impl HyperHost for ProgramHost {
    fn tree(&self) -> Vec<ResolvedTree> {
        self.app
            .program_ui()
            .map(|ui| ui.tree())
            .unwrap_or_default()
    }

    fn value(&self, path: &str) -> Option<Value> {
        self.app.program_ui()?.signal(path)
    }

    fn write(&mut self, path: &str, value: Value) {
        if let Some(ui) = self.app.program_ui() {
            ui.write(path, value);
        }
    }

    fn act(&mut self, id: &str, event: &str) {
        if let Some(ui) = self.app.program_ui() {
            ui.act(id, event);
        }
    }

    fn pick_files(&mut self, id: &str, files: Vec<PickedFile>) {
        if let Some(ui) = self.app.program_ui() {
            ui.pick_files(id, files);
        }
    }

    fn revision(&self) -> u64 {
        self.app.program_ui().map_or(0, |ui| ui.revision())
    }

    fn take_logs(&mut self) -> Vec<Log> {
        self.app
            .program_ui()
            .map(|ui| ui.take_logs())
            .unwrap_or_default()
    }
}

/// The program's controls drawn with the app's own widgets, like the rest of the app.
struct AppSkin;

impl Skin for AppSkin {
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

/// The program's UI. `revision` is its engine's, so it's drawn again whenever the program
/// sent something.
#[derive(PartialEq)]
pub struct ProgramUiView {
    pub revision: u64,
}

impl Component for ProgramUiView {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let host = use_hook(|| -> SharedHost {
            Rc::new(RefCell::new(ProgramHost {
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
