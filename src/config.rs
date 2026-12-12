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
    match read(&dir.join("config.toml")) {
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
pub struct Config {
    /// How editors show and edit text.
    pub editor: Editor,
    /// How Craft looks.
    pub theme: Theme,
    /// Each language's settings, by its LSP or `GtkSourceView` identifier.
    pub languages: BTreeMap<String, Language>,
    /// Each language server, by its name.
    pub servers: BTreeMap<String, ServerSettings>,
}

/// How editors show and edit text.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(clippy::struct_excessive_bools, reason = "settings that are on or off")]
pub struct Editor {
    /// Whether editors wrap long lines from the start.
    pub wrap_lines: bool,
    /// Whether editors number their lines in a gutter.
    pub line_numbers: bool,
    /// Whether text shows over a grid, as on squared paper.
    pub grid: bool,
    /// Whether editors briefly show the cursor's line and character in their
    /// bottom right corner as it moves.
    pub cursor_position: bool,
    /// How many characters wide an editor's text should be, if it is to be
    /// marked by its right margin.
    pub margin: Option<u32>,
    /// How the Tab key indents, and how servers are asked to format, where a
    /// language does not say otherwise.
    pub indent: Indent,
    /// Whether saving has the file's language server format it first.
    pub format_on_save: bool,
    /// Whether typing a call shows the signature of what is called.
    pub signature_help: bool,
}

/// How Craft looks.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    /// A dark or light style, or the system's.
    pub style: Style,
    /// The colour scheme, by its `GtkSourceView` identifier: one whose
    /// light and dark variants follow the style, or one for each.
    pub scheme: Shaded<String>,
    /// How kinds of text look, over the scheme, by its `GtkSourceView`
    /// styles' names, `def:` left out of those of every language.
    pub syntax: BTreeMap<String, TextStyle>,
    /// How what servers pick out looks, to be read as rules.
    pub tokens: Table,
    /// Craft's own colours, in place of those it makes.
    pub colors: Colors,
}

/// Which of Adwaita's styles Craft shows.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    System,
    Light,
    Dark,
}

/// How some kind of text looks, as far as it is said: its colour and what
/// is behind it, each in light and dark, and whether it is bold, italic,
/// underlined or struck through.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TextStyle {
    pub color: Option<Shaded<Color>>,
    pub background: Option<Shaded<Color>>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
}

/// A language's settings.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Language {
    /// Its servers, by name, in the order they are to be asked, each a name
    /// or a list of names to run the first found of, if it is given any.
    pub servers: Option<Vec<Choice>>,
    /// How to indent in it, in place of the editor's indent.
    pub indent: Option<Indent>,
    /// How what servers pick out looks in it, over the theme's tokens, to be
    /// read as rules.
    pub tokens: Option<Table>,
}

/// One of a language's servers, by name, or the first found of several.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Choice {
    One(String),
    First(Vec<String>),
}

impl Choice {
    fn names(&self) -> &[String] {
        match self {
            Self::One(name) => std::slice::from_ref(name),
            Self::First(names) => names,
        }
    }
}

/// A language server's settings.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSettings {
    /// What runs it, as far as it is given.
    #[serde(default)]
    pub command: Command,
    /// Its settings, as it documents them, by section.
    pub settings: Option<serde_json::Value>,
    /// What it is told as it starts, its initialization options, as it
    /// documents them.
    pub initialization: Option<serde_json::Value>,
}

/// What runs a language server, as far as it is given: its program, or the
/// first found of several, and what it is given, either of which can be
/// given alone, over the default's.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Command {
    /// Its programs, by name or path, the first found on the PATH to be run,
    /// if not the server's name.
    pub executable: Option<Vec<String>>,
    /// Its arguments, whichever program is run.
    pub arguments: Vec<String>,
}

/// What a command is, for errors.
const COMMAND: &str = "a command is a table of its executable and arguments, such as \
                       { executable = \"ruff\", arguments = [\"server\"] }";

