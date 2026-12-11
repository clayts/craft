//! Craft's configuration: its defaults, in `config.toml` beside this file,
//! with `config.toml` in its configuration folder, normally
//! `~/.config/craft/config.toml`, over them, read as Craft starts.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use gtk::{gdk, glib};
use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer};
use toml::{Table, Value};

/// Every setting's default.
const DEFAULTS: &str = include_str!("config.toml");

/// The settings as Craft's defaults have them, as a configuration, and as
/// they are written, for the configuration to be read over.
static DEFAULT: LazyLock<(Config, Table)> = LazyLock::new(|| {
    let table: Table = toml::from_str(DEFAULTS).expect("the defaults are TOML");
    let config = deserialize(Value::Table(table.clone())).expect("the defaults are valid");
    (config, table)
});

/// The configuration, and why `config.toml` could not be used, if so.
static CURRENT: LazyLock<(Config, Option<String>)> = LazyLock::new(|| {
    let dir = glib::user_config_dir().join("craft");
    match read(&dir.join("config.toml"), &dir.join("config.json")) {
        Ok(config) => (config, None),
        Err(error) => (parse("").expect("the defaults are valid"), Some(error)),
    }
});

pub fn get() -> &'static Config {
    &CURRENT.0
}

/// The configuration as Craft's defaults have it.
pub fn defaults() -> &'static Config {
    &DEFAULT.0
}

/// Why `config.toml` is not in use, if it could not be.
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
    pub theme: Table,
    /// Themes over the general one for languages, by their LSP or
    /// `GtkSourceView` identifiers, each to be read as one.
    pub themes: BTreeMap<String, Table>,
    /// Each language's servers, by its LSP or `GtkSourceView` identifier, in
    /// the order they are to be asked.
    pub servers: BTreeMap<String, Vec<Server>>,
    /// Each server's settings, as it documents them, by the name of its
    /// program.
    pub settings: BTreeMap<String, serde_json::Value>,
    /// What each server is told as it starts, its initialization options, as
    /// it documents them, by the name of its program.
    pub initialization: BTreeMap<String, serde_json::Value>,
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
        self.settings.get(name(program)?)
    }

    /// The initialization options of the server run as `program`, a name or
    /// a path, if there are any.
    pub fn initialization(&self, program: &str) -> Option<&serde_json::Value> {
        self.initialization.get(name(program)?)
    }

    /// How to indent in a file in `languages`, by identifiers that the
    /// configuration may give indentation for, the first found winning.
    pub fn indent<'a>(&self, languages: impl IntoIterator<Item = &'a str>) -> Indent {
        (languages.into_iter())
            .find_map(|language| self.indents.get(language).copied())
            .unwrap_or(self.indent)
    }
}

