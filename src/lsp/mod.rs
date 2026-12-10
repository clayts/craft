//! Language server support: a window runs a server per language, and the
//! language's linters beside it, for its project folder if it shows one, found
//! on the project's `PATH`, and connects each open file to them.

mod actions;
mod client;
mod code;
mod completion;
mod diff;
mod document;
mod environment;
mod markdown;
mod position;
mod semantic;
mod status;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::LazyLock;

use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, Shared};
use gtk::prelude::*;
use gtk::{gio, glib};
use lsp_types::notification::DidChangeWatchedFiles;
use lsp_types::{
    Diagnostic, DiagnosticSeverity, DidChangeWatchedFilesParams, FileChangeType, FileEvent,
    NumberOrString, Uri,
};

pub use actions::{Action, Origin, apply_edits, replace_all};
use client::Client;
pub use document::Document;
use environment::Environment;
pub use markdown::code_spans;
pub use position::Encoding;
use position::Shift;
pub use status::Listener;
use status::Status;

use crate::config;
use crate::editor::Editor;

/// A project's environment, loaded once for all of its servers.
type SharedEnvironment = Shared<LocalBoxFuture<'static, Rc<Environment>>>;

/// A language server: the command lines to try, the first found on the
/// project's `PATH` winning, the `GtkSourceView` languages it serves with the
/// LSP identifier of each, and whether it is a linter.
struct Server {
    commands: &'static [&'static [&'static str]],
    languages: &'static [(&'static str, &'static str)],
    /// Whether it lints, beside the language's server: it finds what else is
    /// wrong, and fixes it, and formats where that server does not. A linter
    /// not found is no error, as it is up to the project to have it.
    lints: bool,
    /// The codes of what a linter finds that the language's server finds
    /// too, which it leaves to the server, while that runs, rather than say
    /// twice.
    duplicates: &'static [&'static str],
}

impl Server {
    /// The name of the server's first program, which stands for the server
    /// until one is found.
    fn name(&self) -> &'static str {
        self.commands[0][0]
    }

    /// Whether the language's server finds `diagnostic` too, as a linter
    /// may know.
    fn duplicates(&self, diagnostic: &Diagnostic) -> bool {
        let code = match &diagnostic.code {
            Some(NumberOrString::String(code)) => code.clone(),
            Some(NumberOrString::Number(code)) => code.to_string(),
            None => return false,
        };
        self.duplicates.contains(&code.as_str())
    }

    /// Says that none of the server's programs is on the PATH.
    fn not_found(&self) -> String {
        let others: Vec<&str> = self.commands[1..]
            .iter()
            .map(|command| command[0])
            .collect();
        match others.as_slice() {
            [] => "Not found on the PATH".to_owned(),
            [other] => format!("Not found on the PATH, nor is {other}"),
            [rest @ .., last] => {
                format!(
                    "Not found on the PATH, nor are {} or {last}",
                    rest.join(", ")
                )
            }
        }
    }
}

