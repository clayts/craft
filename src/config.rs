//! Craft's configuration: its defaults, in `config.json` beside this file,
//! with `config.json` in its configuration folder, normally
//! `~/.config/craft/config.json`, over them, read as Craft starts. Both may
//! have comments.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use gtk::{gdk, glib};
use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer};
use serde_json::{Map, Value};

/// Every setting's default.
const DEFAULTS: &str = include_str!("config.json");

/// The settings as Craft's defaults have them, as a configuration, and as
/// JSON, for the configuration to be read over.
static DEFAULT: LazyLock<(Config, Map<String, Value>)> = LazyLock::new(|| {
    let json = object(DEFAULTS).expect("the defaults are an object");
    let config = deserialize(&Value::Object(json.clone())).expect("the defaults are valid");
    (config, json)
});

/// The configuration, and why `config.json` could not be used, if so.
static CURRENT: LazyLock<(Config, Option<String>)> = LazyLock::new(|| {
    let path = glib::user_config_dir().join("craft").join("config.json");
    match read(&path) {
        Ok(config) => (config, None),
        Err(error) => (parse("{}").expect("the defaults are valid"), Some(error)),
    }
});

pub fn get() -> &'static Config {
    &CURRENT.0
}

/// The configuration as Craft's defaults have it.
pub fn defaults() -> &'static Config {
    &DEFAULT.0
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
    pub grid: bool,
    /// How many characters wide an editor's text should be, if it is to be
    /// marked by its right margin.
    pub margin: Option<u32>,
    /// Whether editors wrap long lines from the start.
    pub wrap_lines: bool,
    /// Whether editors number their lines in a gutter.
    pub line_numbers: bool,
    /// Whether editors briefly show the cursor's line and character in their
    /// bottom right corner as it moves.
    pub cursor_position: bool,
    /// Whether saving has the file's language server format it first.
    pub format_on_save: bool,
    /// Whether typing a call shows the signature of what is called.
    pub signature_help: bool,
    /// How the Tab key indents, and how servers are asked to format.
    pub indent: Indent,
    /// How to indent in languages, by their LSP or `GtkSourceView`
    /// identifiers, in place of `indent`.
    pub indents: BTreeMap<String, Indent>,
    /// The colour scheme, by its `GtkSourceView` identifier: one whose
    /// light and dark variants follow the style, or one for each.
    pub scheme: Shaded<String>,
    /// The colours that underline what servers find wrong, in place of the
    /// scheme's.
    pub underlines: Underlines,
    /// Craft's own colours, those Adwaita does not give, in place of
    /// Craft's.
    pub colors: Colors,
    /// The theme, to be read as one.
    pub theme: Value,
    /// Themes over the general one for languages, by their LSP or
    /// `GtkSourceView` identifiers, each to be read as one.
    pub themes: BTreeMap<String, Value>,
    /// Each language's servers, by its LSP or `GtkSourceView` identifier, in
    /// the order they are to be asked.
    pub servers: BTreeMap<String, Vec<Server>>,
    /// Each server's settings, as it documents them, by the name of its
    /// program.
    pub settings: BTreeMap<String, Value>,
}

/// A language server: the command lines to run it with, the first found
/// winning, as one or a list of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server(pub Vec<Vec<String>>);

