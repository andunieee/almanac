//! Small building blocks every screen uses: text styles, buttons, cards, fields, tabs.

use almanac_i18n::t;
use freya::{elements::image::ImageHandle, engine::prelude::AlphaType, prelude::*};

use crate::theme::{Palette, mix, palette, use_palette};

pub const MONO: &str = "monospace";

/// Body text that wraps to the width it is given.
pub fn text(s: impl Into<String>) -> Label {
    label().width(Size::fill()).text(s.into())
}

pub fn heading(s: impl Into<String>) -> Label {
    label()
        .width(Size::fill())
        .font_size(18.)
        .font_weight(FontWeight::SEMI_BOLD)
        .text(s.into())
}

pub fn title(s: impl Into<String>) -> Label {
    label()
        .width(Size::fill())
        .font_size(15.)
        .font_weight(FontWeight::SEMI_BOLD)
        .text(s.into())
}

pub fn small(s: impl Into<String>, color: Color) -> Label {
    label()
        .width(Size::fill())
        .font_size(12.)
        .color(color)
        .text(s.into())
}

/// Small text that can be selected and copied: what went wrong, or how something goes.
pub fn note(s: impl Into<String>, color: Color) -> SelectableText {
    SelectableText::new()
        .font_size(12.)
        .color(color)
        .width(Size::fill())
        .span(s.into())
}

/// Monospaced text that can be selected and copied.
pub fn code(s: impl Into<String>, color: Color) -> SelectableText {
    SelectableText::new()
        .font_family(MONO)
        .font_size(12.)
        .color(color)
        .width(Size::fill())
        .span(s.into())
}

pub fn divider(p: &Palette) -> Rect {
    rect()
        .width(Size::fill())
        .height(Size::px(1.))
        .background(p.border)
}

/// A rounded surface holding a group of content.
pub fn card(p: &Palette) -> Rect {
    rect()
        .width(Size::fill())
        .background(p.surface)
        .border(Border::new().fill(p.border).width(1.))
        .corner_radius(p.card_radius)
        .padding(14.)
        .spacing(6.)
}

/// A card tinted with a colour and its readable text colour.
pub fn tinted_card(background: Color, color: Color) -> Rect {
    rect()
        .width(Size::fill())
        .background(background)
        .color(color)
        .corner_radius(palette().card_radius)
        .padding(14.)
        .spacing(4.)
}

/// Buttons in a row that wraps on narrow screens.
pub fn button_row() -> Rect {
    rect()
        .horizontal()
        .width(Size::fill())
        .content(Content::wrap_spacing(8.))
        .spacing(8.)
        .cross_align(Alignment::center())
}

