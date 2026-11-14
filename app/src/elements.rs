//! Draws the program's hypereffect elements. Rust has resolved them already (app_core's
//! `view`); this only draws them with Freya's widgets, picking how each variant looks.

use app_core::{Input as UiInput, UiView, Widget};
use freya::prelude::*;

use crate::{model::Model, theme::Palette, widgets::*};

fn gap(name: &str) -> f32 {
    match name {
        "none" => 0.,
        "small" => 4.,
        "large" => 16.,
        _ => 8.,
    }
}

/// The root's elements, one under the other.
pub fn ui_content(view: &UiView, model: &Model, p: Palette) -> Rect {
    let cx = Cx { view, model, p };
    rect()
        .width(Size::fill())
        .spacing(gap("medium"))
        .children(cx.children(&view.root, false))
}

struct Cx<'a> {
    view: &'a UiView,
    model: &'a Model,
    p: Palette,
}

impl Cx<'_> {
    fn children(&self, ids: &[String], in_row: bool) -> Vec<Element> {
        ids.iter()
            .filter_map(|id| self.element(id, in_row))
            .collect()
    }

    /// Reports what the user did with the element `id`.
    fn on<T: 'static>(
        &self,
        id: &str,
        input: impl Fn(T) -> UiInput + 'static,
    ) -> impl FnMut(T) + 'static {
        let (model, id) = (self.model.clone(), id.to_string());
        move |value| model.input(&id, input(value))
    }

    /// Reports choosing `value` in the select `id`, whatever the event says.
    fn pick<T: 'static>(&self, id: &str, value: &str) -> impl FnMut(T) + 'static {
        let value = value.to_string();
        self.on(id, move |_: T| UiInput::Select {
            value: value.clone(),
        })
    }

    /// The element `id`, or nothing while it's hidden or hasn't arrived. Children of rows take
    /// the room they need; those of columns, the whole width.
    fn element(&self, id: &str, in_row: bool) -> Option<Element> {
        let w = self.view.elements.get(id)?;
        let p = &self.p;
        let width = if in_row { Size::auto() } else { Size::fill() };
        let element: Element = match w {
            Widget::Column {
                children,
                gap: g,
                align,
            } => rect()
                .width(width)
                .spacing(gap(g))
                .cross_align(match align.as_str() {
                    "center" => Alignment::center(),
                    "end" => Alignment::end(),
                    _ => Alignment::start(),
                })
                .children(self.children(children, false))
                .into(),

            Widget::Row {
                children,
                gap: g,
                align,
                justify,
                wrap,
            } => rect()
                .horizontal()
                .width(width)
                .spacing(gap(g))
                .cross_align(match align.as_str() {
                    "start" => Alignment::start(),
                    "end" => Alignment::end(),
                    _ => Alignment::center(),
                })
                .main_align(match justify.as_str() {
                    "center" => Alignment::center(),
                    "end" => Alignment::end(),
                    "between" => Alignment::SpaceBetween,
                    _ => Alignment::start(),
                })
                .maybe(*wrap, |el| el.content(Content::wrap_spacing(gap(g))))
                .maybe(!*wrap, |el| el.content(Content::flex()))
                .children(self.children(children, true))
                .into(),

            Widget::Card {
                title: t,
                children,
                gap: g,
            } => card(p)
                .width(width)
                .spacing(gap(g))
                .map(t.clone(), |el, t| el.child(title(t)))
                .children(self.children(children, false))
                .into(),

            Widget::ItemList { children, empty } => rect()
                .width(width)
                .spacing(4.)
                .maybe(children.is_empty(), |el| {
                    el.map(empty.clone(), |el, e| el.child(small(e, p.text_muted)))
                })
                .children(self.children(children, false))
                .into(),

            Widget::Tabs { tabs, selected } => {
                let index = tabs.iter().position(|t| t.id == *selected).unwrap_or(0);
                let labels: Vec<String> = tabs.iter().map(|t| t.label.clone()).collect();
                let ids: Vec<String> = tabs.iter().map(|t| t.id.clone()).collect();
                rect()
                    .width(width)
                    .spacing(8.)
                    .child(tab_bar(
                        p,
                        &labels,
                        index,
                        self.on(id, move |i: usize| UiInput::Tab { id: ids[i].clone() }),
                    ))
                    .maybe_child(
                        (!selected.is_empty())
                            .then(|| self.element(selected, false))
                            .flatten(),
                    )
                    .into()
            }

            Widget::Tab {
                children, gap: g, ..
            } => rect()
                .width(width)
                .spacing(gap(g))
                .children(self.children(children, false))
                .into(),

            Widget::Dialog {
                open,
                title: t,
                children,
                dismissable,
            } => {
                let mut dismiss = self.on(id, |()| UiInput::Dismiss);
                let dismissable = *dismissable;
                Popup::new()
                    .key(id)
                    .on_close_request(move |()| {
                        if dismissable {
                            dismiss(())
                        }
                    })
                    .maybe(*open, |popup| {
                        popup
                            .map(t.clone(), |el, t| el.child(PopupTitle::new(t)))
                            .child(
                                PopupContent::new().child(
                                    rect()
                                        .width(Size::fill())
                                        .spacing(12.)
                                        .children(self.children(children, false)),
                                ),
                            )
                    })
                    .into()
            }

            Widget::Text { text: t, variant } => {
                let l = label().width(width).text(t.clone());
                match variant.as_str() {
                    "h1" => l.font_size(26.).font_weight(FontWeight::BOLD),
                    "h2" => l.font_size(21.).font_weight(FontWeight::BOLD),
                    "h3" => l.font_size(17.).font_weight(FontWeight::SEMI_BOLD),
                    "caption" => l.font_size(12.).color(p.text_muted),
                    "code" => l.font_family(MONO).font_size(13.),
                    _ => l.font_size(15.),
                }
                .into()
            }

            Widget::Notice {
                title: t,
                text: s,
                variant,
            } => {
                let (background, color) = p.tone(variant);
                tinted_card(background, color)
                    .width(width)
                    .map(t.clone(), |el, t| el.child(title(t)))
                    .child(text(s.clone()))
                    .into()
            }

            Widget::Badge { text: s, variant } => badge(p, variant, s.clone()).into(),

            // drawing images needs a loader; until then, say what's there
            Widget::Image { alt, .. } => small(
                format!("[{}]", if alt.is_empty() { "image" } else { alt }),
                p.text_muted,
            )
            .width(width)
            .into(),

            Widget::Divider => divider(p).into(),

            Widget::Progress {
                value,
                label: l,
                variant,
            } => {
                let bar: Element = match value {
                    Some(v) if variant != "spinner" => {
                        ProgressBar::new((v.clamp(0., 1.) * 100.) as f32)
                            .width(Size::fill())
                            .into()
                    }
                    _ => CircularLoader::new().into(),
                };
                rect()
                    .width(width)
                    .spacing(4.)
                    .map(l.clone(), |el, l| el.child(small(l, p.text_muted)))
                    .child(bar)
                    .into()
            }

            Widget::Button {
                label: l,
                variant,
                enabled,
            } => Btn::new(l.clone())
                .kind(match variant.as_str() {
                    "primary" => BtnKind::Filled,
                    "plain" => BtnKind::Text,
                    "success" => BtnKind::Success,
                    "failure" => BtnKind::Danger,
                    _ => BtnKind::Outline,
                })
                .enabled(*enabled)
                .on_press(self.on(id, |()| UiInput::Press))
                .into(),

            Widget::Input {
                label: l,
                placeholder,
                error,
                value,
                variant,
                enabled,
            } => {
                let field = Field::new(WritableSetter::new(
                    value.clone(),
                    self.on(id, |value| UiInput::Text { value }),
                ))
                .label(l.clone())
                .placeholder(placeholder.clone())
                .error(error.clone())
                .password(variant == "password")
                .multiline(variant == "multiline")
                .enabled(*enabled)
                .on_blur(self.on(id, |()| UiInput::Commit));
                let field = if variant == "multiline" {
                    field
                } else {
                    field.on_submit(self.on(id, |_: String| UiInput::Submit))
                };
                // keyed: its editor and focus stay its own as others come and go
                rect()
                    .key(id)
                    .width(if in_row { Size::flex(1.) } else { Size::fill() })
                    .min_width(Size::px(120.))
                    .child(field)
                    .into()
            }

            Widget::Checkbox {
                label: l,
                checked,
                variant,
                enabled,
            } => check_row(
                p,
                *checked,
                variant == "switch",
                *enabled,
                l.clone(),
                self.on(id, |value| UiInput::Checked { value }),
            )
            .width(width)
            .into(),

            Widget::Select {
                label: l,
                options,
                selected,
                variant,
                enabled,
            } => {
                let is = |value: &str| selected.as_deref() == Some(value);
                let control: Element = match variant.as_str() {
                    "radio" => rect()
                        .width(Size::fill())
                        .children(options.iter().map(|o| {
                            radio_row(
                                is(&o.value),
                                *enabled,
                                o.label.clone(),
                                self.pick(id, &o.value),
                            )
                            .into_element()
                        }))
                        .into(),
                    "segmented" => SegmentedButton::new()
                        .children(options.iter().map(|o| {
                            ButtonSegment::new()
                                .key(&o.value)
                                .selected(is(&o.value))
                                .enabled(*enabled)
                                .on_press(self.pick(id, &o.value))
                                .child(o.label.clone())
                                .into_element()
                        }))
                        .into(),
                    _ => {
                        let current = options
                            .iter()
                            .find(|o| is(&o.value))
                            .map_or("Choose…".to_string(), |o| o.label.clone());
                        if *enabled {
                            Select::new()
                                .selected_item(current)
                                .children(options.iter().map(|o| {
                                    MenuItem::new()
                                        .selected(is(&o.value))
                                        .on_press(self.pick(id, &o.value))
                                        .child(o.label.clone())
                                        .into_element()
                                }))
                                .into()
                        } else {
                            Btn::new(current).outline().enabled(false).into()
                        }
                    }
                };
                rect()
                    .width(width)
                    .spacing(4.)
                    .map(l.clone(), |el, l| el.child(small(l, p.text_muted)))
                    .child(control)
                    .into()
            }

            Widget::Slider {
                label: l,
                value,
                min,
                max,
                step,
                enabled,
            } => {
                let (min, max, step) = (*min, *max, *step);
                let span = (max - min).max(f64::EPSILON);
                let percent = (value - min) / span * 100.;
                let mut on = self.on(id, |value| UiInput::Slide { value });
                let mut last = *value;
                let moved = move |percent: f64| {
                    let mut value = min + percent.clamp(0., 100.) / 100. * span;
                    if step > 0. {
                        value = (min + ((value - min) / step).round() * step).clamp(min, max);
                    }
                    if value != last {
                        last = value;
                        on(value);
                    }
                };
                rect()
                    .width(width)
                    .spacing(4.)
                    .map(l.clone(), |el, l| el.child(small(l, p.text_muted)))
                    .child(
                        Slider::new(moved)
                            .value(percent)
                            .enabled(*enabled)
                            .size(Size::fill()),
                    )
                    .into()
            }
        };
        Some(element)
    }
}
