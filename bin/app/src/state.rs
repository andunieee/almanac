//! The selected ledger's state at a path, as the server's query view has it, shown as a tree
//! to unfold.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use freya::prelude::*;
use almanac_app_core::{PathKey, StateRead, hypereffect::Value};
use almanac_common::schema::{dotted, parse_path};

use crate::{model::use_model, theme::use_palette, widgets::*};

/// The state at a dotted path, which a key in it can focus on, browsed like files: back to the
/// paths read before, or up from the one read.
#[derive(PartialEq)]
pub struct StateScreen;

impl Component for StateScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut path = use_state(String::new);
        // what was read, and at which path
        let mut result = use_state(|| None::<(String, Result<StateRead, String>)>);
        // the paths read before it, the latest last
        let mut back = use_state(Vec::<String>::new);
        let mut unfolded = use_state(HashSet::<String>::new);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let ledger = model.read().as_ref().and_then(|s| s.view.ledger_id.clone());
        {
            let model = model.clone();
            use_side_effect_with_deps(&ledger, move |_| unfolded.set(model.unfolded()));
        }
        // reads at a path, remembering the one read before unless it's going back to it
        let read_at = {
            let model = model.clone();
            move |at: String, remember: bool| {
                let before = result.peek().as_ref().map(|(before, _)| before.clone());
                if remember && let Some(before) = before.filter(|before| *before != at) {
                    back.write().push(before);
                }
                let read = model.state_at(&at);
                path.set(at.clone());
                result.set(Some((at, read)));
            }
        };
        // read the whole state at first, and what's shown again whenever anything changed
        let mut read_again = read_at.clone();
        use_side_effect_with_deps(&generation, move |_| {
            let at = result.peek().as_ref().map(|(at, _)| at.clone());
            read_again(at.unwrap_or_default(), false)
        });
        if model
            .read()
            .as_ref()
            .is_none_or(|s| s.view.ledger.is_none())
        {
            return rect().child(text("There's no ledger."));
        }
        let read_typed = {
            let mut read_at = read_at.clone();
            move || read_at(path.peek().trim().to_string(), true)
        };
        let (mut on_submit, mut on_press) = (read_typed.clone(), read_typed);
        let mut go_back = read_at.clone();
        let mut go_up = read_at.clone();
        let mut focus = read_at;
        // every object and array in what's shown, by the paths the trees remember them at
        let branches = move || {
            let mut found = Vec::new();
            if let Some((at, Ok(read))) = &*result.peek() {
                branches(&read.value, &mut parse_path(at), &mut found);
            }
            found
        };
        let (open_all, close_all) = (branches.clone(), branches);
        let (model_open, model_close) = (model.clone(), model.clone());
        let on_focus = EventHandler::new(move |at: String| focus(at, true));
        let can_go_back = !back.read().is_empty();
        let shown = result.read();
        let at = shown.as_ref().map_or("", |(at, _)| at.as_str());
        let up = (!at.is_empty()).then(|| {
            let parent = at
                .rsplit_once('.')
                .map_or("", |(parent, _)| parent)
                .to_string();
            rect()
                .horizontal()
                .width(Size::fill())
                .spacing(8.)
                .cursor(CursorIcon::Pointer)
                .on_press(move |_| go_up(parent.clone(), true))
                .child(label().width(Size::px(ARROW)).color(p.text_muted).text("↑"))
                .child(label().font_family(MONO).text(".."))
        });

        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(
                Field::new(path)
                    .label("Path".to_string())
                    .placeholder("the whole state, or e.g. months.2026-12".to_string())
                    .on_submit(move |_| on_submit()),
            )
            .child(
                button_row()
                    .child(Btn::new("Read").on_press(move |()| on_press()))
                    .child(
                        Btn::new("‹ Back")
                            .outline()
                            .enabled(can_go_back)
                            .on_press(move |()| {
                                let before = back.write().pop();
                                if let Some(before) = before {
                                    go_back(before, false);
                                }
                            }),
                    )
                    .child(Btn::new("Open all").outline().on_press(move |()| {
                        let mut unfolded = unfolded.write();
                        unfolded.extend(open_all());
                        model_open.set_unfolded(&unfolded);
                    }))
                    .child(Btn::new("Close all").outline().on_press(move |()| {
                        let mut unfolded = unfolded.write();
                        for path in close_all() {
                            unfolded.remove(&path);
                        }
                        model_close.set_unfolded(&unfolded);
                    })),
            )
            .child(match &*shown {
                None => small("Reading…", p.text_muted).into_element(),
                Some((_, result)) => card(&p)
                    .spacing(2.)
                    .maybe_child(up)
                    .child(match result {
                        Err(err) => small(err.clone(), p.error).into_element(),
                        Ok(read) if read.value == Value::Null => {
                            small("Nothing there.", p.text_muted).into_element()
                        }
                        Ok(read) => rect()
                            .width(Size::fill())
                            .spacing(8.)
                            .child(Tree {
                                value: read.value.clone(),
                                name: None,
                                heading: (!at.is_empty()).then(|| formal(&parse_path(at))),
                                at: format!("state/{at}"),
                                depth: 0,
                                path: Some(parse_path(at)),
                                on_focus: Some(on_focus),
                                shown: Rc::new(read.shown.clone()),
                                unfolded: Some(unfolded),
                            })
                            .into_element(),
                    })
                    .into_element(),
            })
    }
}

