//! The colour scheme that editors show text in, as the configuration names
//! it, in light and dark styles, with the configuration's syntax styles over
//! it; the colours that underline what servers find wrong: as the
//! configuration says, or else as the scheme does; and Craft's own colours
//! for style sheets, as the configuration says, or else as Craft makes them
//! from Adwaita's.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use gtk::{gdk, glib};
use lsp_types::DiagnosticSeverity;

use crate::config::{self, Color, Shaded, TextStyle};

/// Underline colours where neither the configuration nor the scheme gives
/// one: Adwaita's red, yellow and blue, and a faint grey that shows on light
/// and dark backgrounds alike.
const ERROR: gdk::RGBA = gdk::RGBA::new(0.878, 0.106, 0.141, 1.0);
const WARNING: gdk::RGBA = gdk::RGBA::new(0.898, 0.647, 0.039, 1.0);
const INFORMATION: gdk::RGBA = gdk::RGBA::new(0.208, 0.518, 0.894, 1.0);
const HINT: gdk::RGBA = gdk::RGBA::new(0.55, 0.55, 0.55, 0.9);

/// The scheme for the dark style, or else the light one: the one the
/// configuration names, restyled as its syntax says, if it says anything.
pub fn for_style(dark: bool) -> Option<sourceview::StyleScheme> {
    RESTYLED.with(|restyled| {
        let restyled = restyled.get_or_init(restyle);
        let own = if dark {
            &restyled.dark
        } else {
            &restyled.light
        };
        own.clone()
            .or_else(|| choose(&config::get().theme.scheme, dark))
    })
}

/// The schemes the configuration's syntax styles restyle, for light and
/// dark, and why they could not be made, if so.
#[derive(Default)]
struct Restyled {
    light: Option<sourceview::StyleScheme>,
    dark: Option<sourceview::StyleScheme>,
    errors: Vec<String>,
}

thread_local! {
    static RESTYLED: OnceCell<Restyled> = const { OnceCell::new() };
}

/// The schemes the configuration names, for light and dark, each with its
/// syntax styles over it, written as schemes of their own in Craft's runtime
/// folder, if it gives any.
fn restyle() -> Restyled {
    let theme = &config::get().theme;
    let mut restyled = Restyled::default();
    if theme.syntax.is_empty() {
        return restyled;
    }
    let dir = glib::user_runtime_dir().join("craft").join("styles");
    let mut written = Vec::new();
    for dark in [false, true] {
        let Some(parent) = choose(&theme.scheme, dark) else {
            continue;
        };
        let id = OWN_IDS[usize::from(dark)];
        let xml = scheme_xml(id, &parent, &theme.syntax, dark);
        match write(&dir, id, &xml) {
            Ok(()) => written.push((dark, id)),
            Err(err) => restyled.errors.push(format!(
                "Could not use theme.syntax\nCould not write {}\n{err}",
                dir.display()
            )),
        }
    }
    restyled.errors.dedup();
    let manager = sourceview::StyleSchemeManager::default();
    if let Some(dir) = dir.to_str().filter(|_| !written.is_empty()) {
        if !manager.search_path().iter().any(|path| path == dir) {
            manager.prepend_search_path(dir);
        }
        manager.force_rescan();
    }
    for (dark, id) in written {
        let scheme = manager.scheme(id);
        if scheme.is_none() {
            restyled.errors.push(
                "Could not use theme.syntax\nGtkSourceView could not read the scheme made of it"
                    .to_owned(),
            );
        }
        *if dark {
            &mut restyled.dark
        } else {
            &mut restyled.light
        } = scheme;
    }
    restyled
}

/// The identifiers of the schemes Craft makes, for light and dark.
const OWN_IDS: [&str; 2] = ["craft-light", "craft-dark"];

/// Writes `xml` as the scheme `id` in `dir`, made if need be.
fn write(dir: &Path, id: &str, xml: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(format!("{id}.xml")), xml)
}

/// The styles of `GtkSourceView` schemes that are the editor's own, rather
/// than kinds of text in a language.
const EDITOR_STYLES: [&str; 16] = [
    "background-pattern",
    "bracket-match",
    "bracket-mismatch",
    "current-line",
    "current-line-number",
    "cursor",
    "draw-spaces",
    "line-numbers",
    "map-overlay",
    "right-margin",
    "search-match",
    "secondary-cursor",
    "selection",
    "selection-unfocused",
    "snippet-focus",
    "text",
];

