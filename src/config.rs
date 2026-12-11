//! Craft's configuration: `config.json` in its configuration folder,
//! normally `~/.config/craft/config.json`, read as Craft starts.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use gtk::{gdk, glib};
use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer};
use serde_json::value::RawValue;

/// The configuration, and why `config.json` could not be used, if so.
static CURRENT: LazyLock<(Config, Option<String>)> = LazyLock::new(|| {
    let path = glib::user_config_dir().join("craft").join("config.json");
    match read(&path) {
        Ok(config) => (config, None),
        Err(error) => (Config::default(), Some(error)),
    }
});

pub fn get() -> &'static Config {
    &CURRENT.0
}

/// Why `config.json` is not in use, if it could not be.
pub fn error() -> Option<&'static str> {
    CURRENT.1.as_deref()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(clippy::struct_excessive_bools, reason = "settings that are on or off")]
pub struct Config {
    /// A dark or light style in place of the system's.
    pub dark: Option<bool>,
    /// Whether text shows over a grid, as on squared paper.
    #[serde(default)]
    pub grid: bool,
    /// How many characters wide an editor's text should be, if it is to be
    /// marked by its right margin.
    pub margin: Option<u32>,
    /// Whether editors wrap long lines from the start.
    #[serde(default)]
    pub wrap_lines: bool,
    /// Whether editors number their lines in a gutter.
    #[serde(default)]
    pub line_numbers: bool,
    /// Whether editors briefly show the cursor's line and character in their
    /// bottom right corner as it moves.
    #[serde(default = "yes")]
    pub cursor_position: bool,
    /// Whether saving has the file's language server format it first.
    #[serde(default = "yes")]
    pub format_on_save: bool,
    /// Whether typing a call shows the signature of what is called.
    #[serde(default = "yes")]
    pub signature_help: bool,
    /// How the Tab key indents, and how servers are asked to format.
    #[serde(default)]
    pub indent: Indent,
    /// How to indent in languages, by their LSP or `GtkSourceView`
    /// identifiers, in place of `indent`.
    #[serde(default)]
    pub indents: BTreeMap<String, Indent>,
    /// The colour scheme, by its `GtkSourceView` identifier: one whose
    /// light and dark variants follow the style, or one for each.
    pub scheme: Option<Shaded<String>>,
    /// The colours that underline what servers find wrong, in place of the
    /// scheme's.
    #[serde(default)]
    pub underlines: Underlines,
    /// Craft's own colours, those Adwaita does not give, in place of
    /// Craft's.
    #[serde(default)]
    pub colors: Colors,
    /// The theme, in place of Craft's own, to be read as one.
    pub theme: Option<Box<RawValue>>,
    /// Themes over the general one for languages, by their LSP or
    /// `GtkSourceView` identifiers, each to be read as one.
    #[serde(default)]
    pub themes: BTreeMap<String, Box<RawValue>>,
    /// The command line to run a language's server with, or none to run
    /// none, by the language's LSP or `GtkSourceView` identifier.
    #[serde(default)]
    pub servers: BTreeMap<String, Option<Vec<String>>>,
    /// The command lines to run a language's linters with, in place of
    /// Craft's, none for none, by the language's LSP or `GtkSourceView`
    /// identifier.
    #[serde(default)]
    pub linters: BTreeMap<String, Vec<Vec<String>>>,
    /// Each server's settings, as it documents them, by the name of its
    /// program.
    #[serde(default)]
    pub settings: BTreeMap<String, serde_json::Value>,
}

impl Default for Config {
    fn default() -> Self {
        serde_json::from_str("{}").expect("every setting is optional")
    }
}

impl Config {
    /// The settings of the server run as `program`, a name or a path, if
    /// there are any.
    pub fn settings(&self, program: &str) -> Option<&serde_json::Value> {
        let name = Path::new(program).file_name()?.to_str()?;
        self.settings.get(name)
    }

    /// How to indent in a file in `languages`, by identifiers that the
    /// configuration may give indentation for, the first found winning.
    pub fn indent<'a>(&self, languages: impl IntoIterator<Item = &'a str>) -> Indent {
        (languages.into_iter())
            .find_map(|language| self.indents.get(language).copied())
            .unwrap_or(self.indent)
    }
}

