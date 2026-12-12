//! Language server support: a window runs the servers the configuration
//! gives each language, for its project folder if it shows one, found on the
//! project's `PATH`, and connects each open file to its language's. What only
//! one of a file's servers can answer, such as what completes a word, is
//! asked of the first in the configuration's order that says it does it;
//! what they find wrong, and their fixes, come from all.

mod actions;
mod client;
mod code;
mod completion;
mod diff;
mod document;
mod environment;
mod markdown;
mod position;
mod pull;
mod semantic;
mod status;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::LazyLock;

use std::future::Future;

use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, Shared, join_all};
use gtk::prelude::*;
use gtk::{gio, glib};
use lsp_types::notification::{DidChangeWatchedFiles, DidRenameFiles, Notification};
use lsp_types::request::{Request, WillRenameFiles};
use lsp_types::{
    Diagnostic, DiagnosticSeverity, DidChangeWatchedFilesParams, FileChangeType, FileEvent,
    FileRename, RenameFilesParams, Uri, WorkspaceEdit,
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

/// The command lines to run a server with, the first found on the project's
/// `PATH` winning.
type Commands = &'static [&'static [&'static str]];

/// A language server.
struct Server {
    commands: Commands,
    /// When its not being found is an error: where, of one of these lists of
    /// other servers, none is found either. A server the configuration gives
    /// is needed whatever else is found, having an empty list; one of Craft's
    /// defaults, only where it leads a language's servers, with the others.
    needed_unless: Vec<Vec<Commands>>,
}

impl Server {
    /// The name of the server's first program, which stands for the server
    /// until one is found.
    fn name(&self) -> &'static str {
        self.commands[0][0]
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

    /// Whether its not being found in `environment` is an error.
    fn is_needed(&self, environment: &Environment) -> bool {
        (self.needed_unless.iter())
            .any(|others| (others.iter()).all(|others| environment.find(others).is_none()))
    }
}

/// `GtkSourceView`'s identifiers of languages that LSP identifies otherwise,
/// with LSP's.
const LSP_IDS: &[(&str, &str)] = &[
    ("ansforth94", "forth"),
    ("c-sharp", "csharp"),
    ("chdr", "c"),
    ("cpphdr", "cpp"),
    ("cuda", "cuda-cpp"),
    ("docbook", "xml"),
    ("docker", "dockerfile"),
    ("dtl", "htmldjango"),
    ("erb-html", "erb"),
    ("erb-js", "erb"),
    ("gradle", "groovy"),
    ("haskell-literate", "lhaskell"),
    ("js", "javascript"),
    ("jsx", "javascriptreact"),
    ("mallard", "xml"),
    ("objc", "objective-c"),
    ("python3", "python"),
    ("reasonml", "reason"),
    ("rst", "restructuredtext"),
    ("sh", "shellscript"),
    ("typescript-jsx", "typescriptreact"),
    ("xslt", "xsl"),
];

/// The LSP identifier of the `GtkSourceView` language `id`.
pub fn lsp_id(id: &str) -> &str {
    (LSP_IDS.iter())
        .find(|&&(own, _)| own == id)
        .map_or(id, |&(_, lsp)| lsp)
}

/// The servers to run, and which of them for each language.
struct Known {
    servers: Vec<Server>,
    /// By the `GtkSourceView` identifier of each language with servers, its
    /// LSP identifier and its servers, by index, in the order they are asked.
    languages: HashMap<&'static str, (&'static str, Vec<usize>)>,
}

static KNOWN: LazyLock<Known> = LazyLock::new(|| {
    let servers = Box::leak(Box::new(config::get().language_servers()));
    known(servers, &DEFAULT_SERVERS)
});

/// Each language's servers as Craft's defaults give them.
static DEFAULT_SERVERS: LazyLock<BTreeMap<String, Vec<config::Server>>> =
    LazyLock::new(|| config::defaults().language_servers());

/// The servers that `servers` gives languages, by either identifier, and
/// which are Craft's `defaults`. Languages given the same server share it.
fn known(
    servers: &'static BTreeMap<String, Vec<config::Server>>,
    defaults: &BTreeMap<String, Vec<config::Server>>,
) -> Known {
    let mut known = Known {
        servers: Vec::new(),
        languages: HashMap::new(),
    };
    let names = (servers.keys().map(String::as_str)).chain(LSP_IDS.iter().map(|&(name, _)| name));
    for name in names {
        let lsp = lsp_id(name);
        let given = [name, lsp]
            .into_iter()
            .find_map(|key| Some((key, servers.get(key)?)));
        let Some((key, given)) = given else {
            continue;
        };
        let default = defaults.get(key) == Some(given);
        let commands: Vec<Commands> = given.iter().map(leaked).collect();
        let indices = (commands.iter().enumerate())
            .map(|(index, &own)| {
                let needed_unless = match (default, index) {
                    (false, _) => Some(Vec::new()),
                    (true, 0) => Some(commands[1..].to_vec()),
                    (true, _) => None,
                };
                known.add(own, needed_unless)
            })
            .collect();
        known.languages.insert(name, (lsp, indices));
    }
    known
}

impl Known {
    /// The index of the server run with `commands`, added if need be, and
    /// needed unless one of `others` is found, if at all.
    fn add(&mut self, commands: Commands, others: Option<Vec<Commands>>) -> usize {
        let index = (self.servers.iter())
            .position(|server| server.commands == commands)
            .unwrap_or_else(|| {
                self.servers.push(Server {
                    commands,
                    needed_unless: Vec::new(),
                });
                self.servers.len() - 1
            });
        let needed_unless = &mut self.servers[index].needed_unless;
        if let Some(others) = others.filter(|others| !needed_unless.contains(others)) {
            needed_unless.push(others);
        }
        index
    }

    /// The LSP identifier of the `GtkSourceView` language `name`, and its
    /// servers, by index.
    fn serving(&self, name: &str) -> Option<(&'static str, &[usize])> {
        let (lsp, servers) = self.languages.get(name)?;
        Some((lsp, servers))
    }
}

/// A server's command lines, to last as long as Craft.
fn leaked(server: &config::Server) -> Commands {
    (server.0.iter())
        .map(|command| -> &'static [&'static str] {
            (command.iter())
                .map(|word| &*word.clone().leak())
                .collect::<Vec<_>>()
                .leak()
        })
        .collect::<Vec<_>>()
        .leak()
}