/// A server Craft knows of, as [`Server`] says.
const fn known(
    commands: &'static [&'static [&'static str]],
    languages: &'static [(&'static str, &'static str)],
) -> Server {
    Server {
        commands,
        languages,
        lints: false,
        duplicates: &[],
    }
}

/// A linter Craft knows of, as [`Server`] says.
const fn linter(
    commands: &'static [&'static [&'static str]],
    languages: &'static [(&'static str, &'static str)],
    duplicates: &'static [&'static str],
) -> Server {
    Server {
        commands,
        languages,
        lints: true,
        duplicates,
    }
}

/// The linters Craft knows of, which speak LSP. Others are run by servers:
/// bash-language-server runs `shellcheck`, clangd `clang-tidy`, and ruby-lsp
/// `rubocop`, where they are installed, and rust-analyzer clippy, as Craft
/// sets it to.
const LINTERS: &[Server] = &[
    linter(&[&["rumdl", "server"]], &[("markdown", "markdown")], &[]),
    // Python's servers find syntax errors, unused imports and variables,
    // undefined names and redefinitions too.
    linter(
        &[&["ruff", "server"]],
        &[("python3", "python"), ("python", "python")],
        &["invalid-syntax", "F401", "F811", "F821", "F841"],
    ),
    // The servers of its languages find syntax errors too.
    linter(
        &[&["biome", "lsp-proxy"]],
        &[
            ("js", "javascript"),
            ("jsx", "javascriptreact"),
            ("typescript", "typescript"),
            ("typescript-jsx", "typescriptreact"),
            ("json", "json"),
            ("css", "css"),
        ],
        &["parse"],
    ),
    linter(
        &[&["tflint", "--langserver"]],
        &[("terraform", "terraform")],
        &[],
    ),
];

/// The servers Craft knows of.
const KNOWN: &[Server] = &[
    known(&[&["rust-analyzer"]], &[("rust", "rust")]),
    known(
        &[&["clangd"]],
        &[
            ("c", "c"),
            ("chdr", "c"),
            ("cpp", "cpp"),
            ("cpphdr", "cpp"),
            ("objc", "objective-c"),
            ("cuda", "cuda-cpp"),
            ("opencl", "opencl"),
        ],
    ),
    known(&[&["gopls"]], &[("go", "go")]),
    known(
        &[
            &["basedpyright-langserver", "--stdio"],
            &["pyright-langserver", "--stdio"],
            &["pylsp"],
        ],
        &[("python3", "python"), ("python", "python")],
    ),
    known(
        &[&["typescript-language-server", "--stdio"]],
        &[
            ("js", "javascript"),
            ("jsx", "javascriptreact"),
            ("typescript", "typescript"),
            ("typescript-jsx", "typescriptreact"),
        ],
    ),
    known(&[&["nixd"], &["nil"]], &[("nix", "nix")]),
    known(
        &[&["bash-language-server", "start"]],
        &[("sh", "shellscript")],
    ),
    known(&[&["zls"]], &[("zig", "zig")]),
    known(&[&["lua-language-server"]], &[("lua", "lua")]),
    known(&[&["taplo", "lsp", "stdio"]], &[("toml", "toml")]),
    known(
        &[&["vscode-json-language-server", "--stdio"]],
        &[("json", "json")],
    ),
    known(&[&["yaml-language-server", "--stdio"]], &[("yaml", "yaml")]),
    known(
        &[&["vscode-html-language-server", "--stdio"]],
        &[("html", "html")],
    ),
    known(
        &[&["vscode-css-language-server", "--stdio"]],
        &[("css", "css"), ("scss", "scss"), ("less", "less")],
    ),
    known(&[&["marksman", "server"]], &[("markdown", "markdown")]),
    known(&[&["jdtls"]], &[("java", "java")]),
    known(
        &[&["OmniSharp", "--languageserver"], &["csharp-ls"]],
        &[("c-sharp", "csharp")],
    ),
    known(&[&["kotlin-language-server"]], &[("kotlin", "kotlin")]),
    known(&[&["sourcekit-lsp"]], &[("swift", "swift")]),
    known(
        &[&["ruby-lsp"], &["solargraph", "stdio"]],
        &[
            ("ruby", "ruby"),
            ("erb", "erb"),
            ("erb-html", "erb"),
            ("erb-js", "erb"),
        ],
    ),
    known(
        &[
            &["phpactor", "language-server"],
            &["intelephense", "--stdio"],
        ],
        &[("php", "php")],
    ),
    known(
        &[
            &["haskell-language-server-wrapper", "--lsp"],
            &["haskell-language-server", "--lsp"],
        ],
        &[("haskell", "haskell"), ("haskell-literate", "lhaskell")],
    ),
    known(
        &[&["ocamllsp"]],
        &[("ocaml", "ocaml"), ("reasonml", "reason")],
    ),
    known(&[&["dart", "language-server"]], &[("dart", "dart")]),
    known(
        &[&["docker-langserver", "--stdio"]],
        &[("docker", "dockerfile")],
    ),
    known(
        &[&["neocmakelsp", "stdio"], &["cmake-language-server"]],
        &[("cmake", "cmake")],
    ),
    known(&[&["mesonlsp", "--lsp"]], &[("meson", "meson")]),
    known(&[&["texlab"]], &[("latex", "latex"), ("bibtex", "bibtex")]),
    known(&[&["terraform-ls", "serve"]], &[("terraform", "terraform")]),
    known(
        &[&["lemminx"]],
        &[
            ("xml", "xml"),
            ("xslt", "xsl"),
            ("dtd", "dtd"),
            ("docbook", "xml"),
            ("mallard", "xml"),
        ],
    ),
    known(&[&["vala-language-server"]], &[("vala", "vala")]),
    known(&[&["ada_language_server"]], &[("ada", "ada")]),
    known(&[&["astro-ls", "--stdio"]], &[("astro", "astro")]),
    known(
        &[&["autotools-language-server"]],
        &[
            ("makefile", "makefile"),
            ("automake", "automake"),
            ("m4", "m4"),
        ],
    ),
    known(&[&["awk-language-server"]], &[("awk", "awk")]),
    known(
        &[&["blueprint-compiler", "lsp"]],
        &[("blueprint", "blueprint")],
    ),
    known(&[&["cl-lsp"]], &[("commonlisp", "lisp")]),
    known(&[&["serve-d"]], &[("d", "d")]),
    known(&[&["djlsp"]], &[("dtl", "htmldjango")]),
    known(
        &[&["elixir-ls"], &["lexical"], &["nextls", "--stdio"]],
        &[("elixir", "elixir")],
    ),
    known(
        &[&["elp", "server"], &["erlang_ls"]],
        &[("erlang", "erlang")],
    ),
    known(&[&["fsautocomplete"]], &[("fsharp", "fsharp")]),
    known(&[&["fish-lsp", "start"]], &[("fish", "fish")]),
    known(
        &[&["forth-lsp"]],
        &[("forth", "forth"), ("ansforth94", "forth")],
    ),
    known(&[&["fortls"]], &[("fortran", "fortran")]),
    known(&[&["dot-language-server", "--stdio"]], &[("dot", "dot")]),
    known(
        &[&["glsl_analyzer"], &["glslls", "--stdin"]],
        &[("glsl", "glsl")],
    ),
    known(
        &[&["groovy-language-server"]],
        &[("groovy", "groovy"), ("gradle", "groovy")],
    ),
    known(
        &[&[
            "julia",
            "--startup-file=no",
            "--history-file=no",
            "--quiet",
            "-e",
            "using LanguageServer; runserver()",
        ]],
        &[("julia", "julia")],
    ),
    known(
        &[&["lake", "serve"], &["lean", "--server"]],
        &[("lean", "lean")],
    ),
    known(
        &[&["matlab-language-server", "--stdio"]],
        &[("matlab", "matlab")],
    ),
    known(&[&["pasls"]], &[("pascal", "pascal")]),
    known(&[&["perlnavigator", "--stdio"]], &[("perl", "perl")]),
    known(
        &[&[
            "swipl",
            "-g",
            "use_module(library(lsp_server)).",
            "-g",
            "lsp_server:main",
            "-t",
            "halt",
            "--",
            "stdio",
        ]],
        &[("prolog", "prolog")],
    ),
    known(
        &[&["protols"], &["buf", "lsp", "serve"]],
        &[("proto", "proto")],
    ),
    known(
        &[&["puppet-languageserver", "--stdio"]],
        &[("puppet", "puppet")],
    ),
    known(
        &[&["R", "--no-echo", "-e", "languageserver::run()"]],
        &[("r", "r")],
    ),
    known(&[&["esbonio"]], &[("rst", "restructuredtext")]),
    known(&[&["rpm_lsp_server", "--stdio"]], &[("rpmspec", "rpmspec")]),
    known(&[&["metals"]], &[("scala", "scala")]),
    known(
        &[
            &["nomicfoundation-solidity-language-server", "--stdio"],
            &["solc", "--lsp"],
        ],
        &[("solidity", "solidity")],
    ),
    known(
        &[
            &["sqls"],
            &["sql-language-server", "up", "--method", "stdio"],
        ],
        &[("sql", "sql")],
    ),
    known(&[&["millet-ls"]], &[("sml", "sml")]),
    known(
        &[&["verible-verilog-ls"], &["svls"]],
        &[("verilog", "verilog"), ("systemverilog", "systemverilog")],
    ),
    known(&[&["vhdl_ls"]], &[("vhdl", "vhdl")]),
    known(&[&["tclsp"]], &[("tcl", "tcl")]),
    known(
        &[&["twiggy-language-server", "--stdio"]],
        &[("twig", "twig")],
    ),
    known(&[&["yls"]], &[("yara", "yara")]),
];

/// The servers to run: those Craft knows of, but for the languages the
/// configuration gives servers of their own, or none.
static SERVERS: LazyLock<Vec<Server>> = LazyLock::new(|| {
    let config = config::get();
    let mut servers = servers(&config.servers);
    servers.extend(linters(&config.linters));
    servers
});

/// The languages Craft knows of identified as `id`, by either identifier.
fn languages_of(id: &str) -> Vec<(&'static str, &'static str)> {
    let mut languages: Vec<(&'static str, &'static str)> = Vec::new();
    for &language in (KNOWN.iter().chain(LINTERS)).flat_map(|server| server.languages) {
        let (name, known) = language;
        if (name == id || known == id) && !languages.contains(&language) {
            languages.push(language);
        }
    }
    languages
}

/// A command line from the configuration, to last as long as Craft.
fn leaked(command: &[String]) -> &'static [&'static str] {
    (command.iter())
        .map(|word| &*word.clone().leak())
        .collect::<Vec<_>>()
        .leak()
}