/// The name of the scheme's style that the configuration calls `name`:
/// `def:` and the name, for those every language has, such as `keyword`.
fn style_name(name: &str) -> String {
    if name.contains(':') || EDITOR_STYLES.contains(&name) {
        name.to_owned()
    } else {
        format!("def:{name}")
    }
}

/// A scheme, as `GtkSourceView` reads it, identified as `id`, that is
/// `parent` with `syntax`'s styles over its own, for the dark style or the
/// light: each with what it leaves out as `parent` has it.
fn scheme_xml(
    id: &str,
    parent: &sourceview::StyleScheme,
    syntax: &BTreeMap<String, TextStyle>,
    dark: bool,
) -> String {
    let escape = |text: &str| glib::markup_escape_text(text).to_string();
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <style-scheme id=\"{}\" name=\"{}\" version=\"1.0\" parent-scheme=\"{}\">\n",
        escape(id),
        escape(&format!("{} (Craft)", parent.name())),
        escape(&parent.id()),
    );
    for (name, style) in syntax {
        let name = style_name(name);
        let mut attributes = parent
            .style(&name)
            .map(|style| inherited(&style))
            .unwrap_or_default();
        let mut set = |attribute: &'static str, value: String| {
            attributes.retain(|(own, _)| *own != attribute);
            attributes.push((attribute, value));
        };
        let hex = |color: Option<&Shaded<Color>>| config::color(color, dark).map(hex);
        if let Some(color) = hex(style.color.as_ref()) {
            set("foreground", color);
        }
        if let Some(color) = hex(style.background.as_ref()) {
            set("background", color);
        }
        let flags = [
            ("bold", style.bold),
            ("italic", style.italic),
            ("strikethrough", style.strikethrough),
        ];
        for (attribute, flag) in flags {
            if let Some(flag) = flag {
                set(attribute, flag.to_string());
            }
        }
        if let Some(underline) = style.underline {
            set(
                "underline",
                if underline { "single" } else { "none" }.to_owned(),
            );
        }
        if attributes.is_empty() {
            continue;
        }
        let _ = write!(xml, "  <style name=\"{}\"", escape(&name));
        for (attribute, value) in attributes {
            let _ = write!(xml, " {attribute}=\"{}\"", escape(&value));
        }
        xml.push_str("/>\n");
    }
    xml.push_str("</style-scheme>\n");
    xml
}

/// What `style` sets, as attributes of a scheme's style.
fn inherited(style: &sourceview::Style) -> Vec<(&'static str, String)> {
    let mut attributes = Vec::new();
    let colors = [
        ("foreground", style.is_foreground_set(), style.foreground()),
        ("background", style.is_background_set(), style.background()),
        (
            "line-background",
            style.is_line_background_set(),
            style.line_background(),
        ),
        (
            "underline-color",
            style.is_underline_color_set(),
            style.underline_color(),
        ),
        ("scale", style.is_scale_set(), style.scale()),
    ];
    for (attribute, set, value) in colors {
        if let Some(value) = value.filter(|_| set) {
            attributes.push((attribute, value.to_string()));
        }
    }
    let flags = [
        ("bold", style.is_bold_set(), style.is_bold()),
        ("italic", style.is_italic_set(), style.is_italic()),
        (
            "strikethrough",
            style.is_strikethrough_set(),
            style.is_strikethrough(),
        ),
    ];
    for (attribute, set, value) in flags {
        if set {
            attributes.push((attribute, value.to_string()));
        }
    }
    if style.is_underline_set() {
        let underline = match style.pango_underline() {
            gtk::pango::Underline::Single | gtk::pango::Underline::SingleLine => "single",
            gtk::pango::Underline::Double | gtk::pango::Underline::DoubleLine => "double",
            gtk::pango::Underline::Low => "low",
            gtk::pango::Underline::Error | gtk::pango::Underline::ErrorLine => "error",
            _ => "none",
        };
        attributes.push(("underline", underline.to_owned()));
    }
    attributes
}

/// `color` as `GtkSourceView` reads it: `#rrggbb`, and its opacity after,
/// if any.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "each channel is from 0 to 255"
)]
fn hex(color: gdk::RGBA) -> String {
    let byte = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut hex = format!(
        "#{:02x}{:02x}{:02x}",
        byte(color.red()),
        byte(color.green()),
        byte(color.blue())
    );
    if color.alpha() < 1.0 {
        let _ = write!(hex, "{:02x}", byte(color.alpha()));
    }
    hex
}