/// Whether Craft knows the language identified as `id`, by either
/// identifier, as one with servers by default or as `GtkSourceView` does.
fn is_known(id: &str) -> bool {
    DEFAULT_SERVERS.contains_key(id) || (LSP_IDS.iter()).any(|&(name, lsp)| name == id || lsp == id)
}

/// What is wrong with the languages the configuration gives settings for:
/// those that there are none of.
pub fn config_errors() -> impl Iterator<Item = String> {
    let languages = sourceview::LanguageManager::default();
    (config::get().languages.keys())
        .filter(move |id| !is_known(id) && languages.language(id).is_none())
        .map(|id| format!("languages.{id}: there is no language “{id}”"))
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

    /// Connects `editor` to its language's servers, starting them if needed,
    /// in the order they are to be asked. Its documents,
    /// if any, go first, for their servers to hear them close before others
    /// open.
    pub fn attach(&self, editor: &Editor) {
        editor.set_documents(Vec::new());
        let Some(name) = editor.language() else {
            return;
        };
        let Some((language, servers)) = KNOWN.serving(&name) else {
            return;
        };
        let documents = (servers.iter())
            .filter_map(|&index| Some(Document::new(&self.client(index)?, editor, language)))
            .collect();
        editor.set_documents(documents);
        // Now that each can tell whether it is the one to.
        for document in editor.documents() {
            document.rehighlight();
        }
    }

    /// The client of the server at `index`, started if need be,
    /// unless it is known to be missing.
    fn client(&self, index: usize) -> Option<Rc<Client>> {
        let server = &KNOWN.servers[index];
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
            if server.is_needed(environment) {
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

    /// Whether a server running for the project would update what refers to
    /// the file `file`, or folder if `folder`, such as imports, were it
    /// renamed or moved.
    pub fn update_imports(&self, file: &gio::File, folder: bool) -> bool {
        let uri = uri(file);
        (self.running()).any(|client| client.renames(WillRenameFiles::METHOD, &uri, folder))
    }

    /// The edits that the servers running for the project would have made to
    /// what refers to the file `old`, or folder if `folder`, such as imports,
    /// before it is renamed or moved to `new`, each with the server it comes
    /// from.
    pub fn will_rename(
        &self,
        old: &gio::File,
        new: &gio::File,
        folder: bool,
    ) -> impl Future<Output = Vec<(WorkspaceEdit, Origin)>> + use<> {
        let (params, uri) = renaming(old, new);
        let asking = (self.running())
            .filter(|client| client.renames(WillRenameFiles::METHOD, &uri, folder))
            .map(|client| {
                let params = params.clone();
                async move {
                    let edit = (client.request::<WillRenameFiles>(params).await).ok()??;
                    Some((edit, Origin::new(&client)))
                }
            });
        let asking: Vec<_> = asking.collect();
        async move { join_all(asking).await.into_iter().flatten().collect() }
    }

    /// Tells the servers running for the project that the file `old`, or
    /// folder if `folder`, has been renamed or moved to `new`: those that
    /// would hear of it, and those that watch files, as it is gone from
    /// where it was and is where it is.
    pub fn did_rename(&self, old: &gio::File, new: &gio::File, folder: bool) {
        let (params, uri) = renaming(old, new);
        for client in self.running() {
            if client.renames(DidRenameFiles::METHOD, &uri, folder) {
                client.notify::<DidRenameFiles>(params.clone());
            }
        }
        let paths = [old.path(), new.path()];
        self.files_changed(&paths.into_iter().flatten().collect::<Vec<_>>());
    }

    /// The clients of the servers that are running, having started.
    fn running(&self) -> impl Iterator<Item = Rc<Client>> + use<> {
        let clients = self.clients.borrow();
        let running = (clients.values())
            .filter(|client| !client.is_stopped() && client.capabilities().is_some())
            .cloned();
        running.collect::<Vec<_>>().into_iter()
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

/// What to tell servers of renaming or moving `old` to `new`, and the URI of
/// `old`.
fn renaming(old: &gio::File, new: &gio::File) -> (RenameFilesParams, Uri) {
    let file = FileRename {
        old_uri: old.uri().into(),
        new_uri: new.uri().into(),
    };
    (RenameFilesParams { files: vec![file] }, uri(old))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The servers that `json` gives languages, each by its command line,
    /// over Craft's defaults.
    fn given(json: &str) -> Known {
        let mut servers = DEFAULT_SERVERS.clone();
        let given: BTreeMap<String, Vec<Vec<String>>> = serde_json::from_str(json).unwrap();
        servers.extend((given.into_iter()).map(|(language, commands)| {
            let servers = (commands.into_iter())
                .map(|command| config::Server(vec![command]))
                .collect();
            (language, servers)
        }));
        known(Box::leak(Box::new(servers)), &DEFAULT_SERVERS)
    }

    /// The names of the servers of the `GtkSourceView` language `name`, in
    /// order.
    fn names(known: &Known, name: &str) -> Vec<&'static str> {
        let (_, servers) = known.serving(name).unwrap_or_default();
        (servers.iter())
            .map(|&index| known.servers[index].name())
            .collect()
    }

    #[test]
    fn defaults_serve_languages_by_either_identifier() {
        let known = given("{}");
        for name in ["python3", "python"] {
            assert_eq!(names(&known, name), ["basedpyright-langserver", "ruff"]);
            assert_eq!(known.serving(name).unwrap().0, "python");
        }
        assert_eq!(names(&known, "chdr"), ["clangd"]);
        assert_eq!(known.serving("chdr").unwrap().0, "c");
        assert_eq!(names(&known, "markdown"), ["marksman", "rumdl"]);
        assert!(known.serving("ini").is_none());
    }

    #[test]
    fn given_servers_replace_the_defaults() {
        let known = given(r#"{ "python": [["pylsp"]], "markdown": [], "ini": [["ini-ls"]] }"#);
        assert_eq!(names(&known, "python3"), ["pylsp"]);
        assert_eq!(names(&known, "markdown"), Vec::<&str>::new());
        assert_eq!(names(&known, "ini"), ["ini-ls"]);
        assert_eq!(known.serving("ini").unwrap().0, "ini");
        assert_eq!(names(&known, "rust"), ["rust-analyzer"]);
    }

    #[test]
    fn sourceviews_identifier_goes_before_lsps() {
        let known = given(r#"{ "sh": [["sh-ls"]], "chdr": [] }"#);
        assert_eq!(names(&known, "sh"), ["sh-ls"]);
        assert_eq!(known.serving("sh").unwrap().0, "shellscript");
        assert_eq!(names(&known, "chdr"), Vec::<&str>::new());
        assert_eq!(names(&known, "c"), ["clangd"]);
    }

    #[test]
    fn languages_given_one_server_share_it() {
        let known = given(
            r#"{ "c": [["clangd", "--background-index"]], "cpp": [["clangd", "--background-index"]] }"#,
        );
        let index = |name| known.serving(name).unwrap().1[0];
        assert_eq!(index("c"), index("cpphdr"));
        assert_ne!(index("c"), index("objc"));
        assert_eq!(index("css"), index("scss"));
    }

    #[test]
    fn defaults_are_needed_where_they_lead_and_given_ones_always() {
        let known = given(r#"{ "python": [["pylsp"], ["ruff", "server"]] }"#);
        let needed = |name: &str, at: usize| {
            let index = known.serving(name).unwrap().1[at];
            &known.servers[index].needed_unless
        };
        assert_eq!(needed("python3", 0), &[Vec::<Commands>::new()]);
        assert_eq!(needed("python", 1), &[Vec::<Commands>::new()]);
        assert_eq!(
            needed("markdown", 0),
            &[vec![&[&["rumdl", "server"][..]][..]]]
        );
        assert_eq!(needed("markdown", 1), &Vec::<Vec<Commands>>::new());
        assert_eq!(needed("rust", 0), &[Vec::<Commands>::new()]);
        assert_eq!(needed("html", 1), &Vec::<Vec<Commands>>::new());
    }

    #[test]
    fn identifiers_map_onto_defaults() {
        for &(name, lsp) in LSP_IDS {
            assert!(DEFAULT_SERVERS.contains_key(lsp), "{name}");
            assert_eq!(lsp_id(name), lsp);
        }
        assert_eq!(lsp_id("rust"), "rust");
        assert!(is_known("javascriptreact") && is_known("jsx") && !is_known("ini"));
    }
}