/// The servers Craft knows of, with `overrides`: for languages by their LSP
/// or `GtkSourceView` identifiers, a command line to run a server with, or
/// none to run none. Languages given the same command line share a server.
/// What the configuration gives lasts as long as Craft, as servers' commands
/// do.
fn servers(overrides: &BTreeMap<String, Option<Vec<String>>>) -> Vec<Server> {
    let overridden =
        |&(name, id): &(&str, &str)| overrides.contains_key(name) || overrides.contains_key(id);
    let mut servers: Vec<Server> = (KNOWN.iter())
        .map(|server| Server {
            languages: (server.languages.iter().copied())
                .filter(|language| !overridden(language))
                .collect::<Vec<_>>()
                .leak(),
            ..*server
        })
        .collect();
    for (id, command) in overrides {
        let Some(command) = command.as_deref().filter(|command| !command.is_empty()) else {
            continue;
        };
        add(&mut servers, leaked(command), id, false);
    }
    servers
}

/// The linters to run: those Craft knows of, but for the languages the
/// configuration gives linters of their own, or none, with those. Languages
/// given the same command line share a linter.
fn linters(overrides: &BTreeMap<String, Vec<Vec<String>>>) -> Vec<Server> {
    let overridden =
        |&(name, id): &(&str, &str)| overrides.contains_key(name) || overrides.contains_key(id);
    let mut linters: Vec<Server> = (LINTERS.iter())
        .map(|linter| Server {
            languages: (linter.languages.iter().copied())
                .filter(|language| !overridden(language))
                .collect::<Vec<_>>()
                .leak(),
            ..*linter
        })
        .collect();
    for (id, commands) in overrides {
        for command in commands.iter().filter(|command| !command.is_empty()) {
            add(&mut linters, leaked(command), id, true);
        }
    }
    linters
}

