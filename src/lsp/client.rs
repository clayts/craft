//! A language server process and the JSON-RPC connection to it.
//!
//! Blocking pipe I/O runs on a reader and a writer thread per server. Messages
//! reach the main thread through a channel, where they are parsed into their
//! types and dispatched, so the interface never waits on a server.

use std::cell::{Cell, Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures_channel::{mpsc as async_mpsc, oneshot};
use futures_util::StreamExt;
use futures_util::future::LocalBoxFuture;
use gtk::prelude::*;
use gtk::{gio, glib};
use lsp_types::notification::{self, Notification};
use lsp_types::request::{self, Request};
use lsp_types::{
    ClientCapabilities, ClientInfo, CodeActionCapabilityResolveSupport,
    CodeActionClientCapabilities, CodeActionKind, CodeActionKindLiteralSupport,
    CodeActionLiteralSupport, CompletionClientCapabilities, CompletionItemCapability,
    CompletionItemCapabilityResolveSupport, ConfigurationParams, Diagnostic,
    DiagnosticClientCapabilities, DiagnosticWorkspaceClientCapabilities,
    DocumentLinkClientCapabilities, DynamicRegistrationClientCapabilities,
    FileOperationPatternKind, FileOperationRegistrationOptions, GeneralClientCapabilities,
    GotoCapability, HoverClientCapabilities, InitializeParams,
    LinkedEditingRangeClientCapabilities, MarkupKind, MessageType, NumberOrString,
    ParameterInformationSettings, PositionEncodingKind, ProgressParams, ProgressParamsValue,
    PublishDiagnosticsClientCapabilities, PublishDiagnosticsParams, RegistrationParams,
    RenameClientCapabilities, ResourceOperationKind, SelectionRangeClientCapabilities,
    SemanticTokenModifier, SemanticTokenType, SemanticTokensClientCapabilities,
    SemanticTokensClientCapabilitiesRequests, SemanticTokensFullOptions,
    SemanticTokensWorkspaceClientCapabilities, ServerCapabilities, ShowMessageParams,
    SignatureHelpClientCapabilities, SignatureInformationSettings, TextDocumentClientCapabilities,
    TextDocumentSyncClientCapabilities, TokenFormat, UnregistrationParams, Uri,
    WindowClientCapabilities, WorkDoneProgress, WorkspaceClientCapabilities, WorkspaceEdit,
    WorkspaceEditClientCapabilities, WorkspaceFileOperationsClientCapabilities, WorkspaceFolder,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::actions::Origin;
use super::document::{Document, Given};
use super::environment::Environment;
use super::status::{Busy, Status};
use super::{Encoding, Server, SharedEnvironment};
use crate::config;
use crate::ui::display_name;

/// How long a server must have run for a crash to be worth a restart, rather
/// than a sign that it will crash again.
const MIN_UPTIME_FOR_RESTART: Duration = Duration::from_secs(30);

/// How long a server gets to shut down before it is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// The kinds of token that servers can mark out for semantic highlighting.
/// Servers can add their own, and the theme can style any.
const TOKEN_TYPES: [SemanticTokenType; 23] = [
    SemanticTokenType::NAMESPACE,
    SemanticTokenType::TYPE,
    SemanticTokenType::CLASS,
    SemanticTokenType::ENUM,
    SemanticTokenType::INTERFACE,
    SemanticTokenType::STRUCT,
    SemanticTokenType::TYPE_PARAMETER,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::VARIABLE,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::ENUM_MEMBER,
    SemanticTokenType::EVENT,
    SemanticTokenType::FUNCTION,
    SemanticTokenType::METHOD,
    SemanticTokenType::MACRO,
    SemanticTokenType::KEYWORD,
    SemanticTokenType::MODIFIER,
    SemanticTokenType::COMMENT,
    SemanticTokenType::STRING,
    SemanticTokenType::NUMBER,
    SemanticTokenType::REGEXP,
    SemanticTokenType::OPERATOR,
    SemanticTokenType::DECORATOR,
];

const TOKEN_MODIFIERS: [SemanticTokenModifier; 10] = [
    SemanticTokenModifier::DECLARATION,
    SemanticTokenModifier::DEFINITION,
    SemanticTokenModifier::READONLY,
    SemanticTokenModifier::STATIC,
    SemanticTokenModifier::DEPRECATED,
    SemanticTokenModifier::ABSTRACT,
    SemanticTokenModifier::ASYNC,
    SemanticTokenModifier::MODIFICATION,
    SemanticTokenModifier::DOCUMENTATION,
    SemanticTokenModifier::DEFAULT_LIBRARY,
];

pub(super) struct Client {
    server: &'static Server,
    /// The project folder, if the server is for one.
    root: Option<gio::File>,
    status: Rc<Status>,
    /// The server's command line and environment, once found.
    launch: RefCell<Option<Launch>>,
    state: RefCell<State>,
    connection: RefCell<Option<Connection>>,
    /// Open documents by URI, which the server's notifications refer to.
    documents: RefCell<HashMap<String, Weak<Document>>>,
    /// The server's work in progress, by its token, showing in the status.
    works: RefCell<HashMap<NumberOrString, Busy>>,
    /// The files the server finds something wrong in, by URI, with how it
    /// gave what it found, to be cleared should it stop.
    diagnosed: RefCell<HashSet<(String, Given)>>,
    /// Counts connections, telling a server from the one it restarts as.
    connections: Cell<u64>,
    /// The last request's ID, never reused, so that a request of a connection
    /// gone is not taken for one of the next.
    last_id: Cell<i32>,
    /// Whether the status counts the server running, to be told as it stops.
    counted: Cell<bool>,
    /// What the server has taken on since it started, as it may say.
    registrations: RefCell<Vec<Registration>>,
    /// Counts changes to the server's capabilities, by its starting or
    /// registering, for documents to know when theirs have changed.
    generation: Cell<u64>,
}

struct Launch {
    program: PathBuf,
    command: &'static [&'static str],
    environment: Rc<Environment>,
}

enum State {
    Starting,
    /// With the capabilities it started with.
    Running(Rc<ServerCapabilities>),
    /// Stopped, or shutting down.
    Stopped,
}

struct Connection {
    /// Which of the client's connections it is.
    serial: u64,
    child: Child,
    outgoing: mpsc::Sender<Vec<u8>>,
    pending: HashMap<i32, oneshot::Sender<Response>>,
    started: Instant,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Both are no-ops for a process that has already been reaped.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

type Response = Result<Box<RawValue>, ResponseError>;

#[derive(Debug)]
pub(super) enum Error {
    Disconnected,
    Server(ResponseError),
    Invalid(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("the language server stopped"),
            Self::Server(err) => f.write_str(&err.message),
            Self::Invalid(err) => write!(f, "invalid response: {err}"),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ResponseError {
    code: i64,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<serde_json::Value>,
}

impl ResponseError {
    /// Whether the server would have the request made again, as it could
    /// not answer it for now: the text changed as it worked, or it cancelled
    /// the request, unless it says not to ask again.
    pub(super) fn asks_again(&self) -> bool {
        const CONTENT_MODIFIED: i64 = -32801;
        const SERVER_CANCELLED: i64 = -32802;
        let retrigger = || {
            (self.data.as_ref())
                .and_then(|data| data.get("retriggerRequest"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
        };
        self.code == CONTENT_MODIFIED || (self.code == SERVER_CANCELLED && retrigger())
    }
}

/// A message from a server, parsed no further than its envelope.
#[derive(Deserialize)]
struct Incoming {
    id: Option<NumberOrString>,
    method: Option<String>,
    params: Option<Box<RawValue>>,
    result: Option<Box<RawValue>>,
    error: Option<ResponseError>,
}

#[derive(Serialize)]
struct Outgoing<'a, T> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<NumberOrString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<&'a str>,
    #[serde(flatten)]
    body: Body<T>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Body<T> {
    Params(T),
    Result(T),
    Error(ResponseError),
}

impl Client {
    /// Starts `server` for the project folder `root`, or for files on their
    /// own, in `environment` once it is loaded, telling `status` of what
    /// becomes of it, what it says, and its work.
    pub(super) fn start(
        server: &'static Server,
        root: Option<&gio::File>,
        environment: SharedEnvironment,
        status: Rc<Status>,
    ) -> Rc<Self> {
        let client = Rc::new(Self {
            server,
            root: root.cloned(),
            status,
            launch: RefCell::default(),
            state: RefCell::new(State::Starting),
            connection: RefCell::default(),
            documents: RefCell::default(),
            works: RefCell::default(),
            diagnosed: RefCell::default(),
            connections: Cell::default(),
            last_id: Cell::default(),
            counted: Cell::default(),
            registrations: RefCell::default(),
            generation: Cell::default(),
        });
        glib::spawn_future_local(Rc::clone(&client).launch(environment));
        client
    }

    async fn launch(self: Rc<Self>, environment: SharedEnvironment) {
        let environment = environment.await;
        // Shut down while the environment loaded.
        if !matches!(*self.state.borrow(), State::Starting) {
            return;
        }
        let Some((program, command)) = environment.find(self.server.commands) else {
            if self.server.is_needed(&environment) {
                self.status.error(self.name(), &self.server.not_found());
            }
            self.state.replace(State::Stopped);
            return;
        };
        self.launch.replace(Some(Launch {
            program,
            command,
            environment,
        }));
        self.connect();
    }

    fn name(&self) -> &'static str {
        self.command()[0]
    }

    /// The command line the server was launched with, or else its first.
    fn command(&self) -> &'static [&'static str] {
        self.launch
            .borrow()
            .as_ref()
            .map_or(self.server.commands[0], |launch| launch.command)
    }

    /// Which connection to the server this is, if it is connected.
    fn serial(&self) -> Option<u64> {
        (self.connection.borrow().as_ref()).map(|connection| connection.serial)
    }

    pub(super) fn is_stopped(&self) -> bool {
        matches!(*self.state.borrow(), State::Stopped)
    }

    /// The server's capabilities, while it is running, as it started with
    /// them: documents' may have grown since, as
    /// [`capabilities_for`](Self::capabilities_for) says.
    pub(super) fn capabilities(&self) -> Option<Ref<'_, ServerCapabilities>> {
        Ref::filter_map(self.state.borrow(), |state| match state {
            State::Running(capabilities) => Some(&**capabilities),
            _ => None,
        })
        .ok()
    }

    /// The server's capabilities for the document at `uri`, in the LSP
    /// language `language`, while it is running: those it started with, and
    /// those it has since registered for the document.
    pub(super) fn capabilities_for(
        &self,
        language: &str,
        uri: &Uri,
    ) -> Option<Rc<ServerCapabilities>> {
        let State::Running(started) = &*self.state.borrow() else {
            return None;
        };
        let registrations = self.registrations.borrow();
        let mut registered = (registrations.iter())
            .filter(|registration| registration.is_for(language, uri))
            .peekable();
        if registered.peek().is_none() {
            return Some(Rc::clone(started));
        }
        let mut capabilities = ServerCapabilities::clone(started);
        for registration in registered {
            registration.extend(&mut capabilities);
        }
        Some(Rc::new(capabilities))
    }

    /// Whether the server, while it is running, takes part in renaming or
    /// moving the file at `uri`, or folder if `folder`, as it started saying
    /// or has since registered: in `workspace/willRenameFiles`, giving edits
    /// to make first, such as to imports, or `workspace/didRenameFiles`,
    /// hearing of it after, as `method` says.
    pub(super) fn renames(&self, method: &str, uri: &Uri, folder: bool) -> bool {
        let State::Running(started) = &*self.state.borrow() else {
            return false;
        };
        let operations = (started.workspace.as_ref()).and_then(|workspace| {
            let operations = workspace.file_operations.as_ref()?;
            match method {
                request::WillRenameFiles::METHOD => operations.will_rename.clone(),
                notification::DidRenameFiles::METHOD => operations.did_rename.clone(),
                _ => None,
            }
        });
        let registrations = self.registrations.borrow();
        let registered = (registrations.iter())
            .filter(|registration| registration.method == method)
            .filter_map(|registration| {
                FileOperationRegistrationOptions::deserialize(&registration.options).ok()
            });
        let path = gio::File::for_uri(uri.as_str()).path();
        let path = path.as_ref().map(|path| path.to_string_lossy());
        (operations.into_iter().chain(registered))
            .any(|options| covers(&options, uri, path.as_deref(), folder))
    }

    /// Counts changes to the server's capabilities, for what keeps those of
    /// [`capabilities_for`](Self::capabilities_for) to know when they are no
    /// longer current.
    pub(super) fn generation(&self) -> u64 {
        self.generation.get()
    }

    /// Notes that the server's capabilities have changed.
    fn changed(&self) {
        self.generation.set(self.generation.get() + 1);
    }

    pub(super) fn encoding(&self) -> Encoding {
        self.capabilities().map_or(Encoding::Utf16, |capabilities| {
            Encoding::new(capabilities.position_encoding.as_ref())
        })
    }

    pub(super) fn documents(&self) -> Vec<Rc<Document>> {
        self.documents
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// Tracks `document`, which is opened on the server once it is running.
    pub(super) fn add(&self, uri: &Uri, document: &Rc<Document>) {
        self.documents
            .borrow_mut()
            .insert(uri.as_str().to_owned(), Rc::downgrade(document));
        if self.capabilities().is_some() {
            document.open();
        }
    }

    /// The open document at `uri`, if any.
    pub(super) fn document(&self, uri: &Uri) -> Option<Rc<Document>> {
        // Servers may escape URIs differently; GIO's form is the key.
        let uri = gio::File::for_uri(uri.as_str()).uri();
        (self.documents.borrow().get(uri.as_str())).and_then(Weak::upgrade)
    }

    /// Stops tracking `document`, at `uri`, unless another has taken its
    /// place there.
    pub(super) fn remove(&self, uri: &Uri, document: &Document) {
        let mut documents = self.documents.borrow_mut();
        if (documents.get(uri.as_str())).is_some_and(|own| std::ptr::eq(own.as_ptr(), document)) {
            documents.remove(uri.as_str());
        }
    }

    /// Starts the server process and initializes it, or the next of its
    /// command lines found if it cannot, or reports why not.
    fn connect(self: &Rc<Self>) {
        if let Err(err) = self.spawn() {
            if self.try_next() {
                self.connect();
                return;
            }
            let failed = format!("Could not start: {err}");
            self.status.error(self.name(), &failed);
            self.state.replace(State::Stopped);
            return;
        }
        self.state.replace(State::Starting);
        let starting = self.status.busy(self.name(), "Starting");
        glib::spawn_future_local(Rc::clone(self).initialize(starting));
    }

    fn spawn(self: &Rc<Self>) -> io::Result<()> {
        let mut command = {
            let launch = self.launch.borrow();
            let launch = launch.as_ref().expect("servers launch before connecting");
            let mut command = Command::new(&launch.program);
            command
                .args(&launch.command[1..])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            launch.environment.apply(&mut command);
            command
        };
        // Without a project, in an empty folder, as servers such as
        // rust-analyzer look for one in their working folder instead.
        let dir = match self.root.as_ref().and_then(gio::File::path) {
            Some(dir) => dir,
            None => empty_dir()?,
        };
        command.current_dir(dir);
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (outgoing, outbox) = mpsc::channel();
        let (inbox, mut incoming) = async_mpsc::unbounded();
        // Owning the process, this kills it if a thread fails to start, which
        // ends the other.
        self.connections.set(self.connections.get() + 1);
        let connection = Connection {
            serial: self.connections.get(),
            child,
            outgoing,
            pending: HashMap::new(),
            started: Instant::now(),
        };
        let thread = |role| std::thread::Builder::new().name(format!("{} {role}", self.name()));
        thread("writer").spawn(move || write_messages(stdin, outbox))?;
        thread("reader").spawn(move || read_messages(stdout, &inbox))?;
        self.connection.replace(Some(connection));

        let client = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Some(message) = incoming.next().await {
                let Some(client) = client.upgrade() else {
                    return;
                };
                client.dispatch(message);
            }
            if let Some(client) = client.upgrade() {
                client.disconnected();
            }
        });
        Ok(())
    }

    /// Initializes the server, which is `starting` until it has answered.
    async fn initialize(self: Rc<Self>, starting: Busy) {
        match self
            .request::<request::Initialize>(self.initialize_params())
            .await
        {
            // Unless shut down while the answer came.
            Ok(result) if matches!(*self.state.borrow(), State::Starting) => {
                self.notify::<notification::Initialized>(lsp_types::InitializedParams {});
                // For servers that wait to be told their settings, rather
                // than ask, even with none given, as Twiggy does before it
                // formats or completes much.
                let settings = config::get().settings(self.command()).cloned();
                self.notify::<notification::DidChangeConfiguration>(
                    lsp_types::DidChangeConfigurationParams {
                        settings: settings.unwrap_or_else(|| serde_json::json!({})),
                    },
                );
                self.state
                    .replace(State::Running(Rc::new(result.capabilities)));
                self.changed();
                self.status.started(self.name());
                self.counted.set(true);
                for document in self.documents() {
                    document.open();
                }
            }
            Ok(_) | Err(Error::Disconnected) => {}
            // Ended, it is handled as having exited as it started.
            Err(_) if self.next_command().is_some() => {
                if let Some(connection) = self.connection.borrow_mut().as_mut() {
                    let _ = connection.child.kill();
                }
            }
            Err(err) => {
                let failed = format!("Failed to start: {err}");
                self.status.error(self.name(), &failed);
                self.stop();
            }
        }
        drop(starting);
    }

    /// Moves on from the command line the server was launched with, as it
    /// failed to start, to the next of the server's found, if there is one,
    /// as a program can be other than the server: an older version, or one
    /// without what serves the language.
    fn try_next(&self) -> bool {
        let Some((program, command)) = self.next_command() else {
            return false;
        };
        if let Some(launch) = self.launch.borrow_mut().as_mut() {
            launch.program = program;
            launch.command = command;
        }
        true
    }

    /// The next of the server's command lines found after the one it was
    /// launched with, with its program's path.
    fn next_command(&self) -> Option<(PathBuf, &'static [&'static str])> {
        let launch = self.launch.borrow();
        let launch = launch.as_ref()?;
        let commands = self.server.commands;
        let at = (commands.iter()).position(|&command| std::ptr::eq(command, launch.command))?;
        launch.environment.find(&commands[at + 1..])
    }

    #[expect(deprecated, reason = "some servers read `root_uri` alone")]
    fn initialize_params(&self) -> InitializeParams {
        let folder = self.workspace_folder();
        let text_document = text_document_capabilities();
        InitializeParams {
            process_id: Some(std::process::id()),
            root_uri: folder.as_ref().map(|folder| folder.uri.clone()),
            workspace_folders: folder.map(|folder| vec![folder]),
            capabilities: ClientCapabilities {
                general: Some(GeneralClientCapabilities {
                    position_encodings: Some(vec![
                        PositionEncodingKind::UTF8,
                        PositionEncodingKind::UTF16,
                    ]),
                    ..Default::default()
                }),
                text_document: Some(text_document),
                workspace: Some(WorkspaceClientCapabilities {
                    workspace_folders: Some(true),
                    configuration: Some(true),
                    apply_edit: Some(true),
                    workspace_edit: Some(WorkspaceEditClientCapabilities {
                        document_changes: Some(true),
                        resource_operations: Some(vec![
                            ResourceOperationKind::Create,
                            ResourceOperationKind::Rename,
                            ResourceOperationKind::Delete,
                        ]),
                        ..Default::default()
                    }),
                    semantic_tokens: Some(SemanticTokensWorkspaceClientCapabilities {
                        refresh_support: Some(true),
                    }),
                    diagnostic: Some(DiagnosticWorkspaceClientCapabilities {
                        refresh_support: Some(true),
                    }),
                    file_operations: Some(WorkspaceFileOperationsClientCapabilities {
                        dynamic_registration: Some(true),
                        will_rename: Some(true),
                        did_rename: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                window: Some(WindowClientCapabilities {
                    work_done_progress: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            },
            client_info: Some(ClientInfo {
                name: "Craft".to_owned(),
                version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            }),
            initialization_options: config::get().initialization(self.command()).cloned(),
            ..Default::default()
        }
    }

    fn workspace_folder(&self) -> Option<WorkspaceFolder> {
        self.root.as_ref().map(|root| WorkspaceFolder {
            uri: super::uri(root),
            name: display_name(root),
        })
    }

    /// Sends a request and waits for its response, telling of the server's
    /// failing to answer it. Dropping the future cancels the request.
    pub(super) async fn request<R: Request>(&self, params: R::Params) -> Result<R::Result, Error>
    where
        R::Result: DeserializeOwned,
    {
        let result = self.ask::<R>(params).await;
        if let Some(failure) = failure::<R, _>(&result) {
            self.status.error(self.name(), &failure);
        }
        result
    }

    /// Sends a request about the text of the file at `uri`, as
    /// [`Self::request`] does, telling of the server's failing to answer it
    /// until that text changes, as it was about the text before.
    pub(super) async fn request_about<R: Request>(
        &self,
        uri: &Uri,
        params: R::Params,
    ) -> Result<R::Result, Error>
    where
        R::Result: DeserializeOwned,
    {
        let result = self.ask::<R>(params).await;
        if let Some(failure) = failure::<R, _>(&result) {
            self.status.error_about(self.name(), &failure, uri);
        }
        result
    }

    /// Forgets the server's failures about the text of the file at `uri`, as
    /// it has changed, or the file is closed.
    pub(super) fn text_changed(&self, uri: &Uri) {
        self.status.changed(self.name(), uri);
    }

    /// Sends a request and waits for its response, as [`Self::request`], but
    /// leaves telling of the server's failing to answer it to the caller.
    pub(super) async fn ask<R: Request>(&self, params: R::Params) -> Result<R::Result, Error>
    where
        R::Result: DeserializeOwned,
    {
        let (sender, response) = oneshot::channel();
        let id = self.last_id.get() + 1;
        self.last_id.set(id);
        (self.connection.borrow_mut().as_mut())
            .ok_or(Error::Disconnected)?
            .pending
            .insert(id, sender);
        let _pending = Pending { client: self, id };
        self.send(
            NumberOrString::Number(id).into(),
            Some(R::METHOD),
            Body::Params(params),
        );
        let result = response.await.map_err(|_| Error::Disconnected)?;
        let result = result.map_err(Error::Server)?;
        serde_json::from_str(result.get()).map_err(Error::Invalid)
    }

    pub(super) fn notify<N: Notification>(&self, params: N::Params) {
        self.send(None, Some(N::METHOD), Body::Params(params));
    }

    fn send<T: Serialize>(&self, id: Option<NumberOrString>, method: Option<&str>, body: Body<T>) {
        if let Some(connection) = &*self.connection.borrow() {
            let message = Outgoing {
                jsonrpc: "2.0",
                id,
                method,
                body,
            };
            let bytes = serde_json::to_vec(&message).expect("messages serialize");
            // Fails only once the writer has stopped, as the reader soon will.
            let _ = connection.outgoing.send(bytes);
        }
    }

    fn dispatch(self: &Rc<Self>, message: Incoming) {
        match (message.id, message.method) {
            (Some(id), Some(method)) => self.answer(id, &method, message.params.as_deref()),
            (None, Some(method)) => self.handle(&method, message.params.as_deref()),
            (Some(NumberOrString::Number(id)), None) => {
                let sender = self
                    .connection
                    .borrow_mut()
                    .as_mut()
                    .and_then(|connection| connection.pending.remove(&id));
                if let Some(sender) = sender {
                    let _ = sender.send(match message.error {
                        Some(error) => Err(error),
                        None => Ok(message.result.unwrap_or_else(|| RawValue::NULL.to_owned())),
                    });
                }
            }
            _ => {}
        }
    }

    /// Answers a request from the server.
    fn answer(self: &Rc<Self>, id: NumberOrString, method: &str, params: Option<&RawValue>) {
        let id = Some(id);
        match method {
            request::WorkspaceConfiguration::METHOD => {
                // What the configuration sets in each section asked for, or
                // else empty settings rather than none, on which some
                // servers, such as the CSS one and nixd, fail.
                let items = parse::<ConfigurationParams>(params).map_or_else(Vec::new, |p| p.items);
                let settings = config::get().settings(self.command());
                let empty = serde_json::Value::Object(serde_json::Map::new());
                let answers: Vec<&serde_json::Value> = (items.iter())
                    .map(|item| {
                        settings
                            .and_then(|settings| config::section(settings, item.section.as_deref()))
                            .unwrap_or(&empty)
                    })
                    .collect();
                self.send(id, None, Body::Result(answers));
            }
            // Such as in running a code action's command. The answer waits
            // until the edit is made, as the server may count on it.
            request::ApplyWorkspaceEdit::METHOD => {
                let editing = parse::<lsp_types::ApplyWorkspaceEditParams>(params)
                    .map(|params| self.edit(params.edit));
                let (client, serial) = (Rc::downgrade(self), self.serial());
                glib::spawn_future_local(async move {
                    let result = match editing {
                        Some(editing) => editing.await,
                        None => Err("the edit is not valid".to_owned()),
                    };
                    // Unless the server has since stopped, never to hear.
                    let Some(client) = client.upgrade().filter(|client| client.serial() == serial)
                    else {
                        return;
                    };
                    let response = lsp_types::ApplyWorkspaceEditResponse {
                        applied: result.is_ok(),
                        failure_reason: result.err(),
                        failed_change: None,
                    };
                    client.send(id, None, Body::Result(response));
                });
            }
            request::WorkspaceFoldersRequest::METHOD => {
                let folders = self.workspace_folder().map(|folder| [folder]);
                self.send(id, None, Body::Result(folders));
            }
            // Such as once the server has loaded the project.
            request::SemanticTokensRefresh::METHOD => {
                self.send(id, None, Body::Result(()));
                for document in self.documents() {
                    document.rehighlight();
                }
            }
            request::RegisterCapability::METHOD => {
                if let Some(params) = parse::<RegistrationParams>(params) {
                    self.register(params.registrations);
                }
                self.send(id, None, Body::Result(()));
            }
            request::UnregisterCapability::METHOD => {
                if let Some(params) = parse::<UnregistrationParams>(params) {
                    let pulled = (params.unregisterations.iter())
                        .any(|gone| gone.method == request::DocumentDiagnosticRequest::METHOD);
                    let ids: HashSet<String> = (params.unregisterations.into_iter())
                        .map(|gone| gone.id)
                        .collect();
                    self.unregister(|registration| ids.contains(&registration.id));
                    // As the server may no longer give diagnostics on request.
                    if pulled {
                        for document in self.documents() {
                            document.pull();
                        }
                    }
                }
                self.send(id, None, Body::Result(()));
            }
            // Such as once the server has loaded the project, or the files
            // that its documents depend on have changed.
            request::WorkspaceDiagnosticRefresh::METHOD => {
                self.send(id, None, Body::Result(()));
                for document in self.documents() {
                    document.pull();
                }
            }
            // Accepted, though nothing comes of them.
            request::WorkDoneProgressCreate::METHOD
            | request::ShowMessageRequest::METHOD
            | request::InlayHintRefreshRequest::METHOD
            | request::InlineValueRefreshRequest::METHOD
            | request::CodeLensRefresh::METHOD => self.send(id, None, Body::Result(())),
            _ => self.send::<()>(
                id,
                None,
                Body::Error(ResponseError {
                    code: -32601,
                    message: format!("{method} is not supported"),
                    data: None,
                }),
            ),
        }
    }

    /// Takes up what the server has taken on, in place of anything it took
    /// on before under the same IDs.
    fn register(&self, registrations: Vec<lsp_types::Registration>) {
        let registrations: Vec<Registration> =
            registrations.into_iter().map(Registration::new).collect();
        let ids: HashSet<&str> = (registrations.iter())
            .map(|registration| registration.id.as_str())
            .collect();
        self.unregister(|registration| ids.contains(registration.id.as_str()));
        let highlights = (registrations.iter()).any(Registration::highlights);
        let pulls = (registrations.iter())
            .any(|registration| registration.method == request::DocumentDiagnosticRequest::METHOD);
        self.registrations.borrow_mut().extend(registrations);
        self.changed();
        // As the server may only now give tokens, or diagnostics on request.
        for document in self.documents() {
            if highlights {
                document.rehighlight();
            }
            if pulls {
                document.pull();
            }
        }
    }

    /// Forgets what the server has taken on that `gone` picks out.
    fn unregister(&self, gone: impl Fn(&Registration) -> bool) {
        let mut registrations = self.registrations.borrow_mut();
        let before = registrations.len();
        registrations.retain(|registration| !gone(registration));
        if registrations.len() != before {
            drop(registrations);
            self.changed();
        }
    }

    fn handle(&self, method: &str, params: Option<&RawValue>) {
        match method {
            notification::PublishDiagnostics::METHOD => {
                if let Some(params) = parse(params) {
                    self.publish(params);
                }
            }
            // Both carry a type and a message, such as failing to load the
            // project, which leaves the server running but of little use.
            // Only errors are told.
            notification::ShowMessage::METHOD | notification::LogMessage::METHOD => {
                if let Some(params) = parse::<ShowMessageParams>(params)
                    && params.typ == MessageType::ERROR
                {
                    self.status.error(self.name(), &params.message);
                }
            }
            notification::Progress::METHOD => {
                if let Some(params) = parse(params) {
                    self.progress(params);
                }
            }
            _ => {}
        }
    }

    /// Follows the server's report on its work.
    fn progress(&self, params: ProgressParams) {
        let ProgressParamsValue::WorkDone(progress) = params.value;
        let mut works = self.works.borrow_mut();
        match progress {
            WorkDoneProgress::Begin(begin) => {
                let work = self.status.busy(self.name(), &begin.title);
                work.report(begin.message.as_deref(), begin.percentage);
                works.insert(params.token, work);
            }
            WorkDoneProgress::Report(report) => {
                if let Some(work) = works.get(&params.token) {
                    work.report(report.message.as_deref(), report.percentage);
                }
            }
            WorkDoneProgress::End(_) => {
                works.remove(&params.token);
            }
        }
    }

    fn publish(&self, params: PublishDiagnosticsParams) {
        self.diagnosed(
            &params.uri,
            params.version,
            params.diagnostics,
            Given::Published,
        );
    }

    /// Shows `diagnostics`, which the server found in the file at `uri`, in
    /// its version `version`, if it says, `given` one way, and says whether
    /// they show on the file's document, if open.
    pub(super) fn diagnosed(
        &self,
        uri: &Uri,
        version: Option<i32>,
        diagnostics: Vec<Diagnostic>,
        given: Given,
    ) -> bool {
        // Shutting down, its diagnostics already cleared.
        if self.is_stopped() {
            return false;
        }
        // Servers may escape URIs differently; GIO's form is the key.
        let file = gio::File::for_uri(uri.as_str());
        let key = (file.uri().to_string(), given);
        let mut diagnosed = self.diagnosed.borrow_mut();
        let told = if diagnostics.is_empty() {
            diagnosed.remove(&key)
        } else {
            diagnosed.insert(key);
            true
        };
        drop(diagnosed);
        if told {
            let encoding = self.encoding();
            (self.status).diagnosed(&self.source(given), &file, &diagnostics, encoding);
        }
        (self.document(uri))
            .is_some_and(|document| document.set_diagnostics(given, version, diagnostics))
    }

    /// What the status knows diagnostics given one way by: the server's name,
    /// told apart for each way.
    fn source(&self, given: Given) -> String {
        match given {
            Given::Published => self.name().to_owned(),
            Given::Pulled => format!("{} (pulled)", self.name()),
        }
    }

    /// Has the window make the server's `edit`, the future failing with the
    /// reason if it cannot.
    pub(super) fn edit(
        self: &Rc<Self>,
        edit: WorkspaceEdit,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        self.status.edit(edit, Origin::new(self))
    }

    /// Handles the server's exit: if it exited as it started, starting the
    /// next of its command lines found, if any, or else restarting it if it
    /// had been running long enough to have probably crashed on something
    /// passing.
    fn disconnected(self: &Rc<Self>) {
        let starting = matches!(*self.state.borrow(), State::Starting);
        let started = self.disconnect();
        if self.is_stopped() {
            return;
        }
        let restarts = (starting && self.try_next())
            || started.is_some_and(|started| started.elapsed() >= MIN_UPTIME_FOR_RESTART);
        if restarts {
            self.connect();
        } else {
            self.status.error(self.name(), "Stopped unexpectedly");
            self.state.replace(State::Stopped);
        }
    }

    fn stop(&self) {
        self.state.replace(State::Stopped);
        self.disconnect();
    }

    /// Ends the connection, killing the server if it is still running, and
    /// forgets what the server had: the documents, what it took on, its work
    /// in progress, and what it found wrong, and that it ran. Returns when
    /// the connection began.
    fn disconnect(&self) -> Option<Instant> {
        // Dropping the connection reaps the process and fails pending requests.
        let started = self.connection.take().map(|connection| connection.started);
        self.registrations.take();
        self.changed();
        for document in self.documents() {
            document.closed();
        }
        self.works.take();
        self.clear_diagnosed();
        if self.counted.take() {
            self.status.stopped();
        }
        started
    }

    /// Clears what the server found wrong from the status.
    fn clear_diagnosed(&self) {
        let encoding = self.encoding();
        for (uri, given) in self.diagnosed.take() {
            let file = gio::File::for_uri(&uri);
            (self.status).diagnosed(&self.source(given), &file, &[], encoding);
        }
    }

    /// Asks the server to exit, killing it if it does not in time.
    pub(super) async fn shutdown(self: Rc<Self>) {
        let running = self.capabilities().is_some();
        self.state.replace(State::Stopped);
        // Now rather than once it exits, by when a server taking over under
        // the same name may have published its own.
        self.clear_diagnosed();
        if running {
            let shutdown = self.request::<request::Shutdown>(());
            if let Ok(Ok(())) = glib::future_with_timeout(SHUTDOWN_GRACE, shutdown).await {
                self.notify::<notification::Exit>(());
                let deadline = Instant::now() + SHUTDOWN_GRACE;
                while Instant::now() < deadline && self.has_exited() == Some(false) {
                    glib::timeout_future(Duration::from_millis(20)).await;
                }
            }
        }
        self.stop();
    }

    fn has_exited(&self) -> Option<bool> {
        let mut connection = self.connection.borrow_mut();
        Some(matches!(
            connection.as_mut()?.child.try_wait(),
            Ok(Some(_)) | Err(_)
        ))
    }
}

/// Something a server has taken on since it started, such as formatting.
struct Registration {
    id: String,
    method: String,
    /// The documents it is for, or all the server has, if it does not say.
    selector: Option<Vec<Filter>>,
    /// Its options, but for the documents.
    options: serde_json::Value,
}

/// Documents that something a server takes on is for.
#[derive(Deserialize)]
struct Filter {
    language: Option<String>,
    scheme: Option<String>,
    pattern: Option<Pattern>,
    /// Cells of notebooks, rather than documents, if it says.
    notebook: Option<serde_json::Value>,
}

/// A glob that files' paths match, on its own or within a folder.
#[derive(Deserialize)]
#[serde(untagged)]
enum Pattern {
    Glob(String),
    #[serde(rename_all = "camelCase")]
    Relative {
        base_uri: serde_json::Value,
        pattern: String,
    },
}

impl Registration {
    fn new(registration: lsp_types::Registration) -> Self {
        let mut options = registration.register_options.unwrap_or_default();
        let selector = (options.as_object_mut())
            .and_then(|options| options.remove("documentSelector"))
            .and_then(|selector| serde_json::from_value(selector).ok());
        if options.is_null() {
            options = serde_json::Value::Object(serde_json::Map::new());
        }
        Self {
            id: registration.id,
            method: registration.method,
            selector,
            options,
        }
    }

    /// Whether it is for the document at `uri`, in the LSP language
    /// `language`.
    fn is_for(&self, language: &str, uri: &Uri) -> bool {
        self.selector
            .as_ref()
            .is_none_or(|filters| (filters.iter()).any(|filter| filter.is_for(language, uri)))
    }

    /// Whether it is for semantic tokens, which documents can show only once
    /// the server has given their legend.
    fn highlights(&self) -> bool {
        self.method == request::SemanticTokensFullRequest::METHOD.trim_end_matches("/full")
    }

    /// Adds it to `capabilities`, in place of what they had for its method,
    /// if Craft makes use of it, and its options are as the method's are.
    fn extend(&self, capabilities: &mut ServerCapabilities) {
        let options = &self.options;
        match self.method.as_str() {
            request::Formatting::METHOD => {
                set(&mut capabilities.document_formatting_provider, options);
            }
            request::RangeFormatting::METHOD => {
                set(
                    &mut capabilities.document_range_formatting_provider,
                    options,
                );
            }
            request::DocumentHighlightRequest::METHOD => {
                set(&mut capabilities.document_highlight_provider, options);
            }
            request::DocumentLinkRequest::METHOD => {
                set(&mut capabilities.document_link_provider, options);
            }
            request::SelectionRangeRequest::METHOD => {
                set(&mut capabilities.selection_range_provider, options);
            }
            request::LinkedEditingRange::METHOD => {
                set(&mut capabilities.linked_editing_range_provider, options);
            }
            request::GotoTypeDefinition::METHOD => {
                set(&mut capabilities.type_definition_provider, options);
            }
            request::GotoImplementation::METHOD => {
                set(&mut capabilities.implementation_provider, options);
            }
            request::CodeActionRequest::METHOD => {
                set(&mut capabilities.code_action_provider, options);
            }
            request::Completion::METHOD => set(&mut capabilities.completion_provider, options),
            request::HoverRequest::METHOD => set(&mut capabilities.hover_provider, options),
            request::SignatureHelpRequest::METHOD => {
                set(&mut capabilities.signature_help_provider, options);
            }
            request::GotoDefinition::METHOD => set(&mut capabilities.definition_provider, options),
            request::References::METHOD => set(&mut capabilities.references_provider, options),
            request::Rename::METHOD => set(&mut capabilities.rename_provider, options),
            request::DocumentDiagnosticRequest::METHOD => {
                set(&mut capabilities.diagnostic_provider, options);
            }
            _ if self.highlights() => set(&mut capabilities.semantic_tokens_provider, options),
            _ => {}
        }
    }
}

/// Sets `capability` to `options`, if they are what it takes.
fn set<T: DeserializeOwned>(capability: &mut Option<T>, options: &serde_json::Value) {
    if let Ok(options) = T::deserialize(options) {
        *capability = Some(options);
    }
}

impl Filter {
    fn is_for(&self, language: &str, uri: &Uri) -> bool {
        let path = || gio::File::for_uri(uri.as_str()).path();
        self.notebook.is_none()
            && (self.language.as_deref()).is_none_or(|own| own == language)
            && (self.scheme.as_deref())
                .is_none_or(|own| uri.scheme().is_some_and(|scheme| scheme.as_str() == own))
            && self.pattern.as_ref().is_none_or(|pattern| {
                path().is_some_and(|path| pattern.matches(&path.to_string_lossy()))
            })
    }
}

impl Pattern {
    /// Whether the file at `path` matches: its whole path, or, for a glob of
    /// no folders, its name.
    fn matches(&self, path: &str) -> bool {
        let pattern = match self {
            Self::Glob(pattern) => pattern,
            Self::Relative { base_uri, pattern } => {
                // The folder, as a URI or a workspace folder.
                let base = (base_uri.as_str())
                    .or_else(|| base_uri.get("uri")?.as_str())
                    .and_then(|base| gio::File::for_uri(base).path());
                let Some(base) = base else {
                    return false;
                };
                let base = base.to_string_lossy();
                return (path.strip_prefix(base.trim_end_matches('/')))
                    .and_then(|path| path.strip_prefix('/'))
                    .is_some_and(|path| glob(pattern, path));
            }
        };
        glob(pattern, path)
            || (!pattern.contains('/')
                && (path.rsplit('/').next()).is_some_and(|name| glob(pattern, name)))
    }
}

/// Whether the file at `uri`, whose path is `path`, or folder if `folder`,
/// is among those `options` are for.
fn covers(
    options: &FileOperationRegistrationOptions,
    uri: &Uri,
    path: Option<&str>,
    folder: bool,
) -> bool {
    let Some(path) = path else {
        return false;
    };
    (options.filters.iter()).any(|filter| {
        let pattern = &filter.pattern;
        let kind = if folder {
            FileOperationPatternKind::Folder
        } else {
            FileOperationPatternKind::File
        };
        let ignore_case = (pattern.options.as_ref()).and_then(|options| options.ignore_case);
        let matches = if ignore_case == Some(true) {
            Pattern::Glob(pattern.glob.to_lowercase()).matches(&path.to_lowercase())
        } else {
            Pattern::Glob(pattern.glob.clone()).matches(path)
        };
        (filter.scheme.as_deref())
            .is_none_or(|own| uri.scheme().is_some_and(|scheme| scheme.as_str() == own))
            && pattern.matches.as_ref().is_none_or(|own| *own == kind)
            && matches
    })
}

/// Whether `path` matches the glob `pattern`, in which `*` stands for any
/// characters within a folder's name or a file's, `**` for any folders,
/// `?` for any character, `{a,b}` for either, and `[ab]` for one of those,
/// or `[!ab]` one not.
fn glob(pattern: &str, path: &str) -> bool {
    let path: Vec<char> = path.chars().collect();
    expand(pattern).iter().any(|pattern| {
        let pattern: Vec<char> = pattern.chars().collect();
        matches(&pattern, &path)
    })
}

/// The globs that `pattern` stands for, its braces' alternatives each taken.
fn expand(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let (mut depth, mut close, mut commas) = (0, None, Vec::new());
    for (at, c) in pattern[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + at);
                    break;
                }
            }
            ',' if depth == 1 => commas.push(open + at),
            _ => {}
        }
    }
    let Some(close) = close else {
        return vec![pattern.to_owned()];
    };
    let bounds = std::iter::once(open).chain(commas).chain([close]);
    let bounds: Vec<usize> = bounds.collect();
    (bounds.windows(2))
        .flat_map(|pair| {
            let rest = format!(
                "{}{}{}",
                &pattern[..open],
                &pattern[pair[0] + 1..pair[1]],
                &pattern[close + 1..]
            );
            expand(&rest)
        })
        .collect()
}

/// Whether `path` matches `pattern`, a glob without braces.
fn matches(pattern: &[char], path: &[char]) -> bool {
    match pattern {
        [] => path.is_empty(),
        // Folders, `**/` none at all, or else any characters.
        ['*', '*', '/', rest @ ..] => (0..=path.len())
            .filter(|&at| at == 0 || path[at - 1] == '/')
            .any(|at| matches(rest, &path[at..])),
        ['*', '*', rest @ ..] => (0..=path.len()).any(|at| matches(rest, &path[at..])),
        ['*', rest @ ..] => (0..=path.len())
            .take_while(|&at| at == 0 || path[at - 1] != '/')
            .any(|at| matches(rest, &path[at..])),
        ['?', rest @ ..] => path.first().is_some_and(|&c| c != '/') && matches(rest, &path[1..]),
        // A class, which ends at a `]` after its first character.
        ['[', class @ ..] if (1..class.len()).any(|at| class[at] == ']') => {
            let end = (1..class.len())
                .find(|&at| class[at] == ']')
                .unwrap_or_default();
            let (mut set, rest) = (&class[..end], &class[end + 1..]);
            let negated = matches!(set, ['!' | '^', ..]);
            if negated {
                set = &set[1..];
            }
            let Some(&c) = path.first().filter(|&&c| c != '/') else {
                return false;
            };
            let (mut within, mut at) = (false, 0);
            while at < set.len() {
                if at + 2 < set.len() && set[at + 1] == '-' {
                    within |= (set[at]..=set[at + 2]).contains(&c);
                    at += 3;
                } else {
                    within |= set[at] == c;
                    at += 1;
                }
            }
            within != negated && matches(rest, &path[1..])
        }
        [c, rest @ ..] => path.first() == Some(c) && matches(rest, &path[1..]),
    }
}

/// Removes a request from the pending ones when its future completes or is
/// dropped, telling the server in the latter case.
struct Pending<'a> {
    client: &'a Client,
    id: i32,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let unanswered = self
            .client
            .connection
            .borrow_mut()
            .as_mut()
            .and_then(|connection| connection.pending.remove(&self.id))
            .is_some();
        if unanswered {
            self.client
                .notify::<notification::Cancel>(lsp_types::CancelParams {
                    id: NumberOrString::Number(self.id),
                });
        }
    }
}

/// A folder of Craft's own for servers to run in, holding no project: empty,
/// and kept so, being read-only.
fn empty_dir() -> io::Result<PathBuf> {
    let dir = glib::user_runtime_dir().join("craft");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500))?;
    Ok(dir)
}

