//! Colours: a light and a dark palette, like the system's, around one accent.

use freya::prelude::*;

pub const ACCENT_LIGHT: Color = Color::from_rgb(46, 125, 50);
pub const ACCENT_DARK: Color = Color::from_rgb(129, 199, 132);

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color,
    pub surface: Color,
    /// set off from `surface`, for nested boxes
    pub surface_alt: Color,
    pub border: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub accent_soft: Color,
    pub on_accent_soft: Color,
    pub error: Color,
    pub on_error: Color,
    pub error_soft: Color,
    pub on_error_soft: Color,
    pub success: Color,
    pub on_success: Color,
    pub success_soft: Color,
    pub on_success_soft: Color,
    pub warn_soft: Color,
    pub on_warn_soft: Color,
    pub hover: Color,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        let c = |light: u32, darkv: u32| Color::new(if dark { darkv } else { light });
        let bg = c(0xFFF7F8F5, 0xFF121412);
        let accent = if dark { ACCENT_DARK } else { ACCENT_LIGHT };
        let error = c(0xFFBA1A1A, 0xFFFFB4AB);
        let success = c(0xFF00696E, 0xFF4DD8E0);
        let warn = c(0xFF9A6700, 0xFFFFC857);
        let soft = |color| mix(color, bg, if dark { 0.72 } else { 0.84 });
        let (accent_soft, error_soft, success_soft, warn_soft) =
            (soft(accent), soft(error), soft(success), soft(warn));
        Self {
            dark,
            bg,
            surface: c(0xFFFFFFFF, 0xFF1C1F1C),
            surface_alt: c(0xFFEDEFEA, 0xFF262A26),
            border: c(0xFFD3D7CF, 0xFF3A3F3A),
            text: c(0xFF1A1C19, 0xFFE2E3DE),
            text_muted: c(0xFF5A5F58, 0xFFA6ABA3),
            accent,
            on_accent: readable_on(accent),
            accent_soft,
            on_accent_soft: readable_on(accent_soft),
            error,
            on_error: readable_on(error),
            error_soft,
            on_error_soft: readable_on(error_soft),
            success,
            on_success: readable_on(success),
            success_soft,
            on_success_soft: readable_on(success_soft),
            warn_soft,
            on_warn_soft: readable_on(warn_soft),
            hover: c(0x14000000, 0x14FFFFFF),
        }
    }

    /// The same colours as a Freya theme, for the built-in components (inputs, checkboxes,
    /// selects, scroll bars).
    pub fn freya_theme(&self) -> Theme {
        let mut theme = if self.dark {
            dark_theme()
        } else {
            light_theme()
        };
        theme.name = if self.dark { "dark" } else { "light" };
        let base = if self.dark { DARK_COLORS } else { LIGHT_COLORS };
        theme.colors = ColorsSheet {
            primary: self.accent,
            secondary: self.accent_soft,
            tertiary: mix(self.accent, self.bg, 0.2),
            error: self.error,
            success: self.success,
            background: self.bg,
            surface_primary: self.border,
            surface_secondary: self.surface_alt,
            surface_tertiary: self.surface,
            border: self.border,
            border_focus: self.accent,
            text_primary: self.text,
            text_secondary: self.text_muted,
            text_placeholder: self.text_muted,
            text_inverse: self.on_accent,
            text_highlight: self.accent,
            ..base
        };
        theme
    }

    /// Background and text colours for one of the protocol's semantic variants.
    pub fn tone(&self, variant: &str) -> (Color, Color) {
        match variant {
            "success" => (self.success_soft, self.on_success_soft),
            "warning" => (self.warn_soft, self.on_warn_soft),
            "failure" => (self.error_soft, self.on_error_soft),
            "neutral" => (self.surface_alt, self.text),
            _ => (self.accent_soft, self.on_accent_soft),
        }
    }
}

/// The palette in use, provided by [`use_init_palette`].
pub fn use_palette() -> Palette {
    *use_consume::<State<Palette>>().read()
}

/// Provides the palette (light or dark, like the system) and the matching Freya theme to the
/// whole app. Call once, at the root.
pub fn use_init_palette() -> Palette {
    let window = Platform::get().current_window();
    let dark = *window.preferred_theme.read() == PreferredTheme::Dark;
    let palette = Palette::new(dark);
    let mut state = use_provide_context(|| State::create(palette));
    state.set_if_modified(palette);
    let mut theme = use_init_theme(|| palette.freya_theme());
    use_side_effect(move || {
        let p = *state.read();
        if theme.peek().name != p.freya_theme().name {
            theme.set(p.freya_theme());
        }
    });
    palette
}

/// Black or white, whichever reads better on `background`.
pub fn readable_on(background: Color) -> Color {
    let lum = |v: u8| {
        let c = v as f32 / 255.;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let l =
        0.2126 * lum(background.r()) + 0.7152 * lum(background.g()) + 0.0722 * lum(background.b());
    if l > 0.4 {
        Color::from_rgb(20, 22, 20)
    } else {
        Color::WHITE
    }
}

/// `a` moved towards `b` by `t` (0 is `a`, 1 is `b`).
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}
