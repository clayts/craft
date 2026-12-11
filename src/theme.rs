//! How the tokens that language servers pick out look, in light and dark:
//! as the configuration's theme's tokens say, or else Craft's own, and over
//! that, as the configuration's tokens for the token's language say.
//!
//! Tokens map selectors, such as `variable.mutable` or `*.deprecated`, to
//! styles. Each part of a token's look comes from the most specific rule that
//! sets it, and of those equally specific, the last. A language's tokens set
//! what they set over what the theme's do.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gdk, pango};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::config::{self, TextStyle};

/// The themes in use, and why any of the configuration's could not be.
static CURRENT: LazyLock<(Themes, Vec<String>)> = LazyLock::new(|| {
    let config = config::get();
    let mut errors = Vec::new();
    let general = Theme::read(&config.theme.tokens).unwrap_or_else(|err| {
        errors.push(format!("Could not use theme.tokens\n{err}"));
        default()
    });
    let mut languages = BTreeMap::new();
    let tokens = (config.languages.iter())
        .filter_map(|(language, settings)| Some((language, settings.tokens.as_ref()?)));
    for (language, tokens) in tokens {
        match Theme::read(tokens) {
            Ok(theme) => {
                languages.insert(language.clone(), theme);
            }
            Err(err) => errors.push(format!("Could not use languages.{language}.tokens\n{err}")),
        }
    }
    (Themes { general, languages }, errors)
});

/// How a token of type `kind` with `modifiers` looks in the current style, in
/// a file in `languages`, by identifiers that the configuration may give
/// themes for, each over those before.
pub fn look(languages: &[&str], kind: &str, modifiers: &[&str]) -> Look {
    let dark = adw::StyleManager::default().is_dark();
    CURRENT.0.look(languages, kind, modifiers, dark)
}

/// Why the configuration's themes are not in use, where they could not be.
pub fn errors() -> &'static [String] {
    &CURRENT.1
}

/// The general theme, and the themes for languages, by their identifiers.
#[derive(Debug)]
struct Themes {
    general: Theme,
    languages: BTreeMap<String, Theme>,
}

impl Themes {
    /// How a token of type `kind` with `modifiers` looks, in dark or light,
    /// in a file in `languages`.
    fn look(&self, languages: &[&str], kind: &str, modifiers: &[&str], dark: bool) -> Look {
        let mut themes = vec![&self.general];
        for language in languages {
            if let Some(theme) = self.languages.get(*language)
                && !themes.iter().any(|&own| std::ptr::eq(own, theme))
            {
                themes.push(theme);
            }
        }
        (themes.into_iter()).fold(Look::default(), |look, theme| {
            theme.restyle(look, kind, modifiers, dark)
        })
    }
}

fn default() -> Theme {
    Theme::read(&config::defaults().theme.tokens).expect("Craft's own theme is valid")
}

/// A theme's rules, in the order written.
#[derive(Debug)]
struct Theme {
    rules: Vec<Rule>,
}

#[derive(Debug)]
struct Rule {
    /// The token type, or `None` for any.
    kind: Option<String>,
    modifiers: Vec<String>,
    style: TextStyle,
}

/// How a kind of token looks, in light or dark, as far as the theme says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    color: Option<gdk::RGBA>,
    background: Option<gdk::RGBA>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strikethrough: Option<bool>,
}

impl Theme {
    /// The theme `rules` give, or else what is wrong with it, and where.
    fn read(rules: &toml::Table) -> Result<Self, String> {
        crate::config::deserialize(toml::Value::Table(rules.clone()))
    }

    #[cfg(test)]
    fn parse(toml: &str) -> Result<Self, String> {
        Self::read(&toml::from_str(toml).expect("TOML"))
    }

    /// How a token of type `kind` with `modifiers` looks, in dark or light.
    #[cfg(test)]
    fn look(&self, kind: &str, modifiers: &[&str], dark: bool) -> Look {
        self.restyle(Look::default(), kind, modifiers, dark)
    }

    /// `look`, with what the theme sets for a token of type `kind` with
    /// `modifiers`, in dark or light, set over it.
    fn restyle(&self, look: Look, kind: &str, modifiers: &[&str], dark: bool) -> Look {
        let mut rules: Vec<&Rule> = (self.rules.iter())
            .filter(|rule| rule.matches(kind, modifiers))
            .collect();
        // Stable, so that later rules override equally specific earlier ones.
        rules.sort_by_key(|rule| rule.specificity());
        (rules.into_iter()).fold(look, |look, rule| look.with(&rule.style, dark))
    }
}

impl Rule {
    fn new(selector: &str, style: TextStyle) -> Result<Self, String> {
        let mut parts = selector.split('.');
        let kind = parts.next().unwrap_or_default();
        let modifiers: Vec<String> = parts.map(str::to_owned).collect();
        if kind.is_empty() || modifiers.iter().any(String::is_empty) {
            return Err(format!("“{selector}” is not a selector"));
        }
        Ok(Self {
            kind: (kind != "*").then(|| kind.to_owned()),
            modifiers,
            style,
        })
    }

    fn matches(&self, kind: &str, modifiers: &[&str]) -> bool {
        self.kind.as_ref().is_none_or(|own| own == kind)
            && (self.modifiers.iter()).all(|modifier| modifiers.contains(&modifier.as_str()))
    }

    /// How many of a token's type and modifiers the rule names.
    fn specificity(&self) -> usize {
        usize::from(self.kind.is_some()) + self.modifiers.len()
    }
}

