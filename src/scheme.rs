//! The colour scheme that editors show text in, as the configuration names
//! it, in light and dark styles, and the colours that underline what servers
//! find wrong: as the configuration says, or else as the scheme does.

use std::fmt::Write;

use gtk::gdk;
use lsp_types::DiagnosticSeverity;

use crate::config::{self, Color, Shaded};

/// The scheme, of whatever variant suits the style, unless another is named.
const DEFAULT: &str = "Adwaita";

/// Underline colours where neither the configuration nor the scheme gives
/// one: Adwaita's red, yellow and blue, and a faint grey that shows on light
/// and dark backgrounds alike.
const ERROR: gdk::RGBA = gdk::RGBA::new(0.878, 0.106, 0.141, 1.0);
const WARNING: gdk::RGBA = gdk::RGBA::new(0.898, 0.647, 0.039, 1.0);
const INFORMATION: gdk::RGBA = gdk::RGBA::new(0.208, 0.518, 0.894, 1.0);
const HINT: gdk::RGBA = gdk::RGBA::new(0.55, 0.55, 0.55, 0.9);

/// The scheme for the dark style, or else the light one.
pub fn for_style(dark: bool) -> Option<sourceview::StyleScheme> {
    choose(config::get().scheme.as_ref(), dark)
}

/// The scheme `setting` gives for the dark style, or else the light one. A
/// scheme named once, or none, gives its variant for the style, if it has
/// one; a scheme named for the style is taken as it is.
fn choose(setting: Option<&Shaded<String>>, dark: bool) -> Option<sourceview::StyleScheme> {
    let manager = sourceview::StyleSchemeManager::default();
    let (name, follows) = match setting {
        Some(Shaded::One(name)) => (Some(name), true),
        Some(each) => (each.get(dark), false),
        None => (None, true),
    };
    let found = name.and_then(|name| manager.scheme(name));
    if let Some(scheme) = found.as_ref().filter(|_| !follows) {
        return Some(scheme.clone());
    }
    let scheme = found.or_else(|| manager.scheme(DEFAULT))?;
    let wanted = if dark { "dark" } else { "light" };
    if (scheme.metadata("variant")).is_none_or(|variant| variant == wanted) {
        return Some(scheme);
    }
    let variant = scheme.metadata(if dark {
        "dark-variant"
    } else {
        "light-variant"
    });
    Some(variant.and_then(|id| manager.scheme(&id)).unwrap_or(scheme))
}

/// What is wrong with the schemes the configuration names: those that are
/// not installed, which give way to Craft's own.
pub fn errors() -> Vec<String> {
    let manager = sourceview::StyleSchemeManager::default();
    let names: Vec<&String> = match &config::get().scheme {
        Some(Shaded::One(name)) => vec![name],
        Some(Shaded::Each { light, dark }) => light.iter().chain(dark).collect(),
        None => Vec::new(),
    };
    (names.into_iter())
        .filter(|name| manager.scheme(name).is_none())
        .map(|name| {
            let mut error =
                format!("Could not find the colour scheme “{name}”\nThese are installed:");
            for id in manager.scheme_ids() {
                let _ = write!(error, "\n{id}");
            }
            error
        })
        .collect()
}

/// The colour that underlines a problem, for each severity.
pub struct Underlines {
    error: gdk::RGBA,
    warning: gdk::RGBA,
    information: gdk::RGBA,
    hint: gdk::RGBA,
}

impl Underlines {
    /// The colours for the current style and its scheme.
    pub fn current() -> Self {
        let dark = adw::StyleManager::default().is_dark();
        Self::new(&config::get().underlines, for_style(dark).as_ref(), dark)
    }

    /// The colours `set` gives, for the dark style or else the light one, or
    /// else those of the scheme's errors and warnings, or else Craft's own.
    fn new(set: &config::Underlines, scheme: Option<&sourceview::StyleScheme>, dark: bool) -> Self {
        let pick = |set: &Option<Shaded<Color>>, style: Option<&str>, own| {
            (set.as_ref().and_then(|set| set.get(dark)))
                .map(|&Color(color)| color)
                .or_else(|| {
                    scheme
                        .zip(style)
                        .and_then(|(scheme, style)| color(scheme, style))
                })
                .unwrap_or(own)
        };
        Self {
            error: pick(&set.error, Some("def:error"), ERROR),
            warning: pick(&set.warning, Some("def:warning"), WARNING),
            information: pick(&set.information, None, INFORMATION),
            hint: pick(&set.hint, None, HINT),
        }
    }

    /// Named colours for style sheets: `problem_error`, `problem_warning`,
    /// `problem_information` and `problem_hint`, and `problem_error_text`
    /// for text on the colour of errors.
    fn css(&self) -> String {
        let mut css = String::new();
        let mut define = |name: &str, color: gdk::RGBA| {
            let _ = writeln!(css, "@define-color problem_{name} {};", color.to_str());
        };
        define("error", self.error);
        define("warning", self.warning);
        define("information", self.information);
        define("hint", self.hint);
        define("error_text", text_on(self.error));
        css
    }

    /// The colour that underlines a problem of `severity`.
    pub fn of(&self, severity: DiagnosticSeverity) -> gdk::RGBA {
        match severity {
            DiagnosticSeverity::ERROR => self.error,
            DiagnosticSeverity::WARNING => self.warning,
            DiagnosticSeverity::INFORMATION => self.information,
            _ => self.hint,
        }
    }
}