impl<'de> Deserialize<'de> for Command {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Given {
            executable: Option<Executable>,
            #[serde(default)]
            arguments: Vec<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Executable {
            One(String),
            First(Vec<String>),
        }
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.is_array() {
            return Err(de::Error::custom(format!(
                "{COMMAND}, not a command line, so that either can be given alone"
            )));
        }
        if !value.is_object() {
            return Err(de::Error::custom(COMMAND));
        }
        let given = Given::deserialize(value).map_err(de::Error::custom)?;
        let executable = given.executable.map(|executable| match executable {
            Executable::One(program) => vec![program],
            Executable::First(programs) => programs,
        });
        if (executable.as_ref())
            .is_some_and(|programs| programs.is_empty() || programs.iter().any(String::is_empty))
        {
            return Err(de::Error::custom(
                "an executable is a program, by name or path, or a list of them, the first \
                 found on the PATH to be run",
            ));
        }
        Ok(Self {
            executable,
            arguments: given.arguments,
        })
    }
}

/// A language server: the command lines to run it with, the first found
/// winning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server(pub Vec<Vec<String>>);

impl Config {
    /// The command lines that run the server `name`: each of its programs,
    /// or else its name, with its arguments.
    fn commands(&self, name: &str) -> Vec<Vec<String>> {
        let command = self.servers.get(name).map(|server| &server.command);
        let programs = (command.and_then(|command| command.executable.clone()))
            .unwrap_or_else(|| vec![name.to_owned()]);
        let arguments = command.map_or(&[][..], |command| &command.arguments);
        (programs.into_iter())
            .map(|program| {
                std::iter::once(program)
                    .chain(arguments.iter().cloned())
                    .collect()
            })
            .collect()
    }

    /// Each language's servers, as it gives them, by either identifier, each
    /// with the command lines to run it with, of all its names in turn.
    pub fn language_servers(&self) -> BTreeMap<String, Vec<Server>> {
        (self.languages.iter())
            .filter_map(|(language, settings)| Some((language, settings.servers.as_ref()?)))
            .map(|(language, choices)| {
                let servers = (choices.iter())
                    .map(|choice| {
                        Server(
                            (choice.names().iter())
                                .flat_map(|name| self.commands(name))
                                .collect(),
                        )
                    })
                    .collect();
                (language.clone(), servers)
            })
            .collect()
    }

    /// The settings of the server run with `command`, as found, if any.
    fn server(&self, command: &[&str]) -> Option<&ServerSettings> {
        (self.servers.iter())
            .find(|&(name, _)| (self.commands(name).iter()).any(|own| own == command))
            .map(|(_, server)| server)
    }

    /// The settings of the server run with `command`, if there are any.
    pub fn settings(&self, command: &[&str]) -> Option<&serde_json::Value> {
        self.server(command)?.settings.as_ref()
    }

    /// The initialization options of the server run with `command`, if
    /// there are any.
    pub fn initialization(&self, command: &[&str]) -> Option<&serde_json::Value> {
        self.server(command)?.initialization.as_ref()
    }

    /// How to indent in a file in `languages`, by identifiers that the
    /// configuration may give indentation for, the first found winning.
    pub fn indent<'a>(&self, languages: impl IntoIterator<Item = &'a str>) -> Indent {
        (languages.into_iter())
            .find_map(|language| self.languages.get(language)?.indent)
            .unwrap_or(self.editor.indent)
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

/// Craft's own colours, in light and dark, where set: each in place of one
/// that Craft otherwise picks or makes from Adwaita's or the scheme's.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colors {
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
    /// Under links, and over the one to follow.
    pub link: Option<Shaded<Color>>,
    /// The colours of diffs.
    #[serde(default)]
    pub diff: DiffColors,
    /// The colours that underline what servers find wrong.
    #[serde(default)]
    pub underlines: Underlines,
    /// The colours of the counts over the sidebar's buttons.
    #[serde(default)]
    pub badges: Badges,
}