/// What went wrong, in the error colour, if anything did.
pub fn failure(p: &Palette, problem: Option<String>) -> Option<SelectableText> {
    problem.map(|s| note(s, p.error))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum BtnKind {
    Filled,
    Outline,
    Text,
    Danger,
}

/// A button. Filled for the main action, outline and text for the others, danger for what
/// can't be undone.
#[derive(PartialEq)]
pub struct Btn {
    label: String,
    kind: BtnKind,
    enabled: bool,
    on_press: Option<EventHandler<()>>,
    key: DiffKey,
}

impl Btn {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: BtnKind::Filled,
            enabled: true,
            on_press: None,
            key: DiffKey::None,
        }
    }
    pub fn kind(mut self, kind: BtnKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn outline(self) -> Self {
        self.kind(BtnKind::Outline)
    }
    pub fn text(self) -> Self {
        self.kind(BtnKind::Text)
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn on_press(mut self, on_press: impl Into<EventHandler<()>>) -> Self {
        self.on_press = Some(on_press.into());
        self
    }
}

impl KeyExt for Btn {
    fn key_mut(&mut self) -> &mut DiffKey {
        &mut self.key
    }
}

impl Component for Btn {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let mut hovered = use_state(|| false);
        let (background, color, border) = match self.kind {
            BtnKind::Filled => (p.accent, p.on_accent, None),
            BtnKind::Outline => (Color::TRANSPARENT, p.accent, Some(p.border)),
            BtnKind::Text => (Color::TRANSPARENT, p.accent, None),
            BtnKind::Danger => (p.error, p.on_error, None),
        };
        let background = if self.enabled && hovered() {
            if background == Color::TRANSPARENT {
                p.hover
            } else {
                mix(background, color, 0.1)
            }
        } else {
            background
        };
        let on_press = self.on_press.clone();
        let enabled = self.enabled;
        let compact = self.kind == BtnKind::Text;

        rect()
            .horizontal()
            .cross_align(Alignment::center())
            .main_align(Alignment::center())
            .min_height(Size::px(if compact { 32. } else { 38. }))
            .padding(if compact { (6., 10.) } else { (8., 18.) })
            .corner_radius(p.button_radius)
            .background(background)
            .color(color)
            .map(border, |el, b| el.border(Border::new().fill(b).width(1.)))
            .maybe(!enabled, |el| el.opacity(0.45))
            .a11y_role(AccessibilityRole::Button)
            .a11y_focusable(enabled)
            .cursor(if enabled {
                CursorIcon::Pointer
            } else {
                CursorIcon::NotAllowed
            })
            .on_pointer_enter(move |_| hovered.set(true))
            .on_pointer_leave(move |_| hovered.set(false))
            .on_press(move |_| {
                if enabled && let Some(h) = &on_press {
                    h.call(());
                }
            })
            .child(
                label()
                    .font_weight(FontWeight::SEMI_BOLD)
                    .max_lines(1)
                    .text(self.label.clone()),
            )
    }

    fn render_key(&self) -> DiffKey {
        self.key.clone().or(self.default_key())
    }
}

/// A text field, with its label if it's given one. Besides what's typed, it can report Enter
/// and the focus leaving it.
#[derive(PartialEq)]
pub struct Field {
    value: WritableSetter<String>,
    label: Option<String>,
    placeholder: Option<String>,
    mode: InputMode,
    multiline: bool,
    enabled: bool,
    on_submit: Option<EventHandler<String>>,
    on_blur: Option<EventHandler<()>>,
    key: DiffKey,
}

impl Field {
    pub fn new(value: impl Into<WritableSetter<String>>) -> Self {
        Self {
            value: value.into(),
            label: None,
            placeholder: None,
            mode: InputMode::Shown,
            multiline: false,
            enabled: true,
            on_submit: None,
            on_blur: None,
            key: DiffKey::None,
        }
    }
    pub fn label(mut self, label: impl Into<Option<String>>) -> Self {
        self.label = label.into();
        self
    }
    pub fn placeholder(mut self, placeholder: impl Into<Option<String>>) -> Self {
        self.placeholder = placeholder.into();
        self
    }
    pub fn password(mut self, password: bool) -> Self {
        self.mode = if password {
            InputMode::new_password()
        } else {
            InputMode::Shown
        };
        self
    }
    pub fn multiline(mut self, multiline: bool) -> Self {
        self.multiline = multiline;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn on_submit(mut self, on_submit: impl Into<EventHandler<String>>) -> Self {
        self.on_submit = Some(on_submit.into());
        self
    }
    pub fn on_blur(mut self, on_blur: impl Into<EventHandler<()>>) -> Self {
        self.on_blur = Some(on_blur.into());
        self
    }
}

impl KeyExt for Field {
    fn key_mut(&mut self) -> &mut DiffKey {
        &mut self.key
    }
}

impl Component for Field {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let a11y_id = use_hook(AccessibilityId::new_unique);
        let focus = use_focus(a11y_id);
        let mut was_focused = use_state(|| false);
        let on_blur = use_reactive(&self.on_blur);
        use_side_effect(move || {
            let focused = focus() != Focus::Not;
            if *was_focused.peek()
                && !focused
                && let Some(on_blur) = &*on_blur.peek()
            {
                on_blur.call(());
            }
            if *was_focused.peek() != focused {
                was_focused.set(focused);
            }
        });