/// Adds to `servers` the language identified as `id` as one that `command`
/// serves, or lints if `lints`, the server running it if there is one.
fn add(servers: &mut Vec<Server>, command: &'static [&'static str], id: &str, lints: bool) {
    let mut languages = languages_of(id);
    if languages.is_empty() {
        let id: &'static str = id.to_owned().leak();
        languages.push((id, id));
    }
    if let Some(server) = servers
        .iter_mut()
        .find(|server| server.commands == [command])
    {
        server.languages = [server.languages, &languages].concat().leak();
    } else {
        servers.push(Server {
            commands: vec![command].leak(),
            languages: languages.leak(),
            lints,
            duplicates: &[],
        });
    }
}

/// Whether Craft knows a server or a linter for the language identified as
/// `id`.
fn is_known(id: &str) -> bool {
    (KNOWN.iter().chain(LINTERS))
        .any(|server| server.languages.iter().any(|&(_, known)| known == id))
}

/// What is wrong with the servers and themes the configuration gives for
/// languages: languages that there are none of.
pub fn config_errors() -> impl Iterator<Item = String> {
    let languages = sourceview::LanguageManager::default();
    let config = config::get();
    let ids = (config.servers.keys().map(|id| ("servers", id)))
        .chain(config.linters.keys().map(|id| ("linters", id)))
        .chain(config.themes.keys().map(|id| ("themes", id)));
    ids.filter(move |(_, id)| !is_known(id) && languages.language(id).is_none())
        .map(|(setting, id)| format!("{setting}: there is no language “{id}”"))
}

