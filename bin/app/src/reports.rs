//! The selected ledger's reports: for each, a form with the parameters it takes, and a button
//! that makes the file. On the desktop the browser opens it, from the address app_core serves
//! the ledger's reports at; on Android it's shared, through the system's share menu.

use std::{collections::BTreeMap, rc::Rc};

use freya::prelude::*;
use almanac_app_core::{Param, ParamKind, Params};

use crate::{model::use_model, platform, theme::use_palette, widgets::*};

#[derive(PartialEq)]
pub struct ReportsScreen;

impl Component for ReportsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let snapshot = model.read();
        let Some(snapshot) = snapshot.as_ref() else {
            return rect();
        };
        let Some(ledger) = snapshot.view.ledger_id.as_ref() else {
            return rect().child(text("There's no ledger."));
        };
        let names = model.app.reports();
        if names.is_empty() {
            return rect().width(Size::fill()).child(small(
                "This ledger has no reports: its leader writes them, in the admin app.",
                p.text_muted,
            ));
        }
        rect()
            .width(Size::fill())
            .spacing(16.)
            .children(names.into_iter().map(|name| {
                ReportCard {
                    ledger: ledger.clone(),
                    name,
                }
                .into_element()
            }))
    }
}

/// One report: its parameters, asked for once it's shown, and making its file.
#[derive(PartialEq)]
struct ReportCard {
    ledger: String,
    name: String,
}

impl Component for ReportCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut params = use_state(|| None::<Result<Vec<Param>, String>>);
        let values = use_state(BTreeMap::<String, String>::new);
        let mut busy = use_state(|| false);
        let mut problem = use_state(|| None::<String>);
        let mut done = use_state(|| None::<String>);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        // asked again whenever the state changed, as they may come from it
        {
            let (model, name) = (model.clone(), self.name.clone());
            use_side_effect_with_deps(&generation, move |_| {
                let (model, name) = (model.clone(), name.clone());
                spawn(async move {
                    let asked = model.app.report_params(name).await;
                    params.set(Some(asked.map_err(|e| e.to_string())));
                });
            });
        }

        let make = {
            let (model, name) = (model.clone(), self.name.clone());
            move |()| {
                let given = Params(values.peek().clone());
                let (model, name) = (model.clone(), name.clone());
                problem.set(None);
                done.set(None);
                if platform::serves_reports() {
                    match model.app.report_address(&name, &given) {
                        Ok(address) => match platform::open_address(&address) {
                            Ok(()) => done.set(Some(format!("Opened {address}"))),
                            Err(err) => problem.set(Some(err)),
                        },
                        Err(err) => problem.set(Some(err.to_string())),
                    }
                    return;
                }
                busy.set(true);
                spawn(async move {
                    let made = model.app.make_report(name, given).await;
                    let shared = match made {
                        Ok(file) => platform::share(file).await,
                        Err(err) => Err(err.to_string()),
                    };
                    if let Err(err) = shared {
                        problem.set(Some(err));
                    }
                    busy.set(false);
                });
            }
        };

        let form: Element = match &*params.read() {
            None => small("…", p.text_muted).into(),
            Some(Err(err)) => small(err.clone(), p.error).into(),
            Some(Ok(wanted)) => rect()
                .width(Size::fill())
                .spacing(10.)
                .children(wanted.iter().map(|param| {
                    ParamField {
                        param: param.clone(),
                        values,
                    }
                    .into_element()
                }))
                .into(),
        };
        let ready = matches!(&*params.read(), Some(Ok(_))) && !busy();
        card(&p)
            .spacing(10.)
            .child(heading(self.name.clone()))
            .child(form)
            .maybe_child(failure(&p, problem.read().clone()))
            .map(done.read().clone(), |el, done| {
                el.child(small(done, p.text_muted))
            })
            .child(
                button_row().child(
                    Btn::new(match (platform::serves_reports(), busy()) {
                        (true, _) => "Open",
                        (false, false) => "Share",
                        (false, true) => "Making it…",
                    })
                    .enabled(ready)
                    .on_press(make),
                ),
            )
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&format!("{}/{}", self.ledger, self.name))
    }
}

/// How many choices a parameter has past which it's picked by typing to find one.
const MANY_CHOICES: usize = 12;

/// One of a report's parameters, kept in `values` as it's typed or picked.
#[derive(PartialEq)]
struct ParamField {
    param: Param,
    values: State<BTreeMap<String, String>>,
}

impl Component for ParamField {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let param = &self.param;
        let mut values = self.values;
        let name = param.name.clone();
        let typed = use_state(|| param.default.clone().unwrap_or_default());
        {
            let name = name.clone();
            use_side_effect(move || {
                let value = typed.read().clone();
                if values.peek().get(&name) != Some(&value) {
                    values.write().insert(name.clone(), value);
                }
            });
        }
        let label = if param.required {
            param.shown().to_string()
        } else {
            format!("{} (optional)", param.shown())
        };
        if param.kind == ParamKind::Choice {
            let mut typed = typed;
            let picked = typed.read().clone();
            let shown = param
                .choices
                .iter()
                .find(|c| c.value == picked)
                .map(|c| c.shown().to_string())
                .unwrap_or_else(|| "Pick one".into());
            return rect()
                .width(Size::fill())
                .spacing(4.)
                .child(small(label, p.text_muted))
                .child(if param.choices.is_empty() {
                    small("There's nothing to pick from yet.", p.text_muted).into_element()
                } else if param.choices.len() > MANY_CHOICES {
                    Picker {
                        choices: Rc::new(
                            (param.choices.iter())
                                .map(|c| (c.value.clone(), c.shown().to_string()))
                                .collect(),
                        ),
                        picked: typed,
                    }
                    .into_element()
                } else {
                    Select::new()
                        .cursor(CursorIcon::Pointer)
                        .selected_item(shown)
                        .children(param.choices.iter().map(|choice| {
                            let value = choice.value.clone();
                            MenuItem::new()
                                .selected(choice.value == picked)
                                .on_press(move |_| typed.set(value.clone()))
                                .child(choice.shown().to_string())
                                .into_element()
                        }))
                        .into_element()
                });
        }
        let placeholder = match param.kind {
            ParamKind::Number => Some("A number".to_string()),
            ParamKind::Date => Some("yyyy-mm-dd".to_string()),
            ParamKind::Month => Some("yyyy-mm".to_string()),
            _ => None,
        };
        rect()
            .width(Size::fill())
            .child(Field::new(typed).label(label).placeholder(placeholder))
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.param.name)
    }
}