impl<'de> Deserialize<'de> for Server {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Given {
            One(Vec<String>),
            Some(Vec<Vec<String>>),
        }
        let commands = match Given::deserialize(deserializer) {
            Ok(Given::One(command)) => vec![command],
            Ok(Given::Some(commands)) => commands,
            Err(_) => Vec::new(),
        };
        if commands.is_empty() || commands.iter().any(Vec::is_empty) {
            return Err(de::Error::custom(
                "a server is a command line, such as [\"ruff\", \"server\"], or a list of \
                 them, the first found on the PATH to be run",
            ));
        }
        Ok(Self(commands))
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indent {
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

/// The configuration in the file at `path` over the defaults, the defaults
/// if there is none, or else why it cannot be used.
fn read(path: &Path) -> Result<Config, String> {
    let json = match std::fs::read_to_string(path) {
        Ok(json) => json,
        Err(err) if err.kind() == io::ErrorKind::NotFound => "{}".to_owned(),
        Err(err) => return Err(format!("Could not read {}\n{err}", path.display())),
    };
    parse(&json).map_err(|err| format!("Could not use {}\n{err}", path.display()))
}

/// The configuration that `json` gives over the defaults: each of its
/// settings in place of the default's, but for those that are objects, other
/// than the theme, whose entries it gives in place of the default's each.
fn parse(json: &str) -> Result<Config, String> {
    let mut settings = DEFAULT.1.clone();
    for (key, value) in object(json)? {
        match (settings.get_mut(&key), value) {
            (Some(Value::Object(entries)), Value::Object(given)) if key != "theme" => {
                entries.extend(given);
            }
            (_, value) => {
                settings.insert(key, value);
            }
        }
    }
    deserialize(&Value::Object(settings))
}

/// The object `json` gives, comments and all.
fn object(json: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str(&uncommented(json)) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err("The settings are not an object, in braces".to_owned()),
        Err(err) => Err(err.to_string()),
    }
}

/// What `json` gives, or else what is wrong with it, and where.
pub fn deserialize<T: DeserializeOwned>(json: &Value) -> Result<T, String> {
    serde_path_to_error::deserialize(json).map_err(|err| {
        let path = err.path().to_string();
        match path.as_str() {
            "." => err.into_inner().to_string(),
            _ => format!("{path}: {}", err.into_inner()),
        }
    })
}

/// `json` with its comments, `//` to the end of a line or between `/*` and
/// `*/`, blanked, so that what is left keeps its lines and columns.
fn uncommented(json: &str) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum In {
        Code,
        Text,
        Escape,
        Line,
        Block,
    }
    let mut state = In::Code;
    let mut out = String::with_capacity(json.len());
    let mut chars = json.chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        let (now, then) = match (state, c, next) {
            (In::Code, '"', _) => (In::Code, In::Text),
            (In::Code, '/', Some('/')) => (In::Line, In::Line),
            (In::Code, '/', Some('*')) => {
                chars.next();
                out.push(' ');
                (In::Block, In::Block)
            }
            (In::Text, '\\', _) => (In::Text, In::Escape),
            (In::Text, '"', _) => (In::Text, In::Code),
            (In::Escape, ..) => (In::Text, In::Text),
            (In::Line, '\n', _) => (In::Code, In::Code),
            (In::Block, '*', Some('/')) => {
                chars.next();
                out.push(' ');
                (In::Block, In::Code)
            }
            (state, ..) => (state, state),
        };
        out.push(match now {
            In::Line | In::Block if c != '\n' => ' ',
            _ => c,
        });
        state = then;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Color, Indent, Server, Shaded, color, parse, section, uncommented};
    use gtk::gdk;

    fn server(commands: &[&[&str]]) -> Server {
        Server(
            (commands.iter())
                .map(|command| command.iter().map(|&word| word.to_owned()).collect())
                .collect(),
        )
    }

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

    #[test]
    fn everything_is_optional() {
        let config = parse("{}").unwrap();
        assert_eq!(config.indent, Indent::Tabs);
        assert_eq!(config.dark, None);
        assert!(config.theme.get("*.mutable").is_some());
        assert!(config.themes.is_empty());
        assert_eq!(config.servers["rust"], [server(&[&["rust-analyzer"]])]);
        assert!(config.settings.is_empty());
        assert_eq!(config.scheme, Shaded::One("Adwaita".to_owned()));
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
                "servers": { "python": [["pylsp"]], "markdown": [] }
            }"#,
        )
        .unwrap();
        assert_eq!(config.dark, Some(true));
        assert_eq!(config.theme["function"]["bold"], true);
        // A theme given is in place of the default, not over it.
        assert!(config.theme.get("*.mutable").is_none());
        assert_eq!(config.themes["rust"]["macro"]["italic"], true);
        assert_eq!(config.servers["python"], [server(&[&["pylsp"]])]);
        assert_eq!(config.servers["markdown"], Vec::new());
        // Other languages keep their servers.
        assert_eq!(config.servers["go"], [server(&[&["gopls"]])]);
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
    fn reads_servers_and_their_alternatives() {
        let config = parse(
            r#"{ "servers": { "python": [[["ty", "server"], ["pylsp"]], ["ruff", "server"]] } }"#,
        )
        .unwrap();
        assert_eq!(
            config.servers["python"],
            [
                server(&[&["ty", "server"], &["pylsp"]]),
                server(&[&["ruff", "server"]])
            ]
        );
        for wrong in [
            r#"["ruff"]"#,
            "[[]]",
            "[[[]]]",
            r#"[[["ruff"], []]]"#,
            "null",
        ] {
            let json = format!(r#"{{ "servers": {{ "python": {wrong} }} }}"#);
            assert!(parse(&json).is_err(), "{wrong}");
        }
        assert!(parse(r#"{ "linters": {} }"#).is_err());
    }

    #[test]
    fn reads_comments() {
        let json = "{ // \"dark\": true,\n \"grid\": /* not \"//\" */ true, \"margin\": 80 /**/ }";
        let config = parse(json).unwrap();
        assert!(config.grid);
        assert_eq!(config.dark, None);
        assert_eq!(config.margin, Some(80));
        let text = r#"{ "a": "// \" /* " }"#;
        assert_eq!(uncommented(text), text);
        assert_eq!(uncommented("1 /* x\ny */ 2"), "1     \n     2");
    }

    #[test]
    fn entries_are_given_over_the_defaults() {
        let config =
            parse(r#"{ "colors": { "hover": "red" }, "settings": { "gopls": {} } }"#).unwrap();
        assert!(config.colors.hover.is_some());
        assert!(config.colors.diff_rule.is_none());
        assert!(config.settings.contains_key("gopls"));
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
        let scheme = config.scheme;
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
            config.scheme,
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
        let error = |json| parse(json).unwrap_err();
        assert!(
            parse(r#"{ "drak": true }"#)
                .unwrap_err()
                .contains("unknown field `drak`")
        );
        assert!(
            error(r#"{ "servers": { "python": [["pylsp"]], "c": ["clangd"] } }"#)
                .starts_with("servers.c[0]: a server is a command line")
        );
        assert!(error("[]").contains("not an object"));
        assert!(error("{ \n\"dark\" }").contains("line 2"));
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