        let mut input = Input::new(self.value.clone())
            .a11y_id(a11y_id)
            .width(Size::fill())
            .mode(self.mode)
            .multiline(self.multiline)
            .enabled(self.enabled);
        if self.multiline {
            input = input.height(Size::px(96.));
        }
        if let Some(placeholder) = &self.placeholder {
            input = input.placeholder(placeholder.clone());
        }
        if let Some(on_submit) = &self.on_submit {
            input = input.on_submit(on_submit.clone());
        }

        rect()
            .width(Size::fill())
            .spacing(4.)
            .map(self.label.clone(), |el, l| el.child(small(l, p.text_muted)))
            .child(input)
    }

    fn render_key(&self) -> DiffKey {
        self.key.clone().or(self.default_key())
    }
}

/// A checkbox (or switch) with its label, all of it pressable.
pub fn check_row(
    p: &Palette,
    checked: bool,
    switch: bool,
    enabled: bool,
    title: impl Into<String>,
    on_toggle: impl Into<EventHandler<bool>>,
) -> Rect {
    let on_toggle: EventHandler<bool> = on_toggle.into();
    let mark: Element = if switch {
        let on_toggle = on_toggle.clone();
        Switch::new(WritableSetter::new(checked, move |v| on_toggle.call(v)))
            .enabled(enabled)
            .into()
    } else {
        Checkbox::new().selected(checked).into()
    };
    rect()
        .horizontal()
        .width(Size::fill())
        .content(Content::flex())
        .cross_align(Alignment::center())
        .spacing(10.)
        .padding((4., 2.))
        .maybe(!enabled, |el| el.opacity(0.45))
        .a11y_role(if switch {
            AccessibilityRole::Switch
        } else {
            AccessibilityRole::CheckBox
        })
        .a11y_focusable(enabled)
        .cursor(if enabled {
            CursorIcon::Pointer
        } else {
            CursorIcon::NotAllowed
        })
        .on_press(move |_| {
            if enabled {
                on_toggle.call(!checked)
            }
        })
        .child(mark)
        .child(
            label()
                .width(Size::flex(1.))
                .color(p.text)
                .text(title.into()),
        )
}