/// How to indent: with tabs, shown so many columns wide, or with spaces, so
/// many for each level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Indent {
    #[default]
    Tabs,
    Spaces(u32),
}

impl Indent {
    /// How many columns a level of indentation takes, as a tab is shown.
    pub fn width(self) -> u32 {
        match self {
            Self::Tabs => TAB_WIDTH,
            Self::Spaces(width) => width,
        }
    }
}

/// How many columns a tab takes.
const TAB_WIDTH: u32 = 4;

/// The most spaces a level of indentation can take.
const MAX_INDENT: u32 = 16;

impl<'de> Deserialize<'de> for Indent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Given {
            Word(String),
            Spaces(u32),
        }
        match Given::deserialize(deserializer)? {
            Given::Word(word) if word == "tabs" => Ok(Self::Tabs),
            Given::Spaces(spaces) if (1..=MAX_INDENT).contains(&spaces) => Ok(Self::Spaces(spaces)),
            _ => Err(de::Error::custom(format!(
                "an indent is \"tabs\", or a number of spaces from 1 to {MAX_INDENT}"
            ))),
        }
    }
}

fn yes() -> bool {
    true
}

/// The colour of each kind of problem's underline, in light and dark, where
/// set.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Underlines {
    pub error: Option<Shaded<Color>>,
    pub warning: Option<Shaded<Color>>,
    pub information: Option<Shaded<Color>>,
    pub hint: Option<Shaded<Color>>,
}

/// Craft's own colours, in light and dark, where set: each in place of one
/// that Craft otherwise picks or makes from Adwaita's.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colors {
    /// The text of lines added, in a diff.
    pub diff_added: Option<Shaded<Color>>,
    /// Behind lines added, in a diff.
    pub diff_added_background: Option<Shaded<Color>>,
    /// The text of lines removed, in a diff.
    pub diff_removed: Option<Shaded<Color>>,
    /// Behind lines removed, in a diff.
    pub diff_removed_background: Option<Shaded<Color>>,
    /// The text of hunks' headers, in a diff.
    pub diff_hunk: Option<Shaded<Color>>,
    /// The rule after each hunk's header, in a diff.
    pub diff_rule: Option<Shaded<Color>>,
    /// The tint over hovers and the completion popup.
    pub hover: Option<Shaded<Color>>,
    /// Behind the selected match of an editor being searched.
    pub search_selection: Option<Shaded<Color>>,
    /// The cursor's line and character, in an editor's corner.
    pub cursor_position: Option<Shaded<Color>>,
    /// Behind the cursor's line and character.
    pub cursor_position_background: Option<Shaded<Color>>,
    /// The stripes across the banner saying that a file has changed.
    pub changed_stripes: Option<Shaded<Color>>,
    /// The count of errors, on the colour of errors.
    pub error_count: Option<Shaded<Color>>,
}

/// The colour `set` gives for the dark style, or else the light one, if any.
pub fn color(set: Option<&Shaded<Color>>, dark: bool) -> Option<gdk::RGBA> {
    set.and_then(|set| set.get(dark)).map(|&Color(color)| color)
}

/// A setting given once for light and dark styles alike, or for each, as
/// `{ "light": …, "dark": … }`, either of which may be left out.
#[derive(Debug, PartialEq)]
pub enum Shaded<T> {
    One(T),
    Each { light: Option<T>, dark: Option<T> },
}

impl<T> Shaded<T> {
    /// What is set for the dark style, or else the light one.
    pub fn get(&self, dark: bool) -> Option<&T> {
        match self {
            Self::One(value) => Some(value),
            Self::Each { light, dark: shade } => if dark { shade } else { light }.as_ref(),
        }
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Shaded<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Each<T> {
            light: Option<T>,
            dark: Option<T>,
        }
        // An object is one for each, as no value set once is one.
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.is_object() {
            let Each { light, dark } = Each::deserialize(value).map_err(de::Error::custom)?;
            Ok(Self::Each { light, dark })
        } else {
            T::deserialize(value)
                .map(Self::One)
                .map_err(de::Error::custom)
        }
    }
}

/// A colour, as CSS writes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub gdk::RGBA);

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        gdk::RGBA::parse(text.as_str())
            .map(Self)
            .map_err(|_| de::Error::custom(format!("“{text}” is not a color")))
    }
}