/// The colours of each kind of count over the sidebar's buttons, and of its
/// text, in light and dark, where set.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Badges {
    pub error: Option<Shaded<Color>>,
    pub error_text: Option<Shaded<Color>>,
    pub warning: Option<Shaded<Color>>,
    pub warning_text: Option<Shaded<Color>>,
    pub information: Option<Shaded<Color>>,
    pub information_text: Option<Shaded<Color>>,
    pub hint: Option<Shaded<Color>>,
    pub hint_text: Option<Shaded<Color>>,
    pub changes: Option<Shaded<Color>>,
    pub changes_text: Option<Shaded<Color>>,
}

/// The colours of diffs, in light and dark, where set.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffColors {
    /// The text of lines added.
    pub added: Option<Shaded<Color>>,
    /// Behind lines added.
    pub added_background: Option<Shaded<Color>>,
    /// The text of lines removed.
    pub removed: Option<Shaded<Color>>,
    /// Behind lines removed.
    pub removed_background: Option<Shaded<Color>>,
    /// The text of hunks' headers.
    pub hunk: Option<Shaded<Color>>,
    /// The rule after each hunk's header.
    pub rule: Option<Shaded<Color>>,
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

/// The colour `set` gives for the dark style, or else the light one, if any.
pub fn color(set: Option<&Shaded<Color>>, dark: bool) -> Option<gdk::RGBA> {
    set.and_then(|set| set.get(dark)).map(|&Color(color)| color)
}

/// A setting given once for light and dark styles alike, or for each, as
/// `{ "light": …, "dark": … }`, either of which may be left out.
#[derive(Clone, Debug, PartialEq)]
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
    let toml = match std::fs::read_to_string(path) {
        Ok(toml) => toml,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read {}\n{err}", path.display())),
    };
    parse(&toml).map_err(|err| format!("Could not use {}\n{err}", path.display()))
}