/// The name of `program`, a name or a path.
fn name(program: &str) -> Option<&str> {
    Path::new(program).file_name()?.to_str()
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
    /// Behind the uses of what is at the cursor.
    pub symbol_uses: Option<Shaded<Color>>,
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
/// if there is none, or else why it cannot be used, as when there is only
/// the file at `old`, from before Craft read TOML.
fn read(path: &Path, old: &Path) -> Result<Config, String> {
    let toml = match std::fs::read_to_string(path) {
        Ok(toml) => toml,
        Err(err) if err.kind() == io::ErrorKind::NotFound && old.exists() => {
            return Err(format!(
                "Could not use {}\nCraft reads its settings from {} instead, in TOML",
                old.display(),
                path.display()
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read {}\n{err}", path.display())),
    };
    parse(&toml).map_err(|err| format!("Could not use {}\n{err}", path.display()))
}

/// The configuration that `toml` gives over the defaults: each of its
/// settings in place of the default's, but for tables, other than the
/// theme, where each of its entries is given so over the default's.
fn parse(toml: &str) -> Result<Config, String> {
    let given: Table = toml::from_str(toml).map_err(|err| err.to_string())?;
    let mut settings = DEFAULT.1.clone();
    for (key, value) in given {
        if key == "theme" {
            settings.insert(key, value);
        } else {
            over(&mut settings, key, value);
        }
    }
    deserialize(Value::Table(settings))
}

/// Gives `table` `value` for `key`, each entry of it over `table`'s, where
/// both are tables, or else in place of what it had.
fn over(table: &mut Table, key: String, value: Value) {
    match (table.get_mut(&key), value) {
        (Some(Value::Table(entries)), Value::Table(given)) => {
            for (key, value) in given {
                over(entries, key, value);
            }
        }
        (_, value) => {
            table.insert(key, value);
        }
    }
}

/// What `settings` give, or else what is wrong with them, and where.
pub fn deserialize<T: DeserializeOwned>(settings: Value) -> Result<T, String> {
    serde_path_to_error::deserialize(settings).map_err(|err| {
        let path = err.path().to_string();
        match path.as_str() {
            "." => err.into_inner().to_string(),
            _ => format!("{path}: {}", err.into_inner()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Color, Indent, Server, Shaded, color, parse, section};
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
        let config = parse(
            r#"
                indent = 4
                indents = { makefile = "tabs", yaml = 2 }
            "#,
        )
        .unwrap();
        assert_eq!(config.indent, Indent::Spaces(4));
        assert_eq!(config.indent(["makefile"]), Indent::Tabs);
        assert_eq!(config.indent(["yaml", "makefile"]), Indent::Spaces(2));
        assert_eq!(config.indent(["rust"]), Indent::Spaces(4));
        assert_eq!(Indent::Tabs.width(), 4);
        assert!(parse(r#"indent = "spaces""#).is_err());
        assert!(parse("indent = 0").is_err());
    }

    #[test]
    fn everything_is_optional() {
        let config = parse("").unwrap();
        assert_eq!(config.indent, Indent::Tabs);
        assert_eq!(config.dark, None);
        assert!(config.theme.get("*.mutable").is_some());
        assert!(config.themes.is_empty());
        assert_eq!(config.servers["rust"], [server(&[&["rust-analyzer"]])]);
        assert_eq!(config.scheme, Shaded::One("Adwaita".to_owned()));
        assert_eq!(config.underlines.error, None);
        assert_eq!(config.colors.hover, None);
        assert!(config.format_on_save);
        assert!(!config.wrap_lines);
        assert!(!config.line_numbers);
        assert!(config.cursor_position);
        assert_eq!(config.margin, None);
        let config = parse(
            "line_numbers = true\ncursor_position = false\nwrap_lines = true\nformat_on_save = false",
        )
        .unwrap();
        assert!(config.line_numbers && config.wrap_lines);
        assert!(!config.cursor_position && !config.format_on_save);
    }

    #[test]
    fn settings_are_found_by_program_and_section() {
        let config = parse(
            r#"
                [settings.vscode-css-language-server.css]
                validate = false
                lint = { zeroUnits = "warning" }

                [settings.gopls]
                "gopls.staticcheck" = true
            "#,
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
            r#"
                dark = true
                theme = { function = { bold = true } }

                [themes.rust]
                macro = { italic = true }

                [servers]
                python = [["pylsp"]]
                markdown = []
            "#,
        )
        .unwrap();
        assert_eq!(config.dark, Some(true));
        assert_eq!(config.theme["function"]["bold"].as_bool(), Some(true));
        // A theme given is in place of the default, not over it.
        assert!(config.theme.get("*.mutable").is_none());
        assert_eq!(
            config.themes["rust"]["macro"]["italic"].as_bool(),
            Some(true)
        );
        assert_eq!(config.servers["python"], [server(&[&["pylsp"]])]);
        assert_eq!(config.servers["markdown"], Vec::new());
        // Other languages keep their servers.
        assert_eq!(config.servers["go"], [server(&[&["gopls"]])]);
    }

    #[test]
    fn reads_settings() {
        let config = parse(
            r#"
                [settings]
                rust-analyzer.rust-analyzer.check.command = "clippy"
                nixd.nixd.formatting.command = ["nixfmt"]
            "#,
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
    fn servers_format_html_css_and_json() {
        let config = parse(
            "
                initialization.taplo = { x = 1 }
                settings.vscode-html-language-server.html.format.wrapLineLength = 100
            ",
        )
        .unwrap();
        for program in [
            "vscode-html-language-server",
            "/bin/vscode-css-language-server",
        ] {
            assert_eq!(
                config.initialization(program).unwrap()["provideFormatter"],
                true
            );
        }
        // An option given leaves the others.
        let json = parse("initialization.vscode-json-language-server.x = 1").unwrap();
        let json = json.initialization("vscode-json-language-server").unwrap();
        assert_eq!(
            (&json["provideFormatter"], &json["x"]),
            (&true.into(), &1.into())
        );
        assert_eq!(config.initialization("taplo").unwrap()["x"], 1);
        assert!(config.initialization("pylsp").is_none());
        let html = &config.settings("vscode-html-language-server").unwrap()["html"];
        assert_eq!(html["format"]["wrapLineLength"], 100);
    }

    #[test]
    fn servers_format_and_pick_things_out() {
        let config = parse("settings.nil.nil.formatting.command = [\"alejandra\"]").unwrap();
        let settings = |program| config.settings(program).unwrap();
        // One given in place of a default's formatter.
        assert_eq!(
            settings("nil")["nil"]["formatting"]["command"],
            serde_json::json!(["alejandra"])
        );
        assert_eq!(
            settings("yaml-language-server")["yaml"]["format"]["enable"],
            true
        );
        for program in [
            "haskell-language-server-wrapper",
            "/bin/haskell-language-server",
        ] {
            assert_eq!(
                settings(program)["haskell"]["plugin"]["semanticTokens"]["globalOn"],
                true
            );
        }
        let initialization = |program| config.initialization(program).unwrap();
        assert_eq!(initialization("gopls")["semanticTokens"], true);
        assert_eq!(initialization("neocmakelsp")["semantic_token"], true);
        assert_eq!(initialization("solargraph")["formatting"], true);
        let defaults = parse("").unwrap();
        assert_eq!(
            defaults.settings("nil").unwrap()["nil"]["formatting"]["command"],
            serde_json::json!(["nixfmt"])
        );
    }

    #[test]
    fn reads_servers_and_their_alternatives() {
        let config =
            parse(r#"servers.python = [[["ty", "server"], ["pylsp"]], ["ruff", "server"]]"#)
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
            r#""ruff""#,
        ] {
            assert!(
                parse(&format!("servers.python = {wrong}")).is_err(),
                "{wrong}"
            );
        }
        assert!(parse("[linters]").is_err());
    }

    #[test]
    fn entries_are_given_over_the_defaults() {
        let config = parse(
            r#"
                colors.hover = "red"
                settings.gopls = {}
            "#,
        )
        .unwrap();
        assert!(config.colors.hover.is_some());
        assert!(config.colors.diff_rule.is_none());
        assert!(config.settings.contains_key("gopls"));
        assert_eq!(config.servers["rust"], [server(&[&["rust-analyzer"]])]);
    }

    #[test]
    fn reads_shaded_settings() {
        let config = parse(
            r##"
                scheme = "solarized-light"

                [underlines]
                error = "#ff0000"
                warning = { dark = "yellow" }
                hint = { light = "grey", dark = "rgba(255, 255, 255, 0.5)" }
            "##,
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
        assert_eq!(parse("margin = 100").unwrap().margin, Some(100));
        let config = parse(r#"scheme = { light = "kate", dark = "oblivion" }"#).unwrap();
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
            r#"
                [colors]
                diff_added = { light = "green", dark = "lime" }
                hover = "rgba(0, 0, 0, 0.1)"
            "#,
        )
        .unwrap()
        .colors;
        let rgba = |color| gdk::RGBA::parse(color).ok();
        assert_eq!(color(colors.diff_added.as_ref(), false), rgba("green"));
        assert_eq!(color(colors.diff_added.as_ref(), true), rgba("lime"));
        assert_eq!(color(colors.hover.as_ref(), true), rgba("rgba(0,0,0,0.1)"));
        assert_eq!(color(colors.diff_removed.as_ref(), true), None);
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |toml| parse(toml).unwrap_err();
        assert!(error("drak = true").contains("unknown field `drak`"));
        assert!(
            error("servers.python = [[\"pylsp\"]]\nservers.c = [\"clangd\"]")
                .starts_with("servers.c[0]: a server is a command line")
        );
        assert!(error("\ndark =").contains("line 2"));
        assert!(error("scheme = 1").contains("expected a string"));
        assert!(error(r#"scheme = { lite = "kate" }"#).contains("unknown field `lite`"));
        assert!(error(r#"underlines.error = "rouge""#).contains("“rouge” is not a color"));
        assert!(error(r#"underlines.eror = "red""#).contains("unknown field `eror`"));
        assert!(error(r#"colors.diff_add = "red""#).contains("unknown field `diff_add`"));
    }

    #[test]
    fn json_from_before_is_pointed_out() {
        let dir = std::env::temp_dir().join(format!("craft-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (toml, json) = (dir.join("config.toml"), dir.join("config.json"));
        assert!(super::read(&toml, &json).is_ok());
        std::fs::write(&json, "{}").unwrap();
        assert!(
            super::read(&toml, &json)
                .unwrap_err()
                .contains("instead, in TOML")
        );
        std::fs::write(&toml, "dark = true").unwrap();
        assert_eq!(super::read(&toml, &json).unwrap().dark, Some(true));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