/// The server for the `GtkSourceView` language `language`, by index, with the
/// language's LSP identifier.
fn server_for(language: &str) -> Option<(usize, &'static str)> {
    serving(language).find(|&(index, _)| !SERVERS[index].lints)
}

/// The linters for the `GtkSourceView` language `language`, by index, with
/// the language's LSP identifier.
fn linters_for(language: &str) -> impl Iterator<Item = (usize, &'static str)> + '_ {
    serving(language).filter(|&(index, _)| SERVERS[index].lints)
}

/// The servers and linters for the `GtkSourceView` language `language`, by
/// index, with the language's LSP identifier.
fn serving(language: &str) -> impl Iterator<Item = (usize, &'static str)> + '_ {
    SERVERS
        .iter()
        .enumerate()
        .filter_map(move |(index, server)| {
            let &(_, id) = server
                .languages
                .iter()
                .find(|&&(name, _)| name == language)?;
            Some((index, id))
        })
}

/// A window's language servers, by server.
#[derive(Default)]
pub struct Servers {
    /// The project folder the servers are for, once the window shows one.
    root: RefCell<Option<gio::File>>,
    clients: RefCell<HashMap<usize, Rc<Client>>>,
    /// The environment servers run in, once one needs it.
    environment: RefCell<Option<SharedEnvironment>>,
    status: Rc<Status>,
}

impl Servers {
    /// Tells `listener` what the servers say from here on: each error of a
    /// server once, until it starts afresh, what each is doing, what each
    /// finds wrong, and the edits each makes of its own accord, such as in
    /// running a command.
    pub fn listen(&self, listener: impl Listener + 'static) {
        self.status.listen(listener);
    }

    /// Runs the servers for the project folder `root`, which the window now
    /// shows, connecting `editors` to them.
    pub fn set_root(&self, root: &gio::File, editors: impl IntoIterator<Item = Editor>) {
        self.shutdown();
        self.root.replace(Some(root.clone()));
        for editor in editors {
            self.attach(&editor);
        }
    }

    /// Connects `editor` to the server for its language, and its linters,
    /// starting them if needed. Its documents, if any, go first, for their
    /// servers to hear them close before others open.
    pub fn attach(&self, editor: &Editor) {
        editor.set_document(None);
        editor.set_linters(Vec::new());
        let Some(name) = editor.language() else {
            return;
        };
        if let Some((index, language)) = server_for(&name)
            && let Some(client) = self.client(index)
        {
            editor.set_document(Some(Document::new(&client, editor, language)));
        }
        let linters = (linters_for(&name))
            .filter_map(|(index, language)| {
                let client = self.client(index)?;
                Some(Document::linting(&client, editor, language))
            })
            .collect();
        editor.set_linters(linters);
    }

    /// The client of the server or linter at `index`, started if need be,
    /// unless it is known to be missing.
    fn client(&self, index: usize) -> Option<Rc<Client>> {
        let server = &SERVERS[index];
        let running = self
            .clients
            .borrow()
            .get(&index)
            .filter(|client| !client.is_stopped())
            .cloned();
        if running.is_some() {
            return running;
        }
        let environment = self.environment();
        // Once the environment is known, a missing server is too.
        if let Some(environment) = environment.peek()
            && environment.find(server.commands).is_none()
        {
            if !server.lints {
                self.status.error(server.name(), &server.not_found());
            }
            return None;
        }
        let root = self.root.borrow().clone();
        let client = Client::start(server, root.as_ref(), environment, Rc::clone(&self.status));
        let stopped = self.clients.borrow_mut().insert(index, Rc::clone(&client));
        // The new server takes over the stopped one's files.
        for document in stopped.iter().flat_map(|stopped| stopped.documents()) {
            if let Some(editor) = document.editor() {
                editor.replace_document(&document, document.reopen(&client, &editor));
            }
        }
        Some(client)
    }

    /// The project's environment, loaded once, or again after failing, in
    /// case the cause has been fixed. Without a project, Craft's own.
    fn environment(&self) -> SharedEnvironment {
        if let Some(environment) = &*self.environment.borrow()
            && !environment
                .peek()
                .is_some_and(|environment| environment.failed)
        {
            return environment.clone();
        }
        let dir = self.root.borrow().as_ref().and_then(FileExt::path);
        let status = Rc::clone(&self.status);
        let environment = async move {
            Rc::new(match dir {
                Some(dir) => {
                    Environment::load(&dir, |program, error| status.error(program, error)).await
                }
                None => Environment::default(),
            })
        }
        .boxed_local()
        .shared();
        self.environment.replace(Some(environment.clone()));
        environment
    }

    /// Tells every server running that the files at `paths` have changed
    /// on disk, or gone, as git can change them, then has each check anew
    /// what it checks as files are saved, such as by running `cargo check`,
    /// as for one of its files that the editor holds as it is on disk.
    pub fn files_changed(&self, paths: &[PathBuf]) {
        let changes: Vec<FileEvent> = (paths.iter())
            .map(|path| FileEvent {
                uri: uri(&gio::File::for_path(path)),
                typ: if path.exists() {
                    FileChangeType::CHANGED
                } else {
                    FileChangeType::DELETED
                },
            })
            .collect();
        for client in self.clients.borrow().values() {
            // Not before it has started, nor once it has stopped.
            if client.is_stopped() || client.capabilities().is_none() {
                continue;
            }
            if !changes.is_empty() {
                client.notify::<DidChangeWatchedFiles>(DidChangeWatchedFilesParams {
                    changes: changes.clone(),
                });
            }
            let saved = (client.documents().into_iter()).find(|document| {
                (document.editor()).is_some_and(|editor| !editor.buffer().is_modified())
            });
            if let Some(document) = saved {
                document.saved();
            }
        }
    }

    /// Shuts every server down, keeping the application running until they
    /// have exited. What they said goes with them.
    pub fn shutdown(&self) {
        self.environment.take();
        self.status.clear();
        for client in self.clients.take().into_values() {
            let hold = gio::Application::default().map(|application| application.hold());
            glib::spawn_future_local(async move {
                client.shutdown().await;
                drop(hold);
            });
        }
    }
}

/// How bad `diagnostic` is: an error, unless the server says otherwise.
pub fn severity(diagnostic: &Diagnostic) -> DiagnosticSeverity {
    diagnostic.severity.unwrap_or(DiagnosticSeverity::ERROR)
}

/// `file`'s URI, as servers take it.
fn uri(file: &gio::File) -> Uri {
    file.uri().parse().expect("GIO produces valid URIs")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overrides(pairs: &[(&str, Option<&[&str]>)]) -> BTreeMap<String, Option<Vec<String>>> {
        (pairs.iter())
            .map(|&(id, command)| {
                let command =
                    command.map(|command| command.iter().map(|&w| w.to_owned()).collect());
                (id.to_owned(), command)
            })
            .collect()
    }

    fn linter_overrides(pairs: &[(&str, &[&[&str]])]) -> BTreeMap<String, Vec<Vec<String>>> {
        (pairs.iter())
            .map(|&(id, commands)| {
                let commands = (commands.iter())
                    .map(|command| command.iter().map(|&w| w.to_owned()).collect())
                    .collect();
                (id.to_owned(), commands)
            })
            .collect()
    }

    /// The server of the `GtkSourceView` language `name` in `servers`.
    fn server<'a>(servers: &'a [Server], name: &str) -> Option<&'a Server> {
        (servers.iter()).find(|server| server.languages.iter().any(|&(own, _)| own == name))
    }

    #[test]
    fn overrides_replace_remove_and_add_servers() {
        let servers = servers(&overrides(&[
            ("python", Some(&["pylsp"])),
            ("markdown", None),
            ("ini", Some(&["ini-ls"])),
        ]));
        for name in ["python3", "python"] {
            assert_eq!(server(&servers, name).unwrap().commands, [&["pylsp"][..]]);
        }
        assert!(server(&servers, "markdown").is_none());
        let ini = server(&servers, "ini").unwrap();
        assert_eq!(ini.languages, [("ini", "ini")]);
        assert_eq!(
            server(&servers, "rust").unwrap().commands,
            [&["rust-analyzer"][..]]
        );
    }

    #[test]
    fn overrides_go_by_either_identifier() {
        let servers = servers(&overrides(&[("sh", Some(&["sh-ls"])), ("chdr", None)]));
        let sh = server(&servers, "sh").unwrap();
        assert_eq!(sh.commands, [&["sh-ls"][..]]);
        assert_eq!(sh.languages, [("sh", "shellscript")]);
        assert!(server(&servers, "chdr").is_none());
        assert_eq!(server(&servers, "c").unwrap().commands, [&["clangd"][..]]);
    }

    #[test]
    fn each_language_has_one_server_with_programs() {
        let mut names: Vec<&str> = (KNOWN.iter())
            .flat_map(|server| server.languages.iter().map(|&(name, _)| name))
            .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        assert!(
            (KNOWN.iter()).all(|server| server.commands.iter().all(|command| !command.is_empty()))
        );
    }

    #[test]
    fn linters_are_known_by_either_identifier_and_none_serve() {
        assert!(is_known("markdown"));
        assert_eq!(
            languages_of("python"),
            [("python3", "python"), ("python", "python")]
        );
        assert!(LINTERS.iter().all(|linter| linter.lints));
        assert!(KNOWN.iter().all(|server| !server.lints));
    }

    #[test]
    fn linters_know_what_servers_find_too() {
        let ruff = LINTERS
            .iter()
            .find(|linter| linter.name() == "ruff")
            .unwrap();
        let found = |code: Option<NumberOrString>| Diagnostic {
            code,
            ..Diagnostic::default()
        };
        assert!(ruff.duplicates(&found(Some(NumberOrString::String("F401".into())))));
        assert!(!ruff.duplicates(&found(Some(NumberOrString::String("E501".into())))));
        assert!(!ruff.duplicates(&found(None)));
        let configured = linters(&linter_overrides(&[("markdown", &[&["md-lint"]])]));
        assert!(
            configured
                .iter()
                .all(|linter| linter.name() != "md-lint" || linter.duplicates.is_empty())
        );
    }

    #[test]
    fn linter_overrides_replace_remove_and_add_linters() {
        let linters = linters(&linter_overrides(&[
            ("python", &[&["pylint-ls"], &["mypy-ls"]]),
            ("markdown", &[]),
            ("ini", &[&["ini-lint"]]),
            ("rust", &[&["pylint-ls"]]),
        ]));
        let linting = |name: &str| -> Vec<&[&str]> {
            (linters.iter())
                .filter(|linter| linter.languages.iter().any(|&(own, _)| own == name))
                .map(|linter| linter.commands[0])
                .collect()
        };
        assert_eq!(linting("python3"), [&["pylint-ls"][..], &["mypy-ls"]]);
        assert_eq!(linting("markdown").len(), 0);
        assert_eq!(linting("ini"), [&["ini-lint"][..]]);
        assert_eq!(linting("rust"), [&["pylint-ls"][..]]);
        assert_eq!(linting("typescript"), [&["biome", "lsp-proxy"][..]]);
        assert!(linters.iter().all(|linter| linter.lints));
        // The language's server is still its server.
        let servers = servers(&BTreeMap::new());
        assert_eq!(
            server(&servers, "markdown").unwrap().commands,
            [&["marksman", "server"][..]]
        );
    }

    #[test]
    fn languages_given_one_command_share_a_server() {
        let clangd: &[&str] = &["clangd", "--background-index"];
        let servers = servers(&overrides(&[("c", Some(clangd)), ("cpp", Some(clangd))]));
        let c = server(&servers, "c").unwrap();
        assert!(std::ptr::eq(c, server(&servers, "cpphdr").unwrap()));
        assert_eq!(
            server(&servers, "objc").unwrap().commands,
            [&["clangd"][..]]
        );
    }
}
