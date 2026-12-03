//! Craft's configuration: `config.json` in its configuration folder,
//! normally `~/.config/craft/config.json`, read as Craft starts.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use gtk::glib;
use serde::Deserialize;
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
pub struct Config {
    /// A dark or light style in place of the system's.
    pub dark: Option<bool>,
    /// Whether text shows over a grid, as on squared paper.
    #[serde(default)]
    pub grid: bool,
    /// Whether saving has the file's language server format it first.
    #[serde(default = "yes")]
    pub format_on_save: bool,
    /// Whether typing a call shows the signature of what is called.
    #[serde(default = "yes")]
    pub signature_help: bool,
    /// The theme, in place of Craft's own, to be read as one.
    pub theme: Option<Box<RawValue>>,
    /// The command line to run a language's server with, or none to run
    /// none, by the language's LSP or `GtkSourceView` identifier.
    #[serde(default)]
    pub servers: BTreeMap<String, Option<Vec<String>>>,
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
}

fn yes() -> bool {
    true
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
    use super::{Config, section};

    fn parse(json: &str) -> Result<Config, String> {
        serde_json::from_str(json).map_err(|err| err.to_string())
    }

    #[test]
    fn everything_is_optional() {
        let config = parse("{}").unwrap();
        assert_eq!(config.dark, None);
        assert!(config.theme.is_none());
        assert!(config.servers.is_empty());
        assert!(config.settings.is_empty());
        assert!(config.format_on_save);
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
                "servers": { "python": ["pylsp"], "markdown": null }
            }"#,
        )
        .unwrap();
        assert_eq!(config.dark, Some(true));
        assert!(config.theme.unwrap().get().contains("function"));
        assert_eq!(config.servers["python"], Some(vec!["pylsp".to_owned()]));
        assert_eq!(config.servers["markdown"], None);
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(
            parse(r#"{ "drak": true }"#)
                .unwrap_err()
                .contains("unknown field `drak`")
        );
        assert!(parse(r#"{ "servers": { "python": "pylsp" } }"#).is_err());
    }
}