/// Has `display`'s widgets show problems in the colours that underline them,
/// in light and dark styles, as `style.css` asks with the colours
/// [`Underlines::css`] names.
pub fn provide_colors(display: &gdk::Display) {
    let provider = gtk::CssProvider::new();
    let load = move |provider: &gtk::CssProvider| {
        provider.load_from_string(&Underlines::current().css());
    };
    load(&provider);
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    // For as long as Craft runs.
    adw::StyleManager::default().connect_dark_notify(move |_| load(&provider));
}

/// The colour of text that shows clearly on `background`: nearly black on
/// light colours, and white on dark ones.
fn text_on(background: gdk::RGBA) -> gdk::RGBA {
    // Relative luminance, as WCAG defines it.
    let linear = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(background.red())
        + 0.7152 * linear(background.green())
        + 0.0722 * linear(background.blue());
    // Where black and white contrast with it equally.
    if luminance > 0.179 {
        gdk::RGBA::new(0.0, 0.0, 0.0, 0.8)
    } else {
        gdk::RGBA::WHITE
    }
}

/// The colour that marks text of the style `id` in `scheme`: its underline's
/// colour, or the colour of the text it underlines, or its background, or
/// else its text's.
fn color(scheme: &sourceview::StyleScheme, id: &str) -> Option<gdk::RGBA> {
    let style = scheme.style(id)?;
    let color = if style.is_underline_color_set() {
        style.underline_color()
    } else if style.is_underline_set() && style.is_foreground_set() {
        style.foreground()
    } else if style.is_background_set() {
        style.background()
    } else if style.is_foreground_set() {
        style.foreground()
    } else {
        None
    };
    gdk::RGBA::parse(color?.as_str()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_shows_on_problems_colours() {
        assert_eq!(text_on(ERROR), gdk::RGBA::WHITE);
        assert_eq!(text_on(rgba("#c01c28")), gdk::RGBA::WHITE);
        assert_eq!(text_on(rgba("#f5c211")).red(), 0.0);
        assert_eq!(text_on(rgba("white")).red(), 0.0);
    }
    use crate::ui::with_gtk;

    fn rgba(color: &str) -> gdk::RGBA {
        gdk::RGBA::parse(color).unwrap()
    }

    fn named(id: &str) -> sourceview::StyleScheme {
        sourceview::StyleSchemeManager::default()
            .scheme(id)
            .unwrap()
    }

    fn id(scheme: Option<sourceview::StyleScheme>) -> String {
        scheme.unwrap().id().into()
    }

    #[test]
    fn schemes_follow_the_style_unless_named_for_it() {
        with_gtk(schemes_follow_the_style);
    }

    fn schemes_follow_the_style() {
        assert_eq!(id(choose(None, false)), "Adwaita");
        assert_eq!(id(choose(None, true)), "Adwaita-dark");
        let once = Shaded::One("solarized-light".to_owned());
        assert_eq!(id(choose(Some(&once), false)), "solarized-light");
        assert_eq!(id(choose(Some(&once), true)), "solarized-dark");
        let each = Shaded::Each {
            light: Some("kate".to_owned()),
            dark: Some("classic".to_owned()),
        };
        assert_eq!(id(choose(Some(&each), false)), "kate");
        assert_eq!(id(choose(Some(&each), true)), "classic");
        let dark_only = Shaded::Each {
            light: None,
            dark: Some("oblivion".to_owned()),
        };
        assert_eq!(id(choose(Some(&dark_only), false)), "Adwaita");
        assert_eq!(id(choose(Some(&dark_only), true)), "oblivion");
        let missing = Shaded::One("missing".to_owned());
        assert_eq!(id(choose(Some(&missing), true)), "Adwaita-dark");
    }

    #[test]
    fn underlines_come_from_the_configuration_or_the_scheme() {
        with_gtk(underlines);
    }

    fn underlines() {
        let none = config::Underlines::default();
        // Adwaita's red_4 and yellow_4.
        let adwaita = Underlines::new(&none, Some(&named("Adwaita")), false);
        assert_eq!(adwaita.of(DiagnosticSeverity::ERROR), rgba("#c01c28"));
        assert_eq!(adwaita.of(DiagnosticSeverity::WARNING), rgba("#f5c211"));
        assert_eq!(adwaita.of(DiagnosticSeverity::HINT), HINT);
        // Solarized sets no warnings' style, and the classic scheme marks
        // them with their background.
        let solarized = Underlines::new(&none, Some(&named("solarized-dark")), true);
        assert_eq!(solarized.of(DiagnosticSeverity::ERROR), rgba("#dc322f"));
        assert_eq!(solarized.of(DiagnosticSeverity::WARNING), WARNING);
        let classic = Underlines::new(&none, Some(&named("classic")), false);
        assert_eq!(classic.of(DiagnosticSeverity::WARNING), rgba("yellow"));
        let set: config::Underlines =
            serde_json::from_str(r#"{ "error": { "dark": "lime" }, "information": "purple" }"#)
                .unwrap();
        let light = Underlines::new(&set, Some(&named("Adwaita")), false);
        assert_eq!(light.of(DiagnosticSeverity::ERROR), rgba("#c01c28"));
        assert_eq!(light.of(DiagnosticSeverity::INFORMATION), rgba("purple"));
        let dark = Underlines::new(&set, Some(&named("Adwaita-dark")), true);
        assert_eq!(dark.of(DiagnosticSeverity::ERROR), rgba("lime"));
        assert_eq!(
            Underlines::new(&none, None, true).of(DiagnosticSeverity::ERROR),
            ERROR
        );
    }
}