/// What `settings` say for `section`, such as `css` or `css.lint`: a dotted
/// path through them, or one key, as some write it. No section means all.
pub fn section<'a>(
    settings: &'a serde_json::Value,
    section: Option<&str>,
) -> Option<&'a serde_json::Value> {
    let Some(section) = section else {
        return Some(settings);
    };
    (section.split('.'))
        .try_fold(settings, |value, key| value.get(key))
        .or_else(|| settings.get(section))
}

/// The configuration in the file at `path`, the default if there is none,
/// or else why it cannot be used.
fn read(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(json) => serde_json::from_str(&json)
            .map_err(|err| format!("Could not use {}\n{err}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(err) => Err(format!("Could not read {}\n{err}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::{Color, Config, Indent, Shaded, color, section};
    use gtk::gdk;

    #[test]
    fn reads_indents() {
        let config =
            parse(r#"{ "indent": 4, "indents": { "makefile": "tabs", "yaml": 2 } }"#).unwrap();
        assert_eq!(config.indent, Indent::Spaces(4));
        assert_eq!(config.indent(["makefile"]), Indent::Tabs);
        assert_eq!(config.indent(["yaml", "makefile"]), Indent::Spaces(2));
        assert_eq!(config.indent(["rust"]), Indent::Spaces(4));
        assert_eq!(Indent::Tabs.width(), 4);
        assert!(parse(r#"{ "indent": "spaces" }"#).is_err());
        assert!(parse(r#"{ "indent": 0 }"#).is_err());
    }

    fn parse(json: &str) -> Result<Config, String> {
        serde_json::from_str(json).map_err(|err| err.to_string())
    }

    #[test]
    fn everything_is_optional() {
        let config = parse("{}").unwrap();
        assert_eq!(config.indent, Indent::Tabs);
        assert_eq!(config.dark, None);
        assert!(config.theme.is_none());
        assert!(config.themes.is_empty());
        assert!(config.servers.is_empty());
        assert!(config.linters.is_empty());
        assert!(config.settings.is_empty());
        assert_eq!(config.scheme, None);
        assert_eq!(config.underlines.error, None);
        assert!(config.format_on_save);
        assert!(!config.wrap_lines);
        assert!(!config.line_numbers);
        assert!(config.cursor_position);
        assert!(parse(r#"{ "line_numbers": true }"#).unwrap().line_numbers);
        assert!(
            !parse(r#"{ "cursor_position": false }"#)
                .unwrap()
                .cursor_position
        );
        assert_eq!(config.margin, None);
        assert!(parse(r#"{ "wrap_lines": true }"#).unwrap().wrap_lines);
        assert!(
            !parse(r#"{ "format_on_save": false }"#)
                .unwrap()
                .format_on_save
        );
    }

    #[test]
    fn settings_are_found_by_program_and_section() {
        let config = parse(
            r#"{
                "settings": {
                    "vscode-css-language-server": {
                        "css": { "validate": false, "lint": { "zeroUnits": "warning" } }
                    },
                    "gopls": { "gopls.staticcheck": true }
                }
            }"#,
        )
        .unwrap();
        let css = config
            .settings("/usr/bin/vscode-css-language-server")
            .unwrap();
        assert_eq!(section(css, Some("css.validate")), Some(&false.into()));
        assert_eq!(
            section(css, Some("css.lint")).unwrap()["zeroUnits"],
            "warning"
        );
        assert_eq!(section(css, None), Some(css));
        assert_eq!(section(css, Some("less")), None);
        let gopls = config.settings("gopls").unwrap();
        assert_eq!(
            section(gopls, Some("gopls.staticcheck")),
            Some(&true.into())
        );
        assert!(config.settings("pylsp").is_none());
    }

    #[test]
    fn reads_each_setting() {
        let config = parse(
            r#"{
                "dark": true,
                "theme": { "function": { "bold": true } },
                "themes": { "rust": { "macro": { "italic": true } } },
                "servers": { "python": ["pylsp"], "markdown": null }
            }"#,
        )
        .unwrap();
        assert_eq!(config.dark, Some(true));
        assert!(config.theme.unwrap().get().contains("function"));
        assert!(config.themes["rust"].get().contains("macro"));
        assert_eq!(config.servers["python"], Some(vec!["pylsp".to_owned()]));
        assert_eq!(config.servers["markdown"], None);
    }

    #[test]
    fn reads_settings() {
        let config = parse(
            r#"{
                "settings": {
                    "rust-analyzer": { "rust-analyzer": { "check": { "command": "clippy" } } },
                    "nixd": { "nixd": { "formatting": { "command": ["nixfmt"] } } }
                }
            }"#,
        )
        .unwrap();
        let rust = &config.settings["rust-analyzer"]["rust-analyzer"];
        assert_eq!(rust["check"]["command"], "clippy");
        assert_eq!(
            config.settings["nixd"]["nixd"]["formatting"]["command"][0],
            "nixfmt"
        );
    }

    #[test]
    fn reads_linters() {
        let config =
            parse(r#"{ "linters": { "python": [["ruff", "server"]], "markdown": [] } }"#).unwrap();
        assert_eq!(config.linters["python"], [vec!["ruff", "server"]]);
        assert_eq!(config.linters["markdown"].len(), 0);
        assert!(parse(r#"{ "linters": { "python": ["ruff"] } }"#).is_err());
    }

    #[test]
    fn reads_shaded_settings() {
        let config = parse(
            r##"{
                "scheme": "solarized-light",
                "underlines": {
                    "error": "#ff0000",
                    "warning": { "dark": "yellow" },
                    "hint": { "light": "grey", "dark": "rgba(255, 255, 255, 0.5)" }
                }
            }"##,
        )
        .unwrap();
        let scheme = config.scheme.unwrap();
        assert_eq!(scheme, Shaded::One("solarized-light".to_owned()));
        assert_eq!(scheme.get(true), scheme.get(false));
        let color = |shaded: &Option<Shaded<Color>>, dark| {
            shaded
                .as_ref()
                .unwrap()
                .get(dark)
                .map(|&Color(color)| color)
        };
        let rgba = |color| gdk::RGBA::parse(color).ok();
        let underlines = config.underlines;
        assert_eq!(color(&underlines.error, false), rgba("red"));
        assert_eq!(color(&underlines.error, true), rgba("red"));
        assert_eq!(color(&underlines.warning, false), None);
        assert_eq!(color(&underlines.warning, true), rgba("yellow"));
        assert_eq!(
            color(&underlines.hint, true),
            rgba("rgba(255, 255, 255, 0.5)")
        );
        assert_eq!(underlines.information, None);
        assert_eq!(parse(r#"{ "margin": 100 }"#).unwrap().margin, Some(100));
        let config = parse(r#"{ "scheme": { "light": "kate", "dark": "oblivion" } }"#).unwrap();
        assert_eq!(
            config.scheme.unwrap(),
            Shaded::Each {
                light: Some("kate".to_owned()),
                dark: Some("oblivion".to_owned())
            }
        );
    }

    #[test]
    fn reads_own_colours() {
        let colors = parse(
            r#"{
                "colors": {
                    "diff_added": { "light": "green", "dark": "lime" },
                    "hover": "rgba(0, 0, 0, 0.1)"
                }
            }"#,
        )
        .unwrap()
        .colors;
        let rgba = |color| gdk::RGBA::parse(color).ok();
        assert_eq!(color(colors.diff_added.as_ref(), false), rgba("green"));
        assert_eq!(color(colors.diff_added.as_ref(), true), rgba("lime"));
        assert_eq!(color(colors.hover.as_ref(), true), rgba("rgba(0,0,0,0.1)"));
        assert_eq!(color(colors.diff_removed.as_ref(), true), None);
        assert_eq!(parse("{}").unwrap().colors.diff_rule, None);
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(
            parse(r#"{ "drak": true }"#)
                .unwrap_err()
                .contains("unknown field `drak`")
        );
        assert!(parse(r#"{ "servers": { "python": "pylsp" } }"#).is_err());
        let error = |json| parse(json).unwrap_err();
        assert!(error(r#"{ "scheme": 1 }"#).contains("expected a string"));
        assert!(error(r#"{ "scheme": { "lite": "kate" } }"#).contains("unknown field `lite`"));
        assert!(
            error(r#"{ "underlines": { "error": "rouge" } }"#).contains("“rouge” is not a color")
        );
        assert!(error(r#"{ "underlines": { "eror": "red" } }"#).contains("unknown field `eror`"));
        assert!(
            error(r#"{ "colors": { "diff_add": "red" } }"#).contains("unknown field `diff_add`")
        );
    }
}