/// The scheme `setting` gives for the dark style, or else the light one,
/// the default's if it gives none that is installed. A scheme named once
/// gives its variant for the style, if it has one; a scheme named for the
/// style is taken as it is.
fn choose(setting: &Shaded<String>, dark: bool) -> Option<sourceview::StyleScheme> {
    let manager = sourceview::StyleSchemeManager::default();
    let (name, follows) = match setting {
        Shaded::One(name) => (Some(name), true),
        each @ Shaded::Each { .. } => (each.get(dark), false),
    };
    let found = name.and_then(|name| manager.scheme(name));
    if let Some(scheme) = found.as_ref().filter(|_| !follows) {
        return Some(scheme.clone());
    }
    let fallback =
        || (config::defaults().theme.scheme.get(dark)).and_then(|name| manager.scheme(name));
    let scheme = found.or_else(fallback)?;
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
    let names: Vec<&String> = match &config::get().theme.scheme {
        Shaded::One(name) => vec![name],
        Shaded::Each { light, dark } => light.iter().chain(dark).collect(),
    };
    (names.into_iter())
        .filter(|name| manager.scheme(name).is_none())
        .map(|name| {
            let mut error =
                format!("Could not find the colour scheme “{name}”\nThese are installed:");
            let ids = manager.scheme_ids();
            for id in ids.iter().filter(|id| !OWN_IDS.contains(&id.as_str())) {
                let _ = write!(error, "\n{id}");
            }
            error
        })
        .chain(RESTYLED.with(|restyled| restyled.get_or_init(restyle).errors.clone()))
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
        Self::new(
            &config::get().theme.colors.underlines,
            for_style(dark).as_ref(),
            dark,
        )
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
    /// `problem_information` and `problem_hint`.
    fn css(&self) -> String {
        let mut css = String::new();
        for (name, color) in [
            ("error", self.error),
            ("warning", self.warning),
            ("information", self.information),
            ("hint", self.hint),
        ] {
            let _ = writeln!(css, "@define-color problem_{name} {};", color.to_str());
        }
        css
    }

    /// Named colours for style sheets, for the counts over the sidebar's
    /// buttons, in the `dark` style or the light: `badge_` and each kind's
    /// name, `error`, `warning`, `information`, `hint` and `changes`, and
    /// that and `_text` for their text. Each is as `set` gives it, or else
    /// the colour that underlines problems of its kind, or the accent
    /// colour for changes, with text that shows clearly on it.
    fn badges_css(&self, set: &config::Badges, dark: bool) -> String {
        let mut css = String::new();
        let mut define = |name: &str, color: &str| {
            let _ = writeln!(css, "@define-color badge_{name} {color};");
        };
        let problems = [
            ("error", &set.error, &set.error_text, self.error),
            ("warning", &set.warning, &set.warning_text, self.warning),
            (
                "information",
                &set.information,
                &set.information_text,
                self.information,
            ),
            ("hint", &set.hint, &set.hint_text, self.hint),
        ];
        for (name, color, text, own) in problems {
            let color = config::color(color.as_ref(), dark).unwrap_or(own);
            let text = config::color(text.as_ref(), dark).unwrap_or_else(|| text_on(color));
            define(name, &color.to_str());
            define(&format!("{name}_text"), &text.to_str());
        }
        let changes = config::color(set.changes.as_ref(), dark);
        let text = config::color(set.changes_text.as_ref(), dark).or(changes.map(text_on));
        let changes = changes.map(|color| color.to_str());
        let text = text.map(|color| color.to_str());
        define("changes", changes.as_deref().unwrap_or("@accent_bg_color"));
        define(
            "changes_text",
            text.as_deref().unwrap_or("@accent_fg_color"),
        );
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

/// Where the configuration sets one of Craft's own colours.
type Setting = fn(&config::Colors) -> Option<&Shaded<Color>>;

/// Craft's own colours that `style.css` names, as `craft_` and the setting's
/// name, each with what Craft makes it of where the configuration does not
/// set it.
const OWN: [(&str, Setting, &str); 5] = [
    (
        "hover",
        |set| set.hover.as_ref(),
        "alpha(@popover_fg_color, 0.25)",
    ),
    (
        "search_selection",
        |set| set.search_selection.as_ref(),
        "alpha(@accent_bg_color, 0.3)",
    ),
    (
        "cursor_position",
        |set| set.cursor_position.as_ref(),
        "alpha(@view_fg_color, 0.55)",
    ),
    (
        "cursor_position_background",
        |set| set.cursor_position_background.as_ref(),
        "alpha(@view_bg_color, 0.8)",
    ),
    (
        "changed_stripes",
        |set| set.changed_stripes.as_ref(),
        "alpha(black, 0.12)",
    ),
];

/// Named colours for style sheets, for the `dark` style or the light: each
/// of [`OWN`], as `set` gives it, or else as Craft makes it.
fn own_css(set: &config::Colors, dark: bool) -> String {
    let mut css = String::new();
    for (name, setting, own) in OWN {
        let color = config::color(setting(set), dark).map(|color| color.to_str());
        let color = color.as_deref().unwrap_or(own);
        let _ = writeln!(css, "@define-color craft_{name} {color};");
    }
    css
}

/// Has `display`'s widgets show problems in the colours that underline them,
/// and Craft's own colours as the configuration sets them, in light and dark
/// styles, as `style.css` asks with the colours [`Underlines::css`],
/// [`Underlines::badges_css`] and [`own_css`] name.
pub fn provide_colors(display: &gdk::Display) {
    let provider = gtk::CssProvider::new();
    let load = move |provider: &gtk::CssProvider| {
        let set = &config::get().theme.colors;
        let dark = adw::StyleManager::default().is_dark();
        let underlines = Underlines::current();
        let css =
            underlines.css() + &underlines.badges_css(&set.badges, dark) + &own_css(set, dark);
        provider.load_from_string(&css);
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
    fn own_colours_are_set_or_craft_s() {
        let set: config::Colors =
            serde_json::from_str(r#"{ "hover": { "dark": "red" } }"#).unwrap();
        let light = own_css(&set, false);
        assert!(light.contains("@define-color craft_hover alpha(@popover_fg_color, 0.25);"));
        let dark = own_css(&set, true);
        assert!(dark.contains("@define-color craft_hover rgb(255,0,0);"));
        assert!(dark.contains("@define-color craft_changed_stripes alpha(black, 0.12);"));
        // Each, set, is in the style sheet, and each there is set.
        let style = include_str!("style.css");
        for (name, _, _) in OWN {
            assert!(style.contains(&format!("@craft_{name}")), "{name}");
        }
        for used in style.split("@craft_").skip(1) {
            let name = used
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next();
            assert!(OWN.iter().any(|&(own, _, _)| Some(own) == name), "{name:?}");
        }
    }

    #[test]
    fn style_sheet_parses_with_own_colours() {
        with_gtk(style_sheet_parses);
    }

    fn style_sheet_parses() {
        let set: config::Colors =
            serde_json::from_str(r#"{ "hover": { "dark": "red" } }"#).unwrap();
        for dark in [false, true] {
            let provider = gtk::CssProvider::new();
            let errors = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            provider.connect_parsing_error({
                let errors = errors.clone();
                move |_, _, error| errors.borrow_mut().push(error.to_string())
            });
            let css = own_css(&set, dark) + include_str!("style.css");
            provider.load_from_string(&css);
            assert_eq!(*errors.borrow(), Vec::<String>::new());
        }
    }

    #[test]
    fn badges_are_set_or_underlines_colours() {
        let underlines = Underlines::new(&config::Underlines::default(), None, false);
        let none = underlines.badges_css(&config::Badges::default(), false);
        let error = ERROR.to_str();
        assert!(none.contains(&format!("@define-color badge_error {error};")));
        assert!(none.contains("@define-color badge_error_text rgb(255,255,255);"));
        assert!(none.contains("@define-color badge_changes @accent_bg_color;"));
        assert!(none.contains("@define-color badge_changes_text @accent_fg_color;"));
        let set: config::Badges = serde_json::from_str(
            r#"{ "warning": "white", "hint_text": { "dark": "red" }, "changes": "black" }"#,
        )
        .unwrap();
        let dark = underlines.badges_css(&set, true);
        assert!(dark.contains("@define-color badge_warning rgb(255,255,255);"));
        assert!(dark.contains("@define-color badge_warning_text rgba(0,0,0,0.8);"));
        assert!(dark.contains("@define-color badge_hint_text rgb(255,0,0);"));
        assert!(dark.contains("@define-color badge_changes rgb(0,0,0);"));
        assert!(dark.contains("@define-color badge_changes_text rgb(255,255,255);"));
        // Each named is in the style sheet.
        let style = include_str!("style.css");
        for line in none.lines() {
            let name = line.split(' ').nth(1).unwrap();
            assert!(style.contains(&format!("@{name};")), "{name}");
        }
    }

    #[test]
    #[allow(clippy::float_cmp, reason = "dark text is exactly black")]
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
        let scheme = &config::defaults().theme.scheme;
        assert_eq!(id(choose(scheme, false)), "Adwaita");
        assert_eq!(id(choose(scheme, true)), "Adwaita-dark");
        let once = Shaded::One("solarized-light".to_owned());
        assert_eq!(id(choose(&once, false)), "solarized-light");
        assert_eq!(id(choose(&once, true)), "solarized-dark");
        let each = Shaded::Each {
            light: Some("kate".to_owned()),
            dark: Some("classic".to_owned()),
        };
        assert_eq!(id(choose(&each, false)), "kate");
        assert_eq!(id(choose(&each, true)), "classic");
        let dark_only = Shaded::Each {
            light: None,
            dark: Some("oblivion".to_owned()),
        };
        assert_eq!(id(choose(&dark_only, false)), "Adwaita");
        assert_eq!(id(choose(&dark_only, true)), "oblivion");
        let missing = Shaded::One("missing".to_owned());
        assert_eq!(id(choose(&missing, true)), "Adwaita-dark");
    }

    #[test]
    fn syntax_styles_go_over_the_scheme() {
        with_gtk(syntax_styles);
    }

    fn syntax_styles() {
        let syntax: BTreeMap<String, TextStyle> = serde_json::from_value(serde_json::json!({
            "keyword": { "color": { "light": "#a51d2d", "dark": "rgba(255, 0, 0, 0.5)" } },
            "comment": { "bold": true },
            "string": { "color": { "dark": "orange" } },
            "text": { "background": "#123456" },
            "rust:attribute": { "underline": true, "italic": false },
        }))
        .unwrap();
        assert_eq!(style_name("keyword"), "def:keyword");
        assert_eq!(style_name("text"), "text");
        assert_eq!(style_name("rust:attribute"), "rust:attribute");
        let dir = std::env::temp_dir().join(format!("craft-styles-{}", std::process::id()));
        let manager = sourceview::StyleSchemeManager::new();
        manager.prepend_search_path(dir.to_str().unwrap());
        for (dark, parent) in [(false, "Adwaita"), (true, "Adwaita-dark")] {
            let parent = manager.scheme(parent).unwrap();
            let id = OWN_IDS[usize::from(dark)];
            write(&dir, id, &scheme_xml(id, &parent, &syntax, dark)).unwrap();
            manager.force_rescan();
            let scheme = manager.scheme(id).unwrap();
            let style = |name: &str| scheme.style(name).unwrap();
            let own = |name: &str| parent.style(name).unwrap();
            let keyword = style("def:keyword");
            let expected = if dark { "#ff000080" } else { "#a51d2d" };
            assert_eq!(keyword.foreground().unwrap(), expected);
            // What a style leaves out is the scheme's, if it has the style, as
            // newer versions of Adwaita's leave keywords to their languages'.
            let bold = parent.style("def:keyword").is_some_and(|own| own.is_bold());
            assert_eq!(keyword.is_bold(), bold);
            let comment = style("def:comment");
            assert!(comment.is_bold() && comment.is_bold_set());
            assert_eq!(comment.foreground(), own("def:comment").foreground());
            assert_eq!(comment.is_italic(), own("def:comment").is_italic());
            let string = style("def:string").foreground();
            if dark {
                assert_eq!(string.unwrap(), "#ffa500");
            } else {
                assert_eq!(string, own("def:string").foreground());
            }
            assert_eq!(style("text").background().unwrap(), "#123456");
            assert_eq!(style("text").foreground(), own("text").foreground());
            let attribute = style("rust:attribute");
            assert!(attribute.is_underline_set() && attribute.is_italic_set());
            assert!(!attribute.is_italic());
            // Styles not given are the scheme's.
            assert_eq!(style("def:type").foreground(), own("def:type").foreground());
            // Newer versions of Adwaita's leave the selection to GTK's theme.
            let background = |scheme: &sourceview::StyleScheme| {
                scheme
                    .style("selection")
                    .and_then(|style| style.background())
            };
            assert_eq!(background(&scheme), background(&parent));
        }
        std::fs::remove_dir_all(dir).unwrap();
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