/// A row of tabs, the selected one underlined. Calls back with the index pressed.
pub fn tab_bar(
    p: &Palette,
    labels: &[String],
    selected: usize,
    on_select: impl Into<EventHandler<usize>>,
) -> Rect {
    let on_select: EventHandler<usize> = on_select.into();
    rect()
        .horizontal()
        .width(Size::fill())
        .content(Content::flex())
        .children(labels.iter().enumerate().map(|(i, name)| {
            let active = i == selected;
            let on_select = on_select.clone();
            rect()
                .width(Size::flex(1.))
                .cross_align(Alignment::center())
                .a11y_role(AccessibilityRole::Tab)
                .a11y_focusable(true)
                .cursor(CursorIcon::Pointer)
                .on_press(move |_| on_select.call(i))
                .child(
                    label()
                        .padding((10., 4.))
                        .max_lines(1)
                        .font_weight(if active {
                            FontWeight::SEMI_BOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .color(if active { p.accent } else { p.text_muted })
                        .text(name.clone()),
                )
                .child(
                    rect()
                        .width(Size::fill())
                        .height(Size::px(if active { 3. } else { 1. }))
                        .background(if active { p.accent } else { p.border }),
                )
                .into_element()
        }))
}

/// A QR code `size` pixels wide on white, with its quiet zone.
pub fn qr_view(qr: &almanac_app_core::QrView, size: f32) -> Option<Rect> {
    const QUIET: usize = 4;
    let width = qr.size as usize;
    if width == 0 {
        return None;
    }
    let side = width + 2 * QUIET;
    let mut rgba = vec![255u8; side * side * 4];
    for (i, dark) in qr.modules.iter().enumerate() {
        if *dark {
            let (x, y) = (i % width + QUIET, i / width + QUIET);
            let at = (y * side + x) * 4;
            rgba[at..at + 3].copy_from_slice(&[0, 0, 0]);
        }
    }
    let handle = ImageHandle::from_rgba(side as u32, side as u32, rgba.into(), AlphaType::Opaque)?;
    Some(
        rect().background(Color::WHITE).child(
            image(handle)
                .width(Size::px(size))
                .height(Size::px(size))
                .sampling_mode(SamplingMode::Nearest),
        ),
    )
}

/// How many choices a [`Picker`] shows at once, the rest scrolled to.
const PICKER_ROWS: usize = 8;
const PICKER_ROW: f32 = 32.;

/// One of many choices, by their values and what they show: a box that opens to a field that
/// filters them as it's typed in, over a list that only builds the rows in sight.
#[derive(PartialEq)]
pub struct Picker {
    pub choices: std::rc::Rc<Vec<(String, String)>>,
    pub picked: State<String>,
}

impl Component for Picker {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let mut open = use_state(|| false);
        let filter = use_state(String::new);
        let mut picked = self.picked;
        let current = picked.read().clone();
        let shown = (self.choices.iter())
            .find(|(value, _)| *value == current)
            .map(|(_, shown)| shown.clone())
            .unwrap_or_else(|| t!("pick-one"));
        let head = rect()
            .horizontal()
            .width(Size::fill())
            .content(Content::flex())
            .padding((8., 10.))
            .background(p.surface_alt)
            .border(Border::new().fill(p.border).width(1.))
            .corner_radius(p.card_radius)
            .cursor(CursorIcon::Pointer)
            .on_press(move |_| open.toggle())
            .child(
                label()
                    .width(Size::flex(1.))
                    .max_lines(1)
                    .color(p.text)
                    .text(shown),
            )
            .child(
                label()
                    .color(p.text_muted)
                    .text(if open() { "▴" } else { "▾" }),
            );
        if !open() {
            return rect().width(Size::fill()).child(head);
        }
        let typed = filter.read().trim().to_lowercase();
        let matching: Vec<usize> = (self.choices.iter().enumerate())
            .filter(|(_, (value, shown))| {
                typed.is_empty()
                    || shown.to_lowercase().contains(&typed)
                    || value.to_lowercase().contains(&typed)
            })
            .map(|(i, _)| i)
            .collect();
        let count = match matching.len() {
            n if n == self.choices.len() => t!("to-pick-from", count = n),
            n => t!("some-of", count = n, total = self.choices.len()),
        };
        let height = PICKER_ROW * matching.len().clamp(1, PICKER_ROWS) as f32;
        let length = matching.len();
        let data = (self.choices.clone(), std::rc::Rc::new(matching), current);
        let list =
            VirtualScrollView::new_with_data(data, move |item, (choices, matching, current)| {
                let (value, shown) = &choices[matching[item.index]];
                let value = value.clone();
                let mut filter = filter;
                rect()
                    .key(item.index)
                    .width(Size::fill())
                    .height(Size::px(item.size))
                    .main_align(Alignment::center())
                    .padding((0., 10.))
                    .cursor(CursorIcon::Pointer)
                    .background(if value == *current {
                        p.accent_soft
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |_| {
                        picked.set(value.clone());
                        filter.set(String::new());
                        open.set(false);
                    })
                    .child(label().max_lines(1).color(p.text).text(shown.clone()))
                    .into()
            })
            .length(length)
            .item_size(PICKER_ROW)
            .height(Size::px(height));
        rect()
            .width(Size::fill())
            .spacing(6.)
            .child(head)
            .child(Field::new(filter).placeholder(t!("type-to-find")))
            .child(small(count, p.text_muted))
            .child(list)
    }
}