/// What to tell of the server's failing to answer the request `R`, as it
/// came to `result`, if anything.
fn failure<R: Request, T>(result: &Result<T, Error>) -> Option<String> {
    match result {
        Err(Error::Server(err)) if !is_routine(err.code) => {
            Some(format!("{} failed: {}", R::METHOD, err.message))
        }
        Err(Error::Invalid(err)) => Some(format!("{} gave an invalid answer: {err}", R::METHOD)),
        _ => None,
    }
}

/// Whether a server's error `code` says only that a request came to nothing
/// as a matter of course: that it was cancelled, by either side, or is moot
/// now that the text has changed, or that the server does not do what it
/// asks, as Craft asks some servers regardless.
fn is_routine(code: i64) -> bool {
    matches!(code, -32800 | -32801 | -32802 | -32601)
}

/// What Craft takes of requests about documents, much of which servers may
/// take on only once started.
fn text_document_capabilities() -> TextDocumentClientCapabilities {
    // What servers may take on once started, rather than declare as they
    // start, as Biome and Ruff do some of what they do, or as some do only
    // once their settings say to.
    let dynamic = Some(true);
    TextDocumentClientCapabilities {
        synchronization: Some(TextDocumentSyncClientCapabilities {
            did_save: Some(true),
            ..Default::default()
        }),
        publish_diagnostics: Some(PublishDiagnosticsClientCapabilities {
            version_support: Some(true),
            ..Default::default()
        }),
        diagnostic: Some(DiagnosticClientCapabilities {
            dynamic_registration: dynamic,
            related_document_support: Some(true),
        }),
        completion: Some(CompletionClientCapabilities {
            dynamic_registration: dynamic,
            completion_item: Some(CompletionItemCapability {
                snippet_support: Some(true),
                documentation_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
                // Imports are costly to find for every item.
                resolve_support: Some(CompletionItemCapabilityResolveSupport {
                    properties: vec!["additionalTextEdits".to_owned()],
                }),
                ..Default::default()
            }),
            context_support: Some(true),
            ..Default::default()
        }),
        hover: Some(HoverClientCapabilities {
            dynamic_registration: dynamic,
            content_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
        }),
        code_action: Some(code_action_capabilities()),
        formatting: Some(DynamicRegistrationClientCapabilities {
            dynamic_registration: dynamic,
        }),
        range_formatting: Some(DynamicRegistrationClientCapabilities {
            dynamic_registration: dynamic,
        }),
        document_highlight: Some(DynamicRegistrationClientCapabilities {
            dynamic_registration: dynamic,
        }),
        document_link: Some(DocumentLinkClientCapabilities {
            dynamic_registration: dynamic,
            tooltip_support: Some(false),
        }),
        selection_range: Some(SelectionRangeClientCapabilities {
            dynamic_registration: dynamic,
        }),
        linked_editing_range: Some(LinkedEditingRangeClientCapabilities {
            dynamic_registration: dynamic,
        }),
        rename: Some(RenameClientCapabilities {
            dynamic_registration: dynamic,
            prepare_support: Some(true),
            ..Default::default()
        }),
        signature_help: Some(signature_help_capabilities()),
        definition: Some(GotoCapability {
            dynamic_registration: dynamic,
            link_support: Some(true),
        }),
        type_definition: Some(GotoCapability {
            dynamic_registration: dynamic,
            link_support: Some(true),
        }),
        implementation: Some(GotoCapability {
            dynamic_registration: dynamic,
            link_support: Some(true),
        }),
        references: Some(DynamicRegistrationClientCapabilities {
            dynamic_registration: dynamic,
        }),
        semantic_tokens: Some(SemanticTokensClientCapabilities {
            dynamic_registration: dynamic,
            requests: SemanticTokensClientCapabilitiesRequests {
                range: Some(false),
                full: Some(SemanticTokensFullOptions::Delta { delta: Some(true) }),
            },
            token_types: TOKEN_TYPES.to_vec(),
            token_modifiers: TOKEN_MODIFIERS.to_vec(),
            formats: vec![TokenFormat::RELATIVE],
            overlapping_token_support: Some(false),
            multiline_token_support: Some(false),
            // Syntax highlighting stays, and tokens the theme leaves be
            // keep its colors.
            augments_syntax_tokens: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// What Craft takes of signature help: plain documentation, and parameters
/// by their places in signatures.
fn signature_help_capabilities() -> SignatureHelpClientCapabilities {
    SignatureHelpClientCapabilities {
        dynamic_registration: Some(true),
        signature_information: Some(SignatureInformationSettings {
            documentation_format: Some(vec![MarkupKind::PlainText]),
            parameter_information: Some(ParameterInformationSettings {
                label_offset_support: Some(true),
            }),
            active_parameter_support: Some(true),
        }),
        context_support: Some(true),
    }
}

/// What Craft takes of code actions: actions, rather than bare commands, of
/// any kind, with their edits left out until one is chosen.
fn code_action_capabilities() -> CodeActionClientCapabilities {
    CodeActionClientCapabilities {
        dynamic_registration: Some(true),
        // Servers may offer other kinds too.
        code_action_literal_support: Some(CodeActionLiteralSupport {
            code_action_kind: CodeActionKindLiteralSupport {
                value_set: [
                    CodeActionKind::EMPTY,
                    CodeActionKind::QUICKFIX,
                    CodeActionKind::REFACTOR,
                    CodeActionKind::REFACTOR_EXTRACT,
                    CodeActionKind::REFACTOR_INLINE,
                    CodeActionKind::REFACTOR_REWRITE,
                    CodeActionKind::SOURCE,
                    CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                ]
                .map(|kind| kind.as_str().to_owned())
                .to_vec(),
            },
        }),
        is_preferred_support: Some(true),
        disabled_support: Some(true),
        data_support: Some(true),
        resolve_support: Some(CodeActionCapabilityResolveSupport {
            properties: vec!["edit".to_owned()],
        }),
        ..Default::default()
    }
}

fn parse<T: DeserializeOwned>(params: Option<&RawValue>) -> Option<T> {
    serde_json::from_str(params.unwrap_or(RawValue::NULL).get()).ok()
}

fn write_messages(stdin: ChildStdin, outbox: mpsc::Receiver<Vec<u8>>) {
    let mut stdin = BufWriter::new(stdin);
    for message in outbox {
        let written = write!(stdin, "Content-Length: {}\r\n\r\n", message.len())
            .and_then(|()| stdin.write_all(&message))
            .and_then(|()| stdin.flush());
        if written.is_err() {
            return;
        }
    }
}

fn read_messages(stdout: ChildStdout, inbox: &async_mpsc::UnboundedSender<Incoming>) {
    let mut stdout = BufReader::new(stdout);
    while let Ok(Some(body)) = read_message(&mut stdout) {
        // A message nothing could make sense of is passed over.
        if let Ok(message) = serde_json::from_slice(&body)
            && inbox.unbounded_send(message).is_err()
        {
            return;
        }
    }
}

/// Reads the body of the next message, or `None` at the end of the stream.
fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse().map_err(io::Error::other)?);
        }
    }
    let length: u64 = length.ok_or_else(|| io::Error::other("message without Content-Length"))?;
    // As it comes, so that a length beyond what comes takes no memory.
    let mut body = Vec::new();
    reader.take(length).read_to_end(&mut body)?;
    if body.len() as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration(method: &str, options: serde_json::Value) -> Registration {
        Registration::new(lsp_types::Registration {
            id: "1".to_owned(),
            method: method.to_owned(),
            register_options: Some(options),
        })
    }

    fn uri(uri: &str) -> Uri {
        uri.parse().unwrap()
    }

    #[test]
    fn matches_globs() {
        assert!(glob("**/*.py", "/home/a/b.py"));
        assert!(glob("**/*.py", "b.py"));
        assert!(!glob("**/*.py", "/home/a/b.pyi"));
        assert!(glob("/home/**/b.py", "/home/b.py"));
        assert!(glob("/home/**/b.py", "/home/a/c/b.py"));
        assert!(!glob("/home/*.py", "/home/a/b.py"));
        assert!(glob("/home/*/b.py", "/home/a/b.py"));
        assert!(glob("*.{js,ts}", "a.ts"));
        assert!(glob("*.{js,{c,m}ts}", "a.mts"));
        assert!(!glob("*.{js,ts}", "a.css"));
        assert!(glob("?.rs", "a.rs"));
        assert!(!glob("?.rs", "ab.rs"));
        assert!(glob("[a-c]x[!y]", "bxz"));
        assert!(!glob("[a-c]x[!y]", "bxy"));
        assert!(!glob("[a-c]x", "-x"));
        assert!(glob("a[b", "a[b"));
        assert!(glob("**", "/any/thing"));
    }

    #[test]
    fn registrations_are_for_the_documents_they_select() {
        let file = uri("file:///home/a/b.py");
        let all = registration(request::Formatting::METHOD, serde_json::Value::Null);
        assert!(all.is_for("python", &file));
        let by_language = registration(
            request::Formatting::METHOD,
            serde_json::json!({ "documentSelector": [
                { "language": "markdown" },
                { "language": "python", "scheme": "file" },
            ] }),
        );
        assert!(by_language.is_for("python", &file));
        assert!(!by_language.is_for("python", &uri("untitled:b.py")));
        assert!(!by_language.is_for("rust", &file));
        let cells = registration(
            request::Formatting::METHOD,
            serde_json::json!({ "documentSelector": [{ "language": "python", "notebook": "*" }] }),
        );
        assert!(!cells.is_for("python", &file));
        let by_pattern = registration(
            request::Formatting::METHOD,
            serde_json::json!({ "documentSelector": [
                { "pattern": "*.py" },
                { "pattern": { "baseUri": "file:///home/c", "pattern": "**/*.rs" } },
            ] }),
        );
        assert!(by_pattern.is_for("python", &file));
        assert!(by_pattern.is_for("rust", &uri("file:///home/c/d/e.rs")));
        assert!(!by_pattern.is_for("rust", &uri("file:///home/a/e.rs")));
        let none = registration(
            request::Formatting::METHOD,
            serde_json::json!({ "documentSelector": [] }),
        );
        assert!(!none.is_for("python", &file));
    }

    #[test]
    fn file_operations_are_for_the_files_and_folders_they_filter() {
        let options: FileOperationRegistrationOptions = serde_json::from_value(serde_json::json!({
            "filters": [
                { "scheme": "file", "pattern": { "glob": "**/*.rs", "matches": "file" } },
                { "scheme": "file", "pattern": { "glob": "**", "matches": "folder" } },
                { "pattern": { "glob": "*.TS", "options": { "ignoreCase": true } } },
            ]
        }))
        .unwrap();
        let covered = |options: &FileOperationRegistrationOptions, at: &str, folder| {
            let at = uri(at);
            let path = gio::File::for_uri(at.as_str()).path().unwrap();
            covers(options, &at, Some(&path.to_string_lossy()), folder)
        };
        assert!(covered(&options, "file:///home/a/b.rs", false));
        assert!(!covered(&options, "file:///home/a/b.py", false));
        // Any folder.
        assert!(covered(&options, "file:///home/a", true));
        // By its name, in any case, and as a file or a folder.
        assert!(covered(&options, "file:///home/a/b.ts", false));
        assert!(covered(&options, "file:///home/a/b.ts", true));
        // A filter for files leaves out a folder named as they are.
        let files = FileOperationRegistrationOptions {
            filters: options.filters[..1].to_vec(),
        };
        assert!(!covered(&files, "file:///home/a.rs", true));
        // As one for a scheme does what is elsewhere.
        let elsewhere = uri("sftp://host/home/a.rs");
        assert!(!covers(&files, &elsewhere, Some("/home/a.rs"), false));
    }

    #[test]
    fn registrations_extend_capabilities() {
        let mut capabilities = ServerCapabilities::default();
        registration(request::Formatting::METHOD, serde_json::Value::Null)
            .extend(&mut capabilities);
        assert!(matches!(
            capabilities.document_formatting_provider,
            Some(lsp_types::OneOf::Right(_))
        ));
        registration(
            request::CodeActionRequest::METHOD,
            serde_json::json!({ "documentSelector": null, "resolveProvider": true }),
        )
        .extend(&mut capabilities);
        assert!(matches!(
            capabilities.code_action_provider,
            Some(lsp_types::CodeActionProviderCapability::Options(
                lsp_types::CodeActionOptions {
                    resolve_provider: Some(true),
                    ..
                }
            ))
        ));
        let tokens = registration(
            "textDocument/semanticTokens",
            serde_json::json!({
                "legend": { "tokenTypes": ["type"], "tokenModifiers": [] },
                "full": { "delta": true },
            }),
        );
        assert!(tokens.highlights());
        tokens.extend(&mut capabilities);
        assert!(capabilities.semantic_tokens_provider.is_some());
        // Without the legend, tokens could not be read.
        let mut without = ServerCapabilities::default();
        registration("textDocument/semanticTokens", serde_json::json!({})).extend(&mut without);
        assert!(without.semantic_tokens_provider.is_none());
        registration("workspace/didChangeWatchedFiles", serde_json::json!({})).extend(&mut without);
        assert_eq!(
            serde_json::to_value(&without).unwrap(),
            serde_json::to_value(ServerCapabilities::default()).unwrap()
        );
    }

    #[test]
    fn reads_framed_messages() {
        let mut stream = io::Cursor::new(
            "Content-Length: 2\r\n\r\n{}content-length: 4\r\nContent-Type: x\r\n\r\nnull",
        );
        assert_eq!(read_message(&mut stream).unwrap().unwrap(), b"{}");
        assert_eq!(read_message(&mut stream).unwrap().unwrap(), b"null");
        assert!(read_message(&mut stream).unwrap().is_none());
    }

    #[test]
    fn rejects_messages_cut_short() {
        let mut stream = io::Cursor::new("Content-Length: 99999999999999\r\n\r\n{}");
        assert!(read_message(&mut stream).is_err());
    }

    #[test]
    fn rejects_messages_without_length() {
        let mut stream = io::Cursor::new("Content-Type: x\r\n\r\n{}");
        assert!(read_message(&mut stream).is_err());
    }

    #[test]
    fn writes_requests_responses_and_errors() {
        let request = Outgoing {
            jsonrpc: "2.0",
            id: Some(NumberOrString::Number(1)),
            method: Some("shutdown"),
            body: Body::Params(()),
        };
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"jsonrpc":"2.0","id":1,"method":"shutdown","params":null}"#
        );
        let response = Outgoing {
            jsonrpc: "2.0",
            id: Some(NumberOrString::String("a".into())),
            method: None,
            body: Body::Result([(); 2]),
        };
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"jsonrpc":"2.0","id":"a","result":[null,null]}"#
        );
        let error = Outgoing::<()> {
            jsonrpc: "2.0",
            id: Some(NumberOrString::Number(2)),
            method: None,
            body: Body::Error(ResponseError {
                code: -32601,
                message: "no".into(),
                data: None,
            }),
        };
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"no"}}"#
        );
    }
}