/// A JSON value, its objects and arrays folded past the first levels.
#[derive(PartialEq)]
pub struct Tree {
    pub value: Value,
    pub name: Option<String>,
    /// what the root shows instead of a key: where it is in the state
    pub heading: Option<String>,
    /// where it is, which keys it apart from its siblings
    pub at: String,
    pub depth: usize,
    /// its keys from the state's root (or from the values', for an entry's), to focus on it
    /// by pressing its key, if there's `on_focus`
    pub path: Option<Vec<PathKey>>,
    pub on_focus: Option<EventHandler<String>>,
    /// how the values at some of the paths show instead (see [`StateRead::shown`]), with what
    /// they are in a tooltip
    pub shown: Rc<HashMap<Vec<PathKey>, String>>,
    /// the paths unfolded below the root, remembered, which are folded otherwise
    pub unfolded: Option<State<HashSet<String>>>,
}

/// How wide the arrow that folds a tree is, which a leaf leaves blank to line up with it.
const ARROW: f32 = 14.;

impl Component for Tree {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let depth = self.depth;
        let model = use_model();
        let mut folds = use_state(move || depth < 2);
        let remembered =
            (self.unfolded.filter(|_| depth > 0)).zip(self.path.as_ref().map(|path| formal(path)));
        let open = match &remembered {
            Some((unfolded, path)) => unfolded.read().contains(path),
            None => folds(),
        };
        let toggle = move || match &remembered {
            Some((unfolded, path)) => {
                let mut state = *unfolded;
                let mut unfolded = state.write();
                if !unfolded.remove(path) {
                    unfolded.insert(path.clone());
                }
                model.set_unfolded(&unfolded);
            }
            None => folds.toggle(),
        };
        let (mut toggle, mut toggle_preview) = (toggle.clone(), toggle);
        let heading = self.heading.as_ref().map(|heading| {
            label()
                .color(p.text_muted)
                .font_family(MONO)
                .max_lines(1)
                .text(heading.clone())
        });
        let key = self.name.as_ref().map(|name| {
            let key = label().color(p.text).max_lines(1).text(format!("{name}:"));
            match (&self.path, &self.on_focus) {
                (Some(path), Some(on_focus)) => {
                    // as people write it, in the path's box
                    let (path, on_focus) = (dotted(path), on_focus.clone());
                    key.cursor(CursorIcon::Pointer)
                        .on_press(move |_| on_focus.call(path.clone()))
                }
                _ => key,
            }
        });
        let children: Vec<(PathKey, Value)> = match &self.value {
            Value::Object(map) => (map.iter())
                .map(|(k, v)| (PathKey::Key(k.clone()), v.clone()))
                .collect(),
            Value::Array(items) => (items.iter().enumerate())
                .map(|(i, v)| (PathKey::Index(i as u64), v.clone()))
                .collect(),
            leaf => {
                let instead = self.path.as_ref().and_then(|path| self.shown.get(path));
                let (shown, color) = match (instead, leaf) {
                    (Some(instead), _) => (instead.clone(), p.text),
                    (None, Value::String(s)) => (s.clone(), p.accent),
                    (None, other) => (other.to_string(), p.text),
                };
                let value = SelectableText::new()
                    .span(shown)
                    .width(Size::flex(1.))
                    .font_family(MONO)
                    .color(color);
                // what it is, when it shows as something else
                let value = match instead {
                    Some(_) => rect()
                        .width(Size::flex(1.))
                        .child(
                            TooltipContainer::new(Tooltip::new_text(leaf.to_string())).child(value),
                        )
                        .into_element(),
                    None => value.into_element(),
                };
                return rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .maybe(self.name.is_some() || heading.is_some(), |el| {
                        el.child(rect().width(Size::px(ARROW)))
                    })
                    .maybe_child(heading)
                    .maybe_child(key)
                    .child(value)
                    .into_element();
            }
        };
        let (at, path, on_focus) = (self.at.clone(), self.path.clone(), self.on_focus.clone());
        rect()
            .width(Size::fill())
            .spacing(2.)
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .child(
                        label()
                            .width(Size::px(ARROW))
                            .cursor(CursorIcon::Pointer)
                            .color(p.text_muted)
                            .on_press(move |_| toggle())
                            .text(if open { "▾" } else { "▸" }),
                    )
                    .maybe_child(heading)
                    .maybe_child(key)
                    // what it holds, unless it's unfolded and shows it below
                    .maybe(!open, |el| {
                        el.child(
                            label()
                                .width(Size::flex(1.))
                                .max_lines(1)
                                .text_overflow(TextOverflow::Ellipsis)
                                .cursor(CursorIcon::Pointer)
                                .font_family(MONO)
                                .color(p.text_muted)
                                .on_press(move |_| toggle_preview())
                                .text(preview(&self.value, PREVIEW_LEN)),
                        )
                    }),
            )
            .maybe(open, |el| {
                el.child(
                    rect()
                        .width(Size::fill())
                        .padding((0., 0., 0., ARROW + 8.))
                        .spacing(2.)
                        .children(children.into_iter().map(|(key, value)| {
                            let name = key.to_string();
                            Tree {
                                at: format!("{at}/{name}"),
                                path: path.as_ref().map(|path| {
                                    let mut path = path.clone();
                                    path.push(key);
                                    path
                                }),
                                on_focus: on_focus.clone(),
                                shown: self.shown.clone(),
                                unfolded: self.unfolded,
                                value,
                                name: Some(name),
                                heading: None,
                                depth: depth + 1,
                            }
                            .into_element()
                        })),
                )
            })
            .into_element()
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&format!("tree/{}", self.at))
    }
}