impl Look {
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }

    /// A tag that gives text this look.
    pub fn tag(&self) -> gtk::TextTag {
        let tag = gtk::TextTag::new(None);
        if let Some(color) = &self.color {
            tag.set_foreground_rgba(Some(color));
        }
        if let Some(background) = &self.background {
            tag.set_background_rgba(Some(background));
        }
        if let Some(bold) = self.bold {
            let weight = if bold {
                pango::Weight::Bold
            } else {
                pango::Weight::Normal
            };
            tag.set_weight(weight.into_glib());
        }
        if let Some(italic) = self.italic {
            tag.set_style(if italic {
                pango::Style::Italic
            } else {
                pango::Style::Normal
            });
        }
        if let Some(underline) = self.underline {
            tag.set_underline(if underline {
                pango::Underline::Single
            } else {
                pango::Underline::None
            });
        }
        if let Some(strikethrough) = self.strikethrough {
            tag.set_strikethrough(strikethrough);
        }
        tag
    }

    /// This look, overridden by what `style` sets in dark or light.
    fn with(self, style: &TextStyle, dark: bool) -> Self {
        Self {
            color: config::color(style.color.as_ref(), dark).or(self.color),
            background: config::color(style.background.as_ref(), dark).or(self.background),
            bold: style.bold.or(self.bold),
            italic: style.italic.or(self.italic),
            underline: style.underline.or(self.underline),
            strikethrough: style.strikethrough.or(self.strikethrough),
        }
    }
}

impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(Rules)
    }
}

/// Reads a theme's rules in the order written, which settles ties.
struct Rules;

impl<'de> Visitor<'de> for Rules {
    type Value = Theme;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("selectors and their styles")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Theme, A::Error> {
        let mut rules = Vec::new();
        while let Some((selectors, style)) = map.next_entry::<String, TextStyle>()? {
            for selector in selectors.split(',') {
                let rule = Rule::new(selector.trim(), style.clone()).map_err(de::Error::custom)?;
                rules.push(rule);
            }
        }
        Ok(Theme { rules })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(color: &str) -> Option<gdk::RGBA> {
        gdk::RGBA::parse(color).ok()
    }

    #[test]
    fn crafts_own_theme_is_valid() {
        let theme = default();
        let look = theme.look("struct", &["declaration"], true);
        assert_eq!(look.color, rgba("#5bc8af"));
        assert_eq!(look.bold, Some(true));
        assert!(theme.look("keyword", &[], false).is_plain());
    }

    #[test]
    fn specific_rules_win_and_later_ones_break_ties() {
        let theme = Theme::parse(
            r#"
                "*.mutable" = { underline = true, color = { light = "red" } }
                variable = { color = { light = "blue", dark = "navy" } }
                "variable.mutable, *.public" = { color = { light = "green" } }
                "*.unsafe" = { color = "purple", bold = true, background = { dark = "black" } }
            "#,
        )
        .unwrap();
        let variable = theme.look("variable", &[], false);
        assert_eq!((variable.color, variable.underline), (rgba("blue"), None));
        assert_eq!(theme.look("variable", &[], true).color, rgba("navy"));
        let mutable = theme.look("variable", &["mutable"], false);
        assert_eq!(
            (mutable.color, mutable.underline),
            (rgba("green"), Some(true))
        );
        // Of equally specific rules, the last wins.
        let both = theme.look("variable", &["public", "unsafe"], false);
        assert_eq!((both.color, both.bold), (rgba("purple"), Some(true)));
        assert_eq!(both.background, None);
        let dark = theme.look("variable", &["unsafe"], true);
        assert_eq!(
            (dark.color, dark.background),
            (rgba("purple"), rgba("black"))
        );
        assert_eq!(theme.look("function", &["mutable"], true).color, None);
    }

    #[test]
    fn language_themes_set_what_they_set_over_the_general_one() {
        let parse = |toml| Theme::parse(toml).unwrap();
        let themes = Themes {
            general: parse(
                r#"
                    function = { color = "blue", bold = true }
                    "function.declaration" = { color = "navy", italic = true }
                "#,
            ),
            languages: BTreeMap::from([
                (
                    "rust".to_owned(),
                    parse(r#"function = { color = "orange" }"#),
                ),
                ("c".to_owned(), parse(r#"function = { color = "green" }"#)),
                ("chdr".to_owned(), parse(r#""*" = { italic = false }"#)),
            ]),
        };
        let look = |languages: &[&str], modifiers: &[&str]| {
            themes.look(languages, "function", modifiers, false)
        };
        let general = look(&["go", "go"], &["declaration"]);
        assert_eq!(general.color, rgba("navy"));
        // A language's least specific rule overrides the general theme's
        // most specific one, but only in what it sets.
        let rust = look(&["rust", "rust"], &["declaration"]);
        assert_eq!(
            (rust.color, rust.bold, rust.italic),
            (rgba("orange"), Some(true), Some(true))
        );
        // A header is C, as servers call it, and a C header, as
        // GtkSourceView does, each over the last.
        let header = look(&["c", "chdr"], &["declaration"]);
        assert_eq!((header.color, header.italic), (rgba("green"), Some(false)));
        let source = look(&["c", "c"], &[]);
        assert_eq!((source.color, source.italic), (rgba("green"), None));
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |toml| Theme::parse(toml).unwrap_err();
        assert!(
            error(r#"function = { color = { light = "bleu" } }"#).contains("“bleu” is not a color")
        );
        assert!(error(r#"function = { colour = "red" }"#).contains("unknown field `colour`"));
        assert!(error(r#"function = { light = "red" }"#).contains("unknown field `light`"));
        assert!(error(r#""function..mutable" = {}"#).contains("is not a selector"));
        assert!(error(r#""function, " = {}"#).contains("“” is not a selector"));
    }
}
