//! The selected ledger's entries, as the server's query view has them: filtered by kind and time,
//! each shown as a tree to unfold.

use freya::prelude::*;
use rigatonn_app_core::FoundEntry;

use crate::{
    model::use_model,
    state::Tree,
    theme::{Palette, use_palette},
    widgets::*,
};

/// The entries, oldest first, filtered by kind and time.
#[derive(PartialEq)]
pub struct EntriesScreen;

impl Component for EntriesScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let kinds = use_state(String::new);
        let from = use_state(String::new);
        let to = use_state(String::new);
        let limit = use_state(|| "50".to_string());
        let mut result = use_state(|| None::<Result<Vec<FoundEntry>, String>>);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let find = {
            let model = model.clone();
            move || {
                let found = match limit.peek().trim().parse::<u32>() {
                    Ok(limit) => model.find_entries(&kinds.peek(), &from.peek(), &to.peek(), limit),
                    Err(_) => Err("At most how many? Give a number.".into()),
                };
                result.set(Some(found));
            }
        };
        let mut find_again = find.clone();
        use_side_effect_with_deps(&generation, move |_| find_again());
        let mut on_press = find;
        if model
            .read()
            .as_ref()
            .is_none_or(|s| s.view.ledger.is_none())
        {
            return rect().child(text("There's no ledger."));
        }

        let found: Element = match &*result.read() {
            None => small("Reading…", p.text_muted).into_element(),
            Some(Err(err)) => small(err.clone(), p.error).into_element(),
            Some(Ok(entries)) if entries.is_empty() => {
                small("No entries match.", p.text_muted).into_element()
            }
            Some(Ok(entries)) => rect()
                .width(Size::fill())
                .spacing(12.)
                .child(small(
                    match entries.len() {
                        1 => "1 entry".into(),
                        n => format!("{n} entries, oldest first"),
                    },
                    p.text_muted,
                ))
                .children(
                    entries
                        .iter()
                        .map(|entry| entry_card(&p, entry).into_element()),
                )
                .into_element(),
        };
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(
                Field::new(kinds)
                    .label("Kinds".to_string())
                    .placeholder("any, or e.g. expense, refund".to_string()),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Field::new(from)
                                .label("From".to_string())
                                .placeholder("yyyy-mm-dd".to_string()),
                        ),
                    )
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Field::new(to)
                                .label("To".to_string())
                                .placeholder("yyyy-mm-dd".to_string()),
                        ),
                    ),
            )
            .child(Field::new(limit).label("At most".to_string()))
            .child(button_row().child(Btn::new("Find").on_press(move |()| on_press())))
            .child(found)
    }
}

fn entry_card(p: &Palette, entry: &FoundEntry) -> Rect {
    card(p)
        .child(title(entry.kind.clone()))
        .child(small(
            format!("{} · by {}", entry.when_text, entry.author),
            p.text_muted,
        ))
        .child(Tree {
            value: entry.values.clone(),
            name: None,
            at: entry.id.clone(),
            depth: 1,
            // paths in its values, for what shows as something else
            path: Some(String::new()),
            on_focus: None,
            shown: std::rc::Rc::new(entry.shown.clone()),
        })
}