/// The configuration that `toml` gives over the defaults: each of its
/// settings in place of the default's, but for tables, other than the
/// theme's tokens, where each of its entries is given so over the default's.
fn parse(toml: &str) -> Result<Config, String> {
    let given: Table = toml::from_str(toml).map_err(|err| err.to_string())?;
    let tokens = (given.get("theme").and_then(|theme| theme.get("tokens"))).cloned();
    let mut settings = DEFAULT.1.clone();
    for (key, value) in given {
        over(&mut settings, key, value);
    }
    if let Some(tokens) = tokens
        && let Some(Value::Table(theme)) = settings.get_mut("theme")
    {
        theme.insert("tokens".to_owned(), tokens);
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
    use super::{Color, Indent, Server, Shaded, Style, color, parse, section};
    use gtk::gdk;

    fn server(commands: &[&[&str]]) -> Server {
        Server(
            (commands.iter())
                .map(|command| command.iter().map(|&word| word.to_owned()).collect())
                .collect(),
        )
    }

    /// The command lines that run the server `name`, as one of a language's
    /// servers.
    fn server_of(config: &super::Config, name: &str) -> Server {
        Server(config.commands(name))
    }

    fn rgba(color: &str) -> Option<gdk::RGBA> {
        gdk::RGBA::parse(color).ok()
    }

    #[test]
    fn reads_indents() {
        let config = parse(
            r#"
                editor.indent = 4
                languages.makefile.indent = "tabs"
                languages.yaml.indent = 2
            "#,
        )
        .unwrap();
        assert_eq!(config.editor.indent, Indent::Spaces(4));
        assert_eq!(config.indent(["makefile"]), Indent::Tabs);
        assert_eq!(config.indent(["yaml", "makefile"]), Indent::Spaces(2));
        assert_eq!(config.indent(["rust"]), Indent::Spaces(4));
        assert_eq!(Indent::Tabs.width(), 4);
        // An indent given a language leaves its servers.
        assert_eq!(
            config.language_servers()["yaml"],
            [server(&[&["yaml-language-server", "--stdio"]])]
        );
        assert!(parse(r#"editor.indent = "spaces""#).is_err());
        assert!(parse("editor.indent = 0").is_err());
    }

    #[test]
    fn everything_is_optional() {
        let config = parse("").unwrap();
        assert_eq!(config.editor.indent, Indent::Tabs);
        assert_eq!(config.theme.style, Style::System);
        assert!(config.theme.tokens.get("*.mutable").is_some());
        assert!(config.theme.syntax.is_empty());
        assert!(
            config
                .languages
                .values()
                .all(|language| language.tokens.is_none())
        );
        assert_eq!(
            config.language_servers()["rust"],
            [server(&[&["rust-analyzer"]])]
        );
        assert_eq!(config.theme.scheme, Shaded::One("Adwaita".to_owned()));
        assert_eq!(config.theme.colors.underlines.error, None);
        assert_eq!(config.theme.colors.hover, None);
        let editor = &config.editor;
        assert!(editor.format_on_save && editor.cursor_position && editor.signature_help);
        assert!(!editor.wrap_lines && !editor.line_numbers && !editor.grid);
        assert_eq!(editor.margin, None);
        let config = parse(
            "[editor]\nline_numbers = true\ncursor_position = false\nwrap_lines = true\nformat_on_save = false",
        )
        .unwrap();
        assert!(config.editor.line_numbers && config.editor.wrap_lines);
        assert!(!config.editor.cursor_position && !config.editor.format_on_save);
    }

    #[test]
    fn settings_are_found_by_command_and_section() {
        let config = parse(
            r#"
                [servers.vscode-css-language-server.settings.css]
                validate = false
                lint = { zeroUnits = "warning" }

                [servers.gopls.settings]
                "gopls.staticcheck" = true
            "#,
        )
        .unwrap();
        let css = config
            .settings(&["vscode-css-language-server", "--stdio"])
            .unwrap();
        assert_eq!(section(css, Some("css.validate")), Some(&false.into()));
        assert_eq!(
            section(css, Some("css.lint")).unwrap()["zeroUnits"],
            "warning"
        );
        assert_eq!(section(css, None), Some(css));
        assert_eq!(section(css, Some("less")), None);
        let gopls = config.settings(&["gopls"]).unwrap();
        assert_eq!(
            section(gopls, Some("gopls.staticcheck")),
            Some(&true.into())
        );
        assert!(config.settings(&["pylsp"]).is_none());
        // Each of a server's command lines has its settings.
        for command in [
            &["haskell-language-server-wrapper", "--lsp"][..],
            &["haskell-language-server", "--lsp"],
        ] {
            let haskell = config.settings(command).unwrap();
            assert_eq!(
                haskell["haskell"]["plugin"]["semanticTokens"]["globalOn"],
                true
            );
        }
    }

    #[test]
    fn reads_each_setting() {
        let config = parse(
            r#"
                theme.style = "dark"
                theme.tokens = { function = { bold = true } }

                [languages]
                rust.tokens = { macro = { italic = true } }
                python.servers = ["pylsp"]
                markdown.servers = []
            "#,
        )
        .unwrap();
        assert_eq!(config.theme.style, Style::Dark);
        let tokens = &config.theme.tokens;
        assert_eq!(tokens["function"]["bold"].as_bool(), Some(true));
        // Tokens given are in place of the default's, not over them.
        assert!(tokens.get("*.mutable").is_none());
        let rust = config.languages["rust"].tokens.as_ref().unwrap();
        assert_eq!(rust["macro"]["italic"].as_bool(), Some(true));
        let servers = config.language_servers();
        assert_eq!(servers["python"], [server(&[&["pylsp"]])]);
        assert_eq!(servers["markdown"], Vec::new());
        // Other languages keep their servers.
        assert_eq!(servers["go"], [server(&[&["gopls"]])]);
        assert!(parse(r#"theme.style = "dim""#).is_err());
    }

    #[test]
    fn reads_settings() {
        let config = parse(
            r#"
                servers.rust-analyzer.settings.rust-analyzer.check.command = "clippy"
                servers.nixd.settings.nixd.formatting.command = ["nixfmt"]
            "#,
        )
        .unwrap();
        let rust = &config.settings(&["rust-analyzer"]).unwrap()["rust-analyzer"];
        assert_eq!(rust["check"]["command"], "clippy");
        assert_eq!(
            config
                .settings(&["nixd", "--semantic-tokens=true"])
                .unwrap()["nixd"]["formatting"]["command"][0],
            "nixfmt"
        );
    }

    #[test]
    fn servers_format_html_css_and_json() {
        let config = parse(
            "
                servers.taplo.initialization = { x = 1 }
                servers.vscode-html-language-server.settings.html.format.wrapLineLength = 100
            ",
        )
        .unwrap();
        for program in ["vscode-html-language-server", "vscode-css-language-server"] {
            assert_eq!(
                config.initialization(&[program, "--stdio"]).unwrap()["provideFormatter"],
                true
            );
        }
        // An option given leaves the others.
        let json = parse("servers.vscode-json-language-server.initialization.x = 1").unwrap();
        let json = json
            .initialization(&["vscode-json-language-server", "--stdio"])
            .unwrap();
        assert_eq!(
            (&json["provideFormatter"], &json["x"]),
            (&true.into(), &1.into())
        );
        // As is its command line.
        let taplo = &["taplo", "lsp", "stdio"];
        assert_eq!(config.initialization(taplo).unwrap()["x"], 1);
        assert!(config.initialization(&["pylsp"]).is_none());
        let html = config.settings(&["vscode-html-language-server", "--stdio"]);
        assert_eq!(html.unwrap()["html"]["format"]["wrapLineLength"], 100);
    }

    #[test]
    fn servers_format_and_pick_things_out() {
        let config =
            parse("servers.nil.settings.nil.formatting.command = [\"alejandra\"]").unwrap();
        let settings = |command: &[&str]| config.settings(command).unwrap();
        // One given in place of a default's formatter.
        assert_eq!(
            settings(&["nil"])["nil"]["formatting"]["command"],
            serde_json::json!(["alejandra"])
        );
        assert_eq!(
            settings(&["yaml-language-server", "--stdio"])["yaml"]["format"]["enable"],
            true
        );
        let initialization = |command: &[&str]| config.initialization(command).unwrap();
        assert_eq!(initialization(&["gopls"])["semanticTokens"], true);
        assert_eq!(
            initialization(&["neocmakelsp", "stdio"])["semantic_token"],
            true
        );
        assert_eq!(initialization(&["solargraph", "stdio"])["formatting"], true);
        let defaults = parse("").unwrap();
        assert_eq!(
            defaults.language_servers()["nix"],
            [server(&[&["nixd", "--semantic-tokens=true"], &["nil"]])]
        );
        assert_eq!(
            defaults.settings(&["nil"]).unwrap()["nil"]["formatting"]["command"],
            serde_json::json!(["nixfmt"])
        );
    }

    #[test]
    fn languages_choose_servers_by_name() {
        let config = parse(
            r#"
                languages.python.servers = [["ty", "pylsp"], "ruff"]
                languages.ini.servers = ["ini-ls"]
                servers.ini-ls.command = { executable = ["ini-ls", "ini-lsp"], arguments = ["--stdio"] }
            "#,
        )
        .unwrap();
        let servers = config.language_servers();
        assert_eq!(
            servers["python"],
            [
                server(&[&["ty", "server"], &["pylsp"]]),
                server(&[&["ruff", "server"]])
            ]
        );
        assert_eq!(
            servers["ini"],
            [server(&[&["ini-ls", "--stdio"], &["ini-lsp", "--stdio"]])]
        );
        for wrong in [
            "[]",
            r#"["ruff", "server"]"#,
            r#""ruff""#,
            "{ executable = [] }",
            r#"{ executable = "" }"#,
            r#"{ executable = ["ruff", ""] }"#,
            r#"{ executable = ["ruff"], arguments = "server" }"#,
            r#"{ program = "ruff" }"#,
        ] {
            assert!(
                parse(&format!("servers.ruff.command = {wrong}")).is_err(),
                "{wrong}"
            );
        }
        assert!(parse("languages.python.servers = \"ruff\"").is_err());
        assert!(parse("[linters]").is_err());
    }

    #[test]
    fn a_command_s_executable_and_arguments_are_given_alone() {
        let config = parse(
            r#"
                servers.tsc.command.executable = "tsgo"
                servers.ruff.command.arguments = ["server", "--preview"]
                servers.nixd.command.executable = ["/opt/nixd/bin/nixd", "nixd"]
                servers.pylsp.command.arguments = ["-v"]
                servers.ty.command = { executable = "/opt/ty" }
            "#,
        )
        .unwrap();
        let commands = |name: &str| server_of(&config, name);
        // The executable given keeps the default's arguments.
        assert_eq!(commands("tsc"), server(&[&["tsgo", "--lsp", "--stdio"]]));
        assert_eq!(
            commands("nixd"),
            server(&[
                &["/opt/nixd/bin/nixd", "--semantic-tokens=true"],
                &["nixd", "--semantic-tokens=true"]
            ])
        );
        // As do arguments given the default's executable.
        assert_eq!(
            commands("ruff"),
            server(&[&["ruff", "server", "--preview"]])
        );
        // A server with none is run by its name.
        assert_eq!(commands("pylsp"), server(&[&["pylsp", "-v"]]));
        // A command given as a table keeps the default's arguments too.
        assert_eq!(commands("ty"), server(&[&["/opt/ty", "server"]]));
        // Its settings are found by what runs it now.
        let tsgo = parse(
            r#"
                servers.tsc.command.executable = "tsgo"
                servers.tsc.initialization.x = 1
            "#,
        )
        .unwrap();
        let initialization = tsgo.initialization(&["tsgo", "--lsp", "--stdio"]);
        assert_eq!(initialization.unwrap()["x"], 1);
        assert!(tsgo.initialization(&["tsc", "--lsp", "--stdio"]).is_none());
        // Each of a list of executables is given the arguments.
        let defaults = parse("").unwrap();
        assert_eq!(
            server_of(&defaults, "haskell-language-server"),
            server(&[
                &["haskell-language-server-wrapper", "--lsp"],
                &["haskell-language-server", "--lsp"]
            ])
        );
    }

    #[test]
    fn entries_are_given_over_the_defaults() {
        let config = parse(
            r#"
                theme.colors.hover = "red"
                theme.colors.diff.added = "green"
                servers.gopls.settings = {}
            "#,
        )
        .unwrap();
        let colors = &config.theme.colors;
        assert!(colors.hover.is_some() && colors.diff.added.is_some());
        assert!(colors.diff.rule.is_none());
        assert!(config.settings(&["gopls"]).is_some());
        assert_eq!(
            config.initialization(&["gopls"]).unwrap()["semanticTokens"],
            true
        );
        assert_eq!(
            config.language_servers()["rust"],
            [server(&[&["rust-analyzer"]])]
        );
    }

    #[test]
    fn reads_shaded_settings() {
        let config = parse(
            r##"
                theme.scheme = "solarized-light"

                [theme.colors.underlines]
                error = "#ff0000"
                warning = { dark = "yellow" }
                hint = { light = "grey", dark = "rgba(255, 255, 255, 0.5)" }
            "##,
        )
        .unwrap();
        let scheme = config.theme.scheme;
        assert_eq!(scheme, Shaded::One("solarized-light".to_owned()));
        assert_eq!(scheme.get(true), scheme.get(false));
        let underlines = config.theme.colors.underlines;
        assert_eq!(color(underlines.error.as_ref(), false), rgba("red"));
        assert_eq!(color(underlines.error.as_ref(), true), rgba("red"));
        assert_eq!(color(underlines.warning.as_ref(), false), None);
        assert_eq!(color(underlines.warning.as_ref(), true), rgba("yellow"));
        assert_eq!(
            color(underlines.hint.as_ref(), true),
            rgba("rgba(255, 255, 255, 0.5)")
        );
        assert_eq!(underlines.information, None);
        assert_eq!(
            parse("editor.margin = 100").unwrap().editor.margin,
            Some(100)
        );
        let config = parse(r#"theme.scheme = { light = "kate", dark = "oblivion" }"#).unwrap();
        assert_eq!(
            config.theme.scheme,
            Shaded::Each {
                light: Some("kate".to_owned()),
                dark: Some("oblivion".to_owned())
            }
        );
    }

    #[test]
    fn reads_own_colours_and_syntax() {
        let config = parse(
            r#"
                [theme.colors]
                hover = "rgba(0, 0, 0, 0.1)"
                diff.added = { light = "green", dark = "lime" }

                [theme.syntax]
                keyword = { color = { dark = "orange" }, bold = true }
                "rust:attribute" = { background = "blue", underline = true }
            "#,
        )
        .unwrap();
        let colors = &config.theme.colors;
        assert_eq!(color(colors.diff.added.as_ref(), false), rgba("green"));
        assert_eq!(color(colors.diff.added.as_ref(), true), rgba("lime"));
        assert_eq!(color(colors.hover.as_ref(), true), rgba("rgba(0,0,0,0.1)"));
        assert_eq!(color(colors.diff.removed.as_ref(), true), None);
        let keyword = &config.theme.syntax["keyword"];
        assert_eq!(color(keyword.color.as_ref(), true), rgba("orange"));
        assert_eq!(color(keyword.color.as_ref(), false), None);
        assert_eq!((keyword.bold, keyword.italic), (Some(true), None));
        let attribute = &config.theme.syntax["rust:attribute"];
        assert_eq!(
            attribute.background,
            Some(Shaded::One(Color(rgba("blue").unwrap())))
        );
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |toml| parse(toml).unwrap_err();
        assert!(error("editor.wrap = true").contains("unknown field `wrap`"));
        assert!(error("dark = true").contains("unknown field `dark`"));
        assert!(
            error(r#"servers.clangd.command = ["clangd", "--background-index"]"#).starts_with(
                "servers.clangd.command: a command is a table of its executable and arguments, \
                 such as { executable = \"ruff\", arguments = [\"server\"] }, not a command line"
            )
        );
        assert!(
            error(r#"servers.clangd.command.parameters = ["--background-index"]"#)
                .contains("unknown field `parameters`, expected `executable` or `arguments`")
        );
        assert!(error("\neditor.grid =").contains("line 2"));
        assert!(error("theme.scheme = 1").contains("expected a string"));
        assert!(error(r#"theme.scheme = { lite = "kate" }"#).contains("unknown field `lite`"));
        assert!(
            error(r#"theme.colors.underlines.error = "rouge""#).contains("“rouge” is not a color")
        );
        assert!(error(r#"theme.colors.diff.add = "red""#).contains("unknown field `add`"));
        assert!(
            error(r#"theme.syntax.keyword = { light = "red" }"#).contains("unknown field `light`")
        );
        assert!(error("languages.rust.indnet = 2").contains("unknown field `indnet`"));
    }

    #[test]
    fn the_readme_s_example_is_valid() {
        let readme = include_str!("../README.md");
        let example = readme.split("```toml\n").nth(1).unwrap();
        let example = example.split("```").next().unwrap();
        let config = parse(example).unwrap();
        assert_eq!(config.theme.style, Style::Dark);
        assert_eq!(
            config.language_servers()["c"],
            [server(&[&["clangd", "--background-index"], &["ccls"]])]
        );
    }

    #[test]
    fn a_missing_file_is_the_defaults() {
        let dir = std::env::temp_dir().join(format!("craft-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let toml = dir.join("config.toml");
        assert!(super::read(&toml).is_ok());
        std::fs::write(&toml, "theme.style = \"light\"").unwrap();
        assert_eq!(super::read(&toml).unwrap().theme.style, Style::Light);
        std::fs::write(&toml, "theme = 1").unwrap();
        assert!(super::read(&toml).unwrap_err().starts_with("Could not use"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