/// A path as code writes it: `["months"]["2026-12"][0]`.
fn formal(path: &[PathKey]) -> String {
    path.iter()
        .map(|key| match key {
            PathKey::Key(key) => format!("[{}]", Value::String(key.clone())),
            PathKey::Index(i) => format!("[{i}]"),
        })
        .collect()
}

/// The paths of `value`'s objects and arrays, itself at `path`, as code writes them.
fn branches(value: &Value, path: &mut Vec<PathKey>, found: &mut Vec<String>) {
    let children: Vec<(PathKey, &Value)> = match value {
        Value::Object(map) => (map.iter())
            .map(|(k, v)| (PathKey::Key(k.clone()), v))
            .collect(),
        Value::Array(items) => (items.iter().enumerate())
            .map(|(i, v)| (PathKey::Index(i as u64), v))
            .collect(),
        _ => return,
    };
    found.push(formal(path));
    for (key, child) in children {
        path.push(key);
        branches(child, path, found);
        path.pop();
    }
}

/// About how many characters a folded object or array shows of what it holds.
const PREVIEW_LEN: usize = 120;

/// How long a string or number in a preview gets before it's cut short.
const PREVIEW_VALUE_LEN: usize = 24;

/// What a folded object or array holds, on one line: its keys and values, the values cut short,
/// the objects and arrays in it folded too, and cut short past about `len` characters.
fn preview(value: &Value, len: usize) -> String {
    let (open, close, items): (&str, &str, Vec<String>) = match value {
        Value::Object(map) => (
            "{",
            "}",
            map.iter()
                .map(|(k, v)| format!("{k}: {}", preview_value(v)))
                .collect(),
        ),
        Value::Array(items) => ("[", "]", items.iter().map(preview_value).collect()),
        leaf => return preview_value(leaf),
    };
    let mut shown = open.to_string();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            shown.push_str(", ");
        }
        if shown.chars().count() >= len {
            shown.push('…');
            break;
        }
        shown.push_str(item);
    }
    shown.push_str(close);
    shown
}

fn preview_value(value: &Value) -> String {
    let cut = |s: String| match s.char_indices().nth(PREVIEW_VALUE_LEN) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s,
    };
    match value {
        Value::Object(map) if map.is_empty() => "{}".into(),
        Value::Object(_) => "{…}".into(),
        Value::Array(items) if items.is_empty() => "[]".into(),
        Value::Array(_) => "[…]".into(),
        Value::String(s) => format!("\"{}\"", cut(s.clone()).replace('\n', " ")),
        other => cut(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_paths_as_code_does() {
        let path = vec![
            PathKey::Key("months".into()),
            PathKey::Key("say \"hi\"".into()),
            PathKey::Index(0),
        ];
        assert_eq!(formal(&path), r#"["months"]["say \"hi\""][0]"#);
        assert_eq!(formal(&[]), "");
    }
}
