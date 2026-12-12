//! An open file as its language server sees it: kept in sync with the buffer
//! and marked with the server's diagnostics.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gio, glib, pango};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
};
use lsp_types::request::{
    Completion, DocumentHighlightRequest, DocumentLinkRequest, DocumentLinkResolve, Formatting,
    GotoDefinition, GotoImplementation, GotoTypeDefinition, HoverRequest, LinkedEditingRange,
    PrepareRenameRequest, RangeFormatting, References, Rename, Request, ResolveCompletionItem,
    SelectionRangeRequest, SignatureHelpRequest,
};
use lsp_types::{
    CodeActionProviderCapability, CompletionContext, CompletionItem, CompletionParams,
    CompletionResponse, Diagnostic, DiagnosticSeverity, DidChangeTextDocumentParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    DocumentFormattingParams, DocumentHighlightParams, DocumentLink, DocumentLinkParams,
    DocumentRangeFormattingParams, FormattingOptions, GotoDefinitionParams, GotoDefinitionResponse,
    HoverContents, HoverParams, HoverProviderCapability, ImplementationProviderCapability,
    LinkedEditingRangeParams, LinkedEditingRangeServerCapabilities, LinkedEditingRanges, Location,
    MarkedString, MarkupContent, MarkupKind, OneOf, PartialResultParams, Position,
    PrepareRenameResponse, Range, ReferenceContext, ReferenceParams, RenameParams, SelectionRange,
    SelectionRangeParams, SelectionRangeProviderCapability, ServerCapabilities, SignatureHelp,
    SignatureHelpContext, SignatureHelpParams, SignatureHelpTriggerKind,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind,
    TextDocumentSyncOptions, TextDocumentSyncSaveOptions, TextEdit,
    TypeDefinitionProviderCapability, Uri, VersionedTextDocumentIdentifier, WorkDoneProgressParams,
    WorkspaceEdit,
};
use sourceview::prelude::*;

use super::actions::{self, Action, Origin};
use super::client::Client;
use super::position::Cursor;
use super::pull::{self, Puller};
use super::semantic::Highlighter;
use super::{Encoding, Shift, code, completion, markdown, semantic, severity, uri};
use crate::editor::Editor;
use crate::scheme::Underlines;

/// How many edits to remember for carrying diagnostics forward.
const MAX_EDITS: usize = 1024;

/// How many diagnostics a document underlines at the most, the worst first,
/// as each takes a tag, and many thousands would take long to place each
/// time the server publishes them.
const MAX_UNDERLINED: usize = 2000;

/// How bad diagnostics are, the least first, as their underlines rank: as a
/// text can show one underline at a place, the worst shows.
const SEVERITIES: [DiagnosticSeverity; 4] = [
    DiagnosticSeverity::HINT,
    DiagnosticSeverity::INFORMATION,
    DiagnosticSeverity::WARNING,
    DiagnosticSeverity::ERROR,
];

/// How a server gives diagnostics: publishing them as it finds them, or as
/// they are asked for ("pulled"). A server may give some each way, as
/// rust-analyzer gives its own on request and those of `cargo check` as it
/// finds them, so each way's are kept apart, rather than in place of the
/// other's.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Given {
    Published,
    Pulled,
}

impl Given {
    const ALL: [Self; 2] = [Self::Published, Self::Pulled];
}

/// The diagnostics given one way.
struct Found {
    /// The edits since the last version of the text these are for, with the
    /// version each made, to carry later ones forward.
    edits: RefCell<VecDeque<(i32, Shift)>>,
    /// Each as the server said, with a tag marking where, which follows
    /// edits.
    diagnostics: RefCell<Vec<(gtk::TextTag, Diagnostic)>>,
    /// Their underlines, one for each of [`SEVERITIES`], ranked as they are.
    underlines: [gtk::TextTag; 4],
}

pub struct Document {
    client: Rc<Client>,
    editor: glib::WeakRef<Editor>,
    uri: Uri,
    language: &'static str,
    buffer: sourceview::Buffer,
    view: sourceview::View,
    completion: completion::Provider,
    highlighter: Highlighter,
    puller: Puller,
    handlers: Vec<glib::SignalHandlerId>,
    /// Restyles the document as the style turns light or dark.
    restyler: Option<glib::SignalHandlerId>,
    /// Whether the server has the document, which it lacks while starting.
    opened: Cell<bool>,
    version: Cell<i32>,
    /// How many user actions, undos and redos are under way, whose edits a
    /// server that takes whole texts hears of together, once they are done.
    holds: Cell<u32>,
    /// Whether the text has changed since such a server last had it.
    unsent: Cell<bool>,
    /// What the server finds wrong, as it publishes it, and as it is pulled.
    found: [Found; 2],
    /// The server's capabilities for the document, as they were when last
    /// looked at, with the client's count of their changes then.
    capabilities: RefCell<Option<(u64, Rc<ServerCapabilities>)>>,
}

/// What a server says of something in a file.
pub struct Description {
    /// The description, as Pango markup, in the parts it separates.
    pub parts: Vec<String>,
    /// What it describes, if the server says.
    pub range: Option<Range>,
}

impl Document {
    /// The document in its place, for `editor`, connected to `client`, as
    /// its server restarts.
    pub(super) fn reopen(&self, client: &Rc<Client>, editor: &Editor) -> Rc<Self> {
        Self::new(client, editor, self.language)
    }

    /// Connects `editor`, whose file is in the LSP language `language`, to
    /// `client`, one of its language's servers.
    pub(super) fn new(client: &Rc<Client>, editor: &Editor, language: &'static str) -> Rc<Self> {
        let buffer = editor.buffer();
        let view = editor.view();
        let document = Rc::new_cyclic(|this: &Weak<Self>| {
            let (insert, delete) = (this.clone(), this.clone());
            // Handlers calling a method of the document, while it lives,
            // before a signal's own handler, or after it.
            let on = |method: fn(&Self)| {
                let this = this.clone();
                move |_: &sourceview::Buffer| {
                    if let Some(document) = this.upgrade() {
                        method(&document);
                    }
                }
            };
            let after = |method: fn(&Self)| {
                let this = this.clone();
                move |_: &[glib::Value]| {
                    if let Some(document) = this.upgrade() {
                        method(&document);
                    }
                    None
                }
            };
            let handlers = vec![
                buffer.connect_insert_text(move |_, iter, text| {
                    if let Some(document) = insert.upgrade() {
                        document.edited(iter, iter, text);
                    }
                }),
                buffer.connect_delete_range(move |_, start, end| {
                    if let Some(document) = delete.upgrade() {
                        document.edited(start, end, "");
                    }
                }),
                buffer.connect_changed(on(Self::replaced)),
                buffer.connect_begin_user_action(on(Self::hold)),
                buffer.connect_end_user_action(on(Self::release)),
                // Undoing and redoing edit outside user actions, in these
                // signals' own handlers.
                buffer.connect_undo(on(Self::hold)),
                buffer.connect_redo(on(Self::hold)),
                buffer.connect_local("undo", true, after(Self::release)),
                buffer.connect_local("redo", true, after(Self::release)),
            ];
            let weak = this.clone();
            let restyler = adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(document) = weak.upgrade() {
                    document.restyle();
                }
            });
            Self {
                client: Rc::clone(client),
                editor: editor.downgrade(),
                uri: uri(&editor.file()),
                language,
                buffer: buffer.clone(),
                view: view.clone(),
                completion: completion::Provider::new(this.clone()),
                highlighter: Highlighter::new(this.clone()),
                puller: Puller::new(this.clone()),
                handlers,
                restyler: Some(restyler),
                opened: Cell::new(false),
                version: Cell::new(0),
                holds: Cell::new(0),
                unsent: Cell::new(false),
                found: Given::ALL.map(|_| Found {
                    edits: RefCell::default(),
                    diagnostics: RefCell::default(),
                    underlines: underline_tags(&buffer.tag_table()),
                }),
                capabilities: RefCell::default(),
            }
        });
        // Which completes the text, of the file's servers, is up to them.
        view.completion().add_provider(&document.completion);
        client.add(&document.uri, &document);
        document
    }

    pub(super) fn editor(&self) -> Option<Editor> {
        self.editor.upgrade()
    }

    pub(super) fn client(&self) -> &Rc<Client> {
        &self.client
    }

    /// The server's capabilities for the document, while it is running:
    /// those it started with, and those it has since registered for it.
    pub(super) fn capabilities(&self) -> Option<Rc<ServerCapabilities>> {
        let generation = self.client.generation();
        if let Some((seen, capabilities)) = &*self.capabilities.borrow()
            && *seen == generation
        {
            return Some(Rc::clone(capabilities));
        }
        let capabilities = self.client.capabilities_for(self.language, &self.uri);
        (self.capabilities).replace(
            capabilities
                .clone()
                .map(|capabilities| (generation, capabilities)),
        );
        capabilities
    }

    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    /// The version of the text that the server has.
    pub(super) fn version(&self) -> i32 {
        self.version.get()
    }

    pub(super) fn highlighter(&self) -> &Highlighter {
        &self.highlighter
    }

    pub(super) fn puller(&self) -> &Puller {
        &self.puller
    }

    fn found(&self, given: Given) -> &Found {
        &self.found[given as usize]
    }

    /// Each diagnostic, however given, with the tag marking where it is.
    fn each_diagnostic<T>(
        &self,
        mut f: impl FnMut(&gtk::TextTag, &Diagnostic) -> Option<T>,
    ) -> Vec<T> {
        (self.found.iter())
            .flat_map(|found| {
                (found.diagnostics.borrow().iter())
                    .filter_map(|(tag, diagnostic)| f(tag, diagnostic))
                    .collect::<Vec<T>>()
            })
            .collect()
    }

    pub(super) fn language(&self) -> &'static str {
        self.language
    }

    /// Whether the server is yet to say what it does: starting, or starting
    /// again, rather than running or stopped.
    pub fn is_starting(&self) -> bool {
        !self.client.is_stopped() && !self.takes(|_| true)
    }

    /// Whether, of the file's servers, its is the one asked for what `does`
    /// says, as the first that does it.
    fn serves(&self, does: fn(&Self) -> bool) -> bool {
        (self.editor())
            .and_then(|editor| editor.serving(does))
            .is_some_and(|document| std::ptr::eq(Rc::as_ptr(&document), self))
    }

    /// Whether the server gives the text's tokens, to be highlighted by.
    fn gives_tokens(&self) -> bool {
        self.takes(|capabilities| semantic::options(capabilities).is_some())
    }

    /// Whether it highlights the text as the server picks it out: as the
    /// first of the file's servers to give tokens.
    fn highlights(&self) -> bool {
        self.serves(Self::gives_tokens)
    }

    /// Whether its completion provider completes the text: as the first of
    /// the file's servers to complete.
    pub(super) fn completes(&self) -> bool {
        self.serves(Self::offers_completion)
    }

    pub fn encoding(&self) -> Encoding {
        self.client.encoding()
    }

    /// The server, as the edits it makes come from it.
    pub fn origin(&self) -> Origin {
        Origin::new(&self.client)
    }

    pub(super) fn buffer(&self) -> &sourceview::Buffer {
        &self.buffer
    }

    pub(super) fn view(&self) -> &sourceview::View {
        &self.view
    }

    /// Gives the server the document, as it now is.
    pub(super) fn open(&self) {
        self.opened.set(true);
        self.version.set(0);
        for found in &self.found {
            found.edits.borrow_mut().clear();
        }
        self.client
            .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
                text_document: TextDocumentItem::new(
                    self.uri.clone(),
                    self.language.to_owned(),
                    0,
                    self.text(),
                ),
            });
        self.rehighlight_all();
        self.pull();
        if let Some(editor) = self.editor() {
            editor.find_links();
        }
    }

    /// Forgets the server's copy, which it lost by stopping.
    pub(super) fn closed(&self) {
        self.opened.set(false);
        self.puller.clear();
        self.clear_diagnostics();
        self.rehighlight_all();
        if let Some(editor) = self.editor() {
            editor.find_links();
        }
    }

    /// Whether the server gives diagnostics on request.
    fn pulls(&self) -> bool {
        self.takes(|capabilities| pull::options(capabilities).is_some())
    }

    /// Asks the server for its diagnostics now, if it gives them on request,
    /// or else forgets any it gave so, as it may no longer.
    pub(super) fn pull(&self) {
        if self.pulls() {
            self.puller.pull(self);
        } else {
            self.puller.clear();
            self.client
                .diagnosed(&self.uri, None, Vec::new(), Given::Pulled);
        }
    }

    /// Asks the server for its diagnostics once typing pauses, if it gives
    /// them on request, and for those of its other documents, if they may
    /// depend on this one.
    fn schedule_pull(&self) {
        let Some(inter_file) = (self.capabilities())
            .filter(|_| self.opened.get())
            .and_then(|capabilities| Some(pull::options(&capabilities)?.inter_file_dependencies))
        else {
            return;
        };
        self.puller.schedule();
        if inter_file {
            for document in self.client.documents() {
                if !std::ptr::eq(Rc::as_ptr(&document), self) && document.pulls() {
                    document.puller.schedule();
                }
            }
        }
    }

    /// Highlights the text anew, as the server asks, once it has the text,
    /// if it is the one of the file's documents to, or else stops.
    pub(super) fn rehighlight(&self) {
        if self.opened.get() && self.highlights() {
            self.highlighter.refresh(self);
        } else {
            self.highlighter.clear(&self.buffer);
        }
    }

    /// Has each of the file's documents highlight the text anew, or stop, as
    /// which of their servers highlights may have changed with this one's
    /// starting or stopping.
    fn rehighlight_all(&self) {
        match self.editor() {
            Some(editor) => {
                for document in editor.documents() {
                    document.rehighlight();
                }
            }
            None => self.rehighlight(),
        }
    }

    pub fn saved(&self) {
        let include_text = match self.save_options() {
            Some(include_text) if self.opened.get() => include_text,
            _ => return,
        };
        self.client
            .notify::<DidSaveTextDocument>(DidSaveTextDocumentParams {
                text_document: self.identifier(),
                text: include_text.then(|| self.text()),
            });
    }

    /// Whether the server wants to hear of saves, and if so, whether with the
    /// text.
    fn save_options(&self) -> Option<bool> {
        let capabilities = self.capabilities()?;
        match capabilities.text_document_sync.as_ref()? {
            TextDocumentSyncCapability::Options(TextDocumentSyncOptions {
                save: Some(save),
                ..
            }) => match save {
                TextDocumentSyncSaveOptions::Supported(supported) => supported.then_some(false),
                TextDocumentSyncSaveOptions::SaveOptions(options) => {
                    Some(options.include_text == Some(true))
                }
            },
            _ => None,
        }
    }

    fn sync_kind(&self) -> Option<TextDocumentSyncKind> {
        let capabilities = self.capabilities()?;
        match capabilities.text_document_sync.as_ref()? {
            TextDocumentSyncCapability::Kind(kind) => Some(*kind),
            TextDocumentSyncCapability::Options(options) => options.change,
        }
    }

    /// Takes up an edit about to be made, of the text from `start` to `end`
    /// to `text`: has the tokens there highlighted anew, and sends it, for
    /// servers that take edits.
    fn edited(&self, start: &gtk::TextIter, end: &gtk::TextIter, text: &str) {
        if self.highlights() {
            self.highlighter.touch(&self.buffer, start, end);
        }
        if self.opened.get() && self.sync_kind() == Some(TextDocumentSyncKind::INCREMENTAL) {
            let encoding = self.client.encoding();
            let range = Range::new(encoding.position(start), encoding.position(end));
            let shift = Shift::new(range, text, encoding);
            let version = self.change(TextDocumentContentChangeEvent {
                range: Some(range),
                range_length: None,
                text: text.to_owned(),
            });
            for found in &self.found {
                let mut edits = found.edits.borrow_mut();
                if edits.len() == MAX_EDITS {
                    edits.pop_front();
                }
                edits.push_back((version, shift));
            }
        }
    }

    /// Forgets the server's failures about the text before an edit, and
    /// sends the text after it, for servers that take whole texts: at once,
    /// or once the user action, undo or redo it is part of is done.
    fn replaced(&self) {
        self.client.text_changed(&self.uri);
        if self.opened.get() && self.sync_kind() == Some(TextDocumentSyncKind::FULL) {
            if self.holds.get() > 0 {
                self.unsent.set(true);
                return;
            }
            // Whole texts do not say how positions moved.
            for found in &self.found {
                found.edits.borrow_mut().clear();
            }
            self.change(TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: self.text(),
            });
        }
    }

    fn hold(&self) {
        self.holds.set(self.holds.get() + 1);
    }

    /// Sends the text, if a server that takes whole texts lacks it, once
    /// nothing holds it back.
    fn release(&self) {
        // Saturating, for a document made amid a user action, undo or redo.
        let holds = self.holds.get().saturating_sub(1);
        self.holds.set(holds);
        if holds == 0 && self.unsent.take() {
            self.replaced();
        }
    }

    /// Sends `change`, returning the version of the text it makes.
    fn change(&self, change: TextDocumentContentChangeEvent) -> i32 {
        let version = self.version.get() + 1;
        self.version.set(version);
        self.client
            .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier::new(self.uri.clone(), version),
                content_changes: vec![change],
            });
        if self.highlights() {
            self.highlighter.schedule();
        }
        self.schedule_pull();
        version
    }

    fn text(&self) -> String {
        let (start, end) = self.buffer.bounds();
        self.buffer.text(&start, &end, true).into()
    }

    /// Underlines `diagnostics`, `given` one way, in place of those given so
    /// before, and says whether they show. Those for an earlier version of
    /// the text are carried forward through the edits since, as a server
    /// that finds nothing new after them publishes nothing new.
    pub(super) fn set_diagnostics(
        &self,
        given: Given,
        version: Option<i32>,
        mut diagnostics: Vec<Diagnostic>,
    ) -> bool {
        if !self.opened.get() {
            return false;
        }
        let found = self.found(given);
        if diagnostics.len() > MAX_UNDERLINED {
            diagnostics.sort_by_key(|diagnostic| (severity(diagnostic), diagnostic.range.start));
            diagnostics.truncate(MAX_UNDERLINED);
        }
        let current = self.version.get();
        let version = version.unwrap_or(current);
        let shifts: Vec<Shift> = {
            let mut edits = found.edits.borrow_mut();
            // Edits up to `version` are reflected in these diagnostics, and
            // so in any later ones.
            while edits.front().is_some_and(|&(edited, _)| edited <= version) {
                edits.pop_front();
            }
            // Without every edit since, there is no knowing where these go.
            if version < current
                && edits
                    .front()
                    .is_none_or(|&(edited, _)| edited != version + 1)
            {
                return false;
            }
            edits.iter().map(|&(_, shift)| shift).collect()
        };
        self.clear(found);
        let mut cursor = Cursor::new(self.buffer.upcast_ref(), self.client.encoding());
        let table = self.buffer.tag_table();
        let mut shown = found.diagnostics.borrow_mut();
        for diagnostic in diagnostics {
            let range = shifts.iter().fold(diagnostic.range, |range, shift| {
                Range::new(shift.apply(range.start), shift.apply(range.end))
            });
            let mut start = cursor.iter_at(range.start);
            let mut end = cursor.iter_at(range.end);
            // Underline at least a character, where the line has one.
            if start == end {
                if !end.ends_line() {
                    end.forward_char();
                } else if start.line_offset() > 0 {
                    start.backward_char();
                }
            }
            let tag = gtk::TextTag::new(None);
            table.add(&tag);
            self.buffer.apply_tag(&tag, &start, &end);
            let underline = &found.underlines[rank(severity(&diagnostic))];
            self.buffer.apply_tag(underline, &start, &end);
            shown.push((tag, diagnostic));
        }
        drop(shown);
        self.rank_underlines();
        true
    }

    /// Ranks the underlines of the file's servers by how bad what
    /// they underline is, over the other tags, so that where several
    /// overlap, the worst shows, whichever found it.
    fn rank_underlines(&self) {
        let documents = (self.editor()).map_or_else(Vec::new, |editor| editor.documents());
        let mut underlines: Vec<&[gtk::TextTag; 4]> = (documents.iter())
            .flat_map(|document| &document.found)
            .map(|found| &found.underlines)
            .collect();
        if !documents
            .iter()
            .any(|document| std::ptr::eq(Rc::as_ptr(document), self))
        {
            underlines.extend(self.found.iter().map(|found| &found.underlines));
        }
        let top = self.buffer.tag_table().size() - 1;
        for rank in 0..SEVERITIES.len() {
            for tags in &underlines {
                tags[rank].set_priority(top);
            }
        }
    }

    /// Shows the tokens and the diagnostics' underlines styled anew, as the
    /// style has turned light or dark.
    fn restyle(&self) {
        self.highlighter.restyle(self);
        for found in &self.found {
            color_underlines(&found.underlines);
        }
    }

    fn clear_diagnostics(&self) {
        for found in &self.found {
            self.clear(found);
        }
    }

    /// Removes the underlines of what was `found` one way.
    fn clear(&self, found: &Found) {
        let table = self.buffer.tag_table();
        // The latest first, each then the table's last, which it removes
        // without renumbering the others.
        for (tag, ..) in found.diagnostics.take().into_iter().rev() {
            table.remove(&tag);
        }
        let (start, end) = self.buffer.bounds();
        for underline in &found.underlines {
            self.buffer.remove_tag(underline, &start, &end);
        }
    }

    /// Ranks `tag` below the diagnostics' underlines, those of each of the
    /// file's servers, so that they show over any underline of its own.
    pub(super) fn rank_below_diagnostics(&self, tag: &gtk::TextTag) {
        let documents = (self.editor()).map_or_else(Vec::new, |editor| editor.documents());
        let lowest = (documents.iter())
            .map(|document| document.lowest_underline())
            .chain([self.lowest_underline()])
            .min();
        if let Some(lowest) = lowest {
            tag.set_priority(lowest);
        }
    }

    /// The priority of the lowest of the underlines.
    fn lowest_underline(&self) -> i32 {
        (self.found.iter())
            .flat_map(|found| &found.underlines)
            .map(gtk::prelude::TextTagExt::priority)
            .min()
            .unwrap_or_default()
    }

    /// How bad each of the diagnostics at `iter` is, and its message.
    pub fn diagnostics_at(&self, iter: &gtk::TextIter) -> Vec<(DiagnosticSeverity, String)> {
        self.each_diagnostic(|tag, diagnostic| {
            iter.has_tag(tag)
                .then(|| (severity(diagnostic), diagnostic.message.clone()))
        })
    }

    /// The server's description of what is at `iter`, if it has one, with
    /// code highlighted as the file is. Code blocks that name no language
    /// are taken to be in the file's.
    pub fn hover(&self, iter: &gtk::TextIter) -> impl Future<Output = Option<Description>> + use<> {
        let request = self.position_request(iter, hovers);
        let code = self.highlighting();
        async move {
            let (client, params) = request?;
            let uri = params.text_document.uri.clone();
            let hover = client
                .request_about::<HoverRequest>(
                    &uri,
                    HoverParams {
                        text_document_position_params: params,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                    },
                )
                .await
                .ok()??;
            let parts = match hover.contents {
                HoverContents::Scalar(text) => marked(text, &code),
                HoverContents::Array(texts) => (texts.into_iter())
                    .flat_map(|text| marked(text, &code))
                    .collect(),
                HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }) => markdown::markup(&value, &code),
                HoverContents::Markup(MarkupContent { value, .. }) => plain(&value),
            };
            Some(Description {
                parts,
                range: hover.range,
            })
        }
    }

    /// Whether the server describes what is in the file, with
    /// [`hover`](Self::hover).
    pub fn describes(&self) -> bool {
        self.takes(hovers)
    }

    /// Whether the server offers code actions, such as fixes, to be asked
    /// for with [`code_actions`](Self::code_actions).
    pub fn offers_code_actions(&self) -> bool {
        self.takes(|capabilities| {
            !matches!(
                capabilities.code_action_provider,
                None | Some(CodeActionProviderCapability::Simple(false))
            )
        })
    }

    /// What the server offers to do with the text from `start` to `end`, such
    /// as fixing what it finds wrong there, or none, if it offers nothing.
    pub fn code_actions(
        &self,
        start: &gtk::TextIter,
        end: &gtk::TextIter,
    ) -> impl Future<Output = Vec<Action>> + use<> {
        let offers = self.offers_code_actions();
        let resolves = self.capabilities().is_some_and(|capabilities| {
            matches!(
                &capabilities.code_action_provider,
                Some(CodeActionProviderCapability::Options(options))
                    if options.resolve_provider == Some(true)
            )
        });
        // With what it found wrong there, which its fixes are for.
        let found = self.each_diagnostic(|tag, diagnostic| {
            touches(tag, start, end).then(|| diagnostic.clone())
        });
        let encoding = self.client.encoding();
        let range = Range::new(encoding.position(start), encoding.position(end));
        let (client, document) = (Rc::clone(&self.client), self.identifier());
        async move {
            if !offers {
                return Vec::new();
            }
            actions::request(client, document, range, found, resolves).await
        }
    }

    /// The server's edits to format the file, indenting by `tab_size`
    /// columns, with spaces if `spaces`, or none, if it does not format.
    pub fn format(
        &self,
        tab_size: u32,
        spaces: bool,
    ) -> impl Future<Output = Option<Vec<TextEdit>>> + use<> {
        let formats = self.formats();
        let (client, uri) = (Rc::clone(&self.client), self.uri.clone());
        let params = DocumentFormattingParams {
            text_document: self.identifier(),
            options: formatting_options(tab_size, spaces, true),
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        async move {
            if !formats {
                return None;
            }
            client
                .request_about::<Formatting>(&uri, params)
                .await
                .ok()?
        }
    }

    /// The server's edits to format the text from `start` to `end`, as
    /// [`format`](Self::format) does the file, or none, if it does not
    /// format part of a file.
    pub fn format_range(
        &self,
        start: &gtk::TextIter,
        end: &gtk::TextIter,
        tab_size: u32,
        spaces: bool,
    ) -> impl Future<Output = Option<Vec<TextEdit>>> + use<> {
        let formats = self.formats_range();
        let (client, uri) = (Rc::clone(&self.client), self.uri.clone());
        let encoding = client.encoding();
        let params = DocumentRangeFormattingParams {
            text_document: self.identifier(),
            range: Range::new(encoding.position(start), encoding.position(end)),
            options: formatting_options(tab_size, spaces, false),
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        async move {
            if !formats {
                return None;
            }
            client
                .request_about::<RangeFormatting>(&uri, params)
                .await
                .ok()?
        }
    }

    /// Where in the file what is at `iter` is used, as the server says, or
    /// nowhere, if it cannot say. Its failing to is no failure, as it is
    /// asked as the cursor moves, whatever is there.
    pub fn uses(&self, iter: &gtk::TextIter) -> impl Future<Output = Vec<Range>> + use<> {
        let request = self.position_request(iter, finds_uses);
        async move {
            let Some((client, params)) = request else {
                return Vec::new();
            };
            let found = client
                .ask::<DocumentHighlightRequest>(DocumentHighlightParams {
                    text_document_position_params: params,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                })
                .await;
            (found.ok().flatten().into_iter().flatten())
                .map(|highlight| highlight.range)
                .collect()
        }
    }

    /// The links in the file, as the server finds them, each with where it
    /// goes, if the server says before being asked, or none, if it cannot
    /// say. They are for the text as it is now.
    pub fn document_links(&self) -> impl Future<Output = Vec<DocumentLink>> + use<> {
        let request =
            (self.takes(finds_links)).then(|| (Rc::clone(&self.client), self.identifier()));
        async move {
            let Some((client, text_document)) = request else {
                return Vec::new();
            };
            let found = client
                .ask::<DocumentLinkRequest>(DocumentLinkParams {
                    text_document,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                })
                .await;
            found.ok().flatten().unwrap_or_default()
        }
    }

    /// Where `link`, one the server found, goes: where it said, or else,
    /// once asked, where it says, if it can.
    pub fn link_target(&self, link: DocumentLink) -> impl Future<Output = Option<Uri>> + use<> {
        let resolves = self.takes(|capabilities| {
            (capabilities.document_link_provider.as_ref())
                .and_then(|options| options.resolve_provider)
                .unwrap_or(false)
        });
        let client = Rc::clone(&self.client);
        async move {
            if link.target.is_some() || !resolves {
                return link.target;
            }
            client.ask::<DocumentLinkResolve>(link).await.ok()?.target
        }
    }

    /// The ranges around `iter` that make sense to select, the smallest
    /// first, each within the next, as the server says, or none, if it
    /// cannot say.
    pub fn selection_ranges(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Vec<Range>> + use<> {
        let request = self.position_request(iter, selects);
        async move {
            let Some((client, params)) = request else {
                return Vec::new();
            };
            let uri = params.text_document.uri.clone();
            let found = client
                .request_about::<SelectionRangeRequest>(
                    &uri,
                    SelectionRangeParams {
                        text_document: params.text_document,
                        positions: vec![params.position],
                        work_done_progress_params: WorkDoneProgressParams::default(),
                        partial_result_params: PartialResultParams::default(),
                    },
                )
                .await;
            let mut ranges = Vec::new();
            let mut next = found
                .ok()
                .flatten()
                .and_then(|found| found.into_iter().next());
            while let Some(SelectionRange { range, parent }) = next {
                ranges.push(range);
                next = parent.map(|parent| *parent);
            }
            ranges
        }
    }

    /// The ranges that are edited together with the one at `iter`, such as
    /// an HTML element's opening and closing tags' names, that one among
    /// them, and what their text must match, as the server says, or `None`
    /// if there are none there or it cannot say.
    pub fn linked_ranges(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Option<LinkedEditingRanges>> + use<> {
        let request = self.position_request(iter, links);
        async move {
            let (client, params) = request?;
            (client.ask::<LinkedEditingRange>(LinkedEditingRangeParams {
                text_document_position_params: params,
                work_done_progress_params: WorkDoneProgressParams::default(),
            }))
            .await
            .ok()
            .flatten()
        }
    }

    /// `markdown` as Pango markup, in the parts between its rules, its code
    /// highlighted as the file is, or as the language its blocks name.
    pub(super) fn markdown(&self, markdown: &str) -> Vec<String> {
        markdown::markup(markdown, &self.highlighting())
    }

    /// Code, given with the info string of its block, as Pango markup,
    /// highlighted as the file is, in the language the info string names,
    /// or else in the file's.
    fn highlighting(&self) -> impl Fn(&str, &str) -> String + use<> {
        let (language, scheme) = (self.buffer.language(), self.buffer.style_scheme());
        move |info, text| {
            let named = if info.is_empty() {
                language.clone()
            } else {
                code::language(info)
            };
            code::markup(text, named.as_ref(), scheme.as_ref())
        }
    }

    /// `text`, code in the file's language, as Pango markup, highlighted as
    /// the file is.
    pub(super) fn code(&self, text: &str) -> String {
        code::markup(
            text,
            self.buffer.language().as_ref(),
            self.buffer.style_scheme().as_ref(),
        )
    }

    /// What renaming at `iter` would rename, by its place and its name now,
    /// as the server says, or else the word there, or `None` if the server
    /// cannot rename, or says there is nothing there to.
    pub fn prepare_rename(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Option<(Range, String)>> + use<> {
        let request = self.position_request(iter, renames);
        let prepares = self.capabilities().is_some_and(|capabilities| {
            matches!(
                &capabilities.rename_provider,
                Some(OneOf::Right(options)) if options.prepare_provider == Some(true)
            )
        });
        // The name there, letters, digits and underscores, should the
        // server not say.
        let encoding = self.client.encoding();
        let is_name = |c: char| c.is_alphanumeric() || c == '_';
        let (mut start, mut end) = (*iter, *iter);
        while start.backward_char() {
            if !is_name(start.char()) {
                start.forward_char();
                break;
            }
        }
        while is_name(end.char()) && end.forward_char() {}
        let word = (
            Range::new(encoding.position(&start), encoding.position(&end)),
            self.buffer.text(&start, &end, true).to_string(),
        );
        let buffer = self.buffer.clone();
        // The text the server says is to be renamed.
        let text_of = move |range: Range| {
            let (start, end) = (
                encoding.iter_at(&buffer, range.start),
                encoding.iter_at(&buffer, range.end),
            );
            buffer.text(&start, &end, true).to_string()
        };
        async move {
            let (client, params) = request?;
            if !prepares {
                return Some(word).filter(|(_, name)| !name.is_empty());
            }
            // A server that finds nothing there to rename, as nixd says of an
            // attribute's name, may fail to answer, which is no failure.
            match client.ask::<PrepareRenameRequest>(params).await.ok()?? {
                PrepareRenameResponse::Range(range) => Some((range, text_of(range))),
                PrepareRenameResponse::RangeWithPlaceholder { range, placeholder } => {
                    Some((range, placeholder))
                }
                PrepareRenameResponse::DefaultBehavior { .. } => Some(word),
            }
        }
    }

    /// Every place what is at `iter` is used, and where it is defined, as the
    /// server says, or `None` if it cannot say.
    pub fn references(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Option<Vec<Location>>> + use<> {
        let request = self.position_request(iter, refers);
        async move {
            let (client, params) = request?;
            let uri = params.text_document.uri.clone();
            client
                .request_about::<References>(
                    &uri,
                    ReferenceParams {
                        text_document_position: params,
                        context: ReferenceContext {
                            include_declaration: false,
                        },
                        work_done_progress_params: WorkDoneProgressParams::default(),
                        partial_result_params: PartialResultParams::default(),
                    },
                )
                .await
                .ok()?
        }
    }

    /// The edits that rename what is at `iter` to `name` everywhere, as the
    /// server makes them, or why it cannot, or `None` if the server failed,
    /// which it tells of itself.
    pub fn rename(
        &self,
        iter: &gtk::TextIter,
        name: &str,
    ) -> impl Future<Output = Result<Option<WorkspaceEdit>, Option<&'static str>>> + use<> {
        let request = self.position_request(iter, renames);
        let name = name.to_owned();
        async move {
            let (client, params) = request.ok_or(Some("the language server cannot rename"))?;
            let uri = params.text_document.uri.clone();
            client
                .request_about::<Rename>(
                    &uri,
                    RenameParams {
                        text_document_position: params,
                        new_name: name,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                    },
                )
                .await
                .map_err(|_| None)
        }
    }

    /// Whether typing `c` asks for signature help, as the server says, or
    /// asks again, if `showing` already.
    pub fn is_signature_trigger(&self, c: char, showing: bool) -> bool {
        self.capabilities().is_some_and(|capabilities| {
            (capabilities.signature_help_provider.as_ref()).is_some_and(|options| {
                is_trigger(options.trigger_characters.as_ref(), c)
                    || (showing && is_trigger(options.retrigger_characters.as_ref(), c))
            })
        })
    }

    /// The signatures of what is being called at `iter`, if the server says.
    pub fn signature_help(
        &self,
        iter: &gtk::TextIter,
        retrigger: bool,
    ) -> impl Future<Output = Option<SignatureHelp>> + use<> {
        let request = self.position_request(iter, helps_sign);
        async move {
            let (client, params) = request?;
            let context = SignatureHelpContext {
                trigger_kind: SignatureHelpTriggerKind::INVOKED,
                trigger_character: None,
                is_retrigger: retrigger,
                active_signature_help: None,
            };
            let uri = params.text_document.uri.clone();
            client
                .request_about::<SignatureHelpRequest>(
                    &uri,
                    SignatureHelpParams {
                        context: Some(context),
                        text_document_position_params: params,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                    },
                )
                .await
                .ok()?
        }
    }

    /// Whether typing `c` starts completion, as the server says.
    pub(super) fn is_completion_trigger(&self, c: char) -> bool {
        self.capabilities().is_some_and(|capabilities| {
            (capabilities.completion_provider.as_ref())
                .is_some_and(|options| is_trigger(options.trigger_characters.as_ref(), c))
        })
    }

    /// The server's completions at `iter`, asked for in `context`.
    pub(super) fn complete(
        &self,
        iter: &gtk::TextIter,
        context: CompletionContext,
    ) -> impl Future<Output = Option<CompletionResponse>> + use<> {
        let request = self.position_request(iter, completes);
        async move {
            let (client, position) = request?;
            let uri = position.text_document.uri.clone();
            client
                .request_about::<Completion>(
                    &uri,
                    CompletionParams {
                        text_document_position: position,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                        partial_result_params: PartialResultParams::default(),
                        context: Some(context),
                    },
                )
                .await
                .ok()?
        }
    }

    /// `item` as the server fills it in, if it may have left edits out, such
    /// as imports. Servers leave them out only of items they attach data to,
    /// to find them again, whether or not they declare they resolve items:
    /// rust-analyzer declares it only for other fields.
    pub(super) fn resolve(
        &self,
        item: &CompletionItem,
    ) -> Option<impl Future<Output = Option<CompletionItem>> + use<>> {
        let resolvable = item.additional_text_edits.is_none() && item.data.is_some();
        (resolvable && self.opened.get()).then(|| {
            let (client, uri, item) = (Rc::clone(&self.client), self.uri.clone(), item.clone());
            async move {
                (client
                    .request_about::<ResolveCompletionItem>(&uri, item)
                    .await)
                    .ok()
            }
        })
    }

    /// Whether the server formats the file, with [`format`](Self::format).
    pub fn formats(&self) -> bool {
        self.takes(|capabilities| on(capabilities.document_formatting_provider.as_ref()))
    }

    /// Whether the server formats part of the file, with
    /// [`format_range`](Self::format_range).
    pub fn formats_range(&self) -> bool {
        self.takes(|capabilities| on(capabilities.document_range_formatting_provider.as_ref()))
    }

    /// Whether the server finds where in the file things are used, with
    /// [`uses`](Self::uses).
    pub fn finds_uses(&self) -> bool {
        self.takes(finds_uses)
    }

    /// Whether the server finds the links in the file, with
    /// [`document_links`](Self::document_links).
    pub fn finds_links(&self) -> bool {
        self.takes(finds_links)
    }

    /// Whether the server finds where types are defined, with
    /// [`type_definitions`](Self::type_definitions).
    pub fn finds_type_definitions(&self) -> bool {
        self.takes(defines_types)
    }

    /// Whether the server finds where things are implemented, with
    /// [`implementations`](Self::implementations).
    pub fn finds_implementations(&self) -> bool {
        self.takes(implements)
    }

    /// Whether the server says what makes sense to select, with
    /// [`selection_ranges`](Self::selection_ranges).
    pub fn selects(&self) -> bool {
        self.takes(selects)
    }

    /// Whether the server says what ranges are edited together, with
    /// [`linked_ranges`](Self::linked_ranges).
    pub fn links(&self) -> bool {
        self.takes(links)
    }

    /// Whether the server finds where things are defined, with
    /// [`definition`](Self::definition).
    pub fn finds_definitions(&self) -> bool {
        self.takes(defines)
    }

    /// Whether the server finds where things are used, with
    /// [`references`](Self::references).
    pub fn finds_references(&self) -> bool {
        self.takes(refers)
    }

    /// Whether the server renames things, with [`rename`](Self::rename).
    pub fn renames(&self) -> bool {
        self.takes(renames)
    }

    /// Whether the server gives the signatures of what is called, with
    /// [`signature_help`](Self::signature_help).
    pub fn helps_sign(&self) -> bool {
        self.takes(helps_sign)
    }

    /// Whether the server completes the text, with
    /// [`complete`](Self::complete).
    pub(super) fn offers_completion(&self) -> bool {
        self.takes(completes)
    }

    /// The file and position where what is at `iter` is defined.
    pub fn definition(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Option<(gio::File, Position)>> + use<> {
        let definitions = self.definitions(iter);
        async move {
            let location = definitions.await.into_iter().next()?;
            Some((
                gio::File::for_uri(location.uri.as_str()),
                location.range.start,
            ))
        }
    }

    /// Every place where what is at `iter` is defined, by its name's range
    /// where the server says, as it says, or none if it cannot say.
    pub fn definitions(&self, iter: &gtk::TextIter) -> impl Future<Output = Vec<Location>> + use<> {
        self.locations::<GotoDefinition>(iter, defines)
    }

    /// Every place where the type of what is at `iter` is defined, as
    /// [`definitions`](Self::definitions) gives where it is.
    pub fn type_definitions(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Vec<Location>> + use<> {
        self.locations::<GotoTypeDefinition>(iter, defines_types)
    }

    /// Every place where what is at `iter`, such as an interface or one of
    /// its methods, is implemented, as [`definitions`](Self::definitions)
    /// gives where it is.
    pub fn implementations(
        &self,
        iter: &gtk::TextIter,
    ) -> impl Future<Output = Vec<Location>> + use<> {
        self.locations::<GotoImplementation>(iter, implements)
    }

    /// The places that the request `R` finds for what is at `iter`, if the
    /// server takes it, as `takes` says of its capabilities.
    fn locations<R>(
        &self,
        iter: &gtk::TextIter,
        takes: fn(&ServerCapabilities) -> bool,
    ) -> impl Future<Output = Vec<Location>> + use<R>
    where
        R: Request<Params = GotoDefinitionParams, Result = Option<GotoDefinitionResponse>>,
    {
        let request = self.position_request(iter, takes);
        async move {
            let Some((client, params)) = request else {
                return Vec::new();
            };
            let uri = params.text_document.uri.clone();
            let response = client
                .request_about::<R>(
                    &uri,
                    GotoDefinitionParams {
                        text_document_position_params: params,
                        work_done_progress_params: WorkDoneProgressParams::default(),
                        partial_result_params: PartialResultParams::default(),
                    },
                )
                .await;
            match response {
                Ok(Some(GotoDefinitionResponse::Scalar(location))) => vec![location],
                Ok(Some(GotoDefinitionResponse::Array(locations))) => locations,
                Ok(Some(GotoDefinitionResponse::Link(links))) => (links.into_iter())
                    .map(|link| Location {
                        uri: link.target_uri,
                        range: link.target_selection_range,
                    })
                    .collect(),
                Ok(None) | Err(_) => Vec::new(),
            }
        }
    }

    /// The client and the position of `iter`, for a request that the server
    /// takes if `takes` says so of its capabilities. The position is read now,
    /// as the buffer may change before the request is sent.
    fn position_request(
        &self,
        iter: &gtk::TextIter,
        takes: impl FnOnce(&ServerCapabilities) -> bool,
    ) -> Option<(Rc<Client>, TextDocumentPositionParams)> {
        self.takes(takes).then(|| {
            let position = self.client.encoding().position(iter);
            (
                Rc::clone(&self.client),
                TextDocumentPositionParams::new(self.identifier(), position),
            )
        })
    }

    /// Whether the server has the document, and takes a request, as `takes`
    /// says of its capabilities.
    fn takes(&self, takes: impl FnOnce(&ServerCapabilities) -> bool) -> bool {
        self.opened.get()
            && self
                .capabilities()
                .is_some_and(|capabilities| takes(&capabilities))
    }

    fn identifier(&self) -> TextDocumentIdentifier {
        TextDocumentIdentifier::new(self.uri.clone())
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            self.buffer.disconnect(handler);
        }
        if let Some(restyler) = self.restyler.take() {
            adw::StyleManager::default().disconnect(restyler);
        }
        self.view.completion().remove_provider(&self.completion);
        self.clear_diagnostics();
        let table = self.buffer.tag_table();
        for underline in self.found.iter().flat_map(|found| &found.underlines) {
            table.remove(underline);
        }
        self.highlighter.clear(&self.buffer);
        if self.takes(|_| true) {
            self.client
                .notify::<DidCloseTextDocument>(DidCloseTextDocumentParams {
                    text_document: self.identifier(),
                });
        }
        // What it pulled is for it alone to clear, unlike what the server
        // publishes, which it clears itself, as it no longer has the file.
        (self.client).diagnosed(&self.uri, None, Vec::new(), Given::Pulled);
        // Nor is what it failed at about any text it still shows.
        self.client.text_changed(&self.uri);
        self.client.remove(&self.uri, self);
    }
}

/// The underlines of diagnostics, one for each of [`SEVERITIES`], in their
/// colours, added to `table`.
fn underline_tags(table: &gtk::TextTagTable) -> [gtk::TextTag; 4] {
    let tags = SEVERITIES.map(|_| {
        let tag = gtk::TextTag::builder()
            .underline(pango::Underline::Error)
            .build();
        table.add(&tag);
        tag
    });
    color_underlines(&tags);
    tags
}

/// Colours `underlines`, one for each of [`SEVERITIES`], as the style and
/// the configuration have them.
fn color_underlines(underlines: &[gtk::TextTag; 4]) {
    let colors = Underlines::current();
    for (tag, severity) in underlines.iter().zip(SEVERITIES) {
        tag.set_underline_rgba(Some(&colors.of(severity)));
    }
}

/// Where `severity` ranks among [`SEVERITIES`]: a severity not among them,
/// as a server may give, as a hint, as its colour is.
fn rank(severity: DiagnosticSeverity) -> usize {
    (SEVERITIES.iter())
        .position(|&known| known == severity)
        .unwrap_or(0)
}

/// Whether a server describes what is in files.
fn hovers(capabilities: &ServerCapabilities) -> bool {
    !matches!(
        capabilities.hover_provider,
        None | Some(HoverProviderCapability::Simple(false))
    )
}

/// Whether a server finds where things are used.
fn refers(capabilities: &ServerCapabilities) -> bool {
    on(capabilities.references_provider.as_ref())
}

/// Whether a server renames things.
fn renames(capabilities: &ServerCapabilities) -> bool {
    on(capabilities.rename_provider.as_ref())
}

/// Whether a server finds where things are defined.
fn defines(capabilities: &ServerCapabilities) -> bool {
    on(capabilities.definition_provider.as_ref())
}

/// Whether a server finds where in a file things are used.
fn finds_uses(capabilities: &ServerCapabilities) -> bool {
    on(capabilities.document_highlight_provider.as_ref())
}

/// Whether a server finds the links in a file.
fn finds_links(capabilities: &ServerCapabilities) -> bool {
    capabilities.document_link_provider.is_some()
}

/// Whether a server finds where types are defined.
fn defines_types(capabilities: &ServerCapabilities) -> bool {
    !matches!(
        capabilities.type_definition_provider,
        None | Some(TypeDefinitionProviderCapability::Simple(false))
    )
}

/// Whether a server finds where things are implemented.
fn implements(capabilities: &ServerCapabilities) -> bool {
    !matches!(
        capabilities.implementation_provider,
        None | Some(ImplementationProviderCapability::Simple(false))
    )
}

/// Whether a server says what makes sense to select.
/// Whether a server says what ranges are edited together.
fn links(capabilities: &ServerCapabilities) -> bool {
    !matches!(
        capabilities.linked_editing_range_provider,
        None | Some(LinkedEditingRangeServerCapabilities::Simple(false))
    )
}

fn selects(capabilities: &ServerCapabilities) -> bool {
    !matches!(
        capabilities.selection_range_provider,
        None | Some(SelectionRangeProviderCapability::Simple(false))
    )
}

/// Whether a server gives the signatures of what is called.
fn helps_sign(capabilities: &ServerCapabilities) -> bool {
    capabilities.signature_help_provider.is_some()
}

/// Whether a server completes text.
fn completes(capabilities: &ServerCapabilities) -> bool {
    capabilities.completion_provider.is_some()
}

/// Whether a server takes requests that `provider`, its capability, is for.
fn on<T>(provider: Option<&OneOf<bool, T>>) -> bool {
    !matches!(provider, None | Some(OneOf::Left(false)))
}

/// How to format: indenting by `tab_size` columns, with spaces if `spaces`,
/// trimming lines, and ending the file with a line break if `whole`.
fn formatting_options(tab_size: u32, spaces: bool, whole: bool) -> FormattingOptions {
    FormattingOptions {
        tab_size,
        insert_spaces: spaces,
        trim_trailing_whitespace: Some(true),
        insert_final_newline: Some(whole),
        ..Default::default()
    }
}

/// Whether `c` is one of a server's `triggers`.
fn is_trigger(triggers: Option<&Vec<String>>, c: char) -> bool {
    (triggers.into_iter().flatten()).any(|trigger| trigger.chars().eq([c]))
}

/// Whether `tag` applies anywhere from `start` to `end`, or, should they be
/// one place, there or just before it.
fn touches(tag: &gtk::TextTag, start: &gtk::TextIter, end: &gtk::TextIter) -> bool {
    if start.has_tag(tag) || (start == end && start.ends_tag(Some(tag))) {
        return true;
    }
    let mut iter = *start;
    iter.forward_to_tag_toggle(Some(tag)) && iter < *end
}

/// `text` without blank lines at either end or runs of them, which servers
/// use to pad sections.
fn tidy(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines().map(str::trim_end) {
        if !line.is_empty() || lines.last().is_some_and(|last| !last.is_empty()) {
            lines.push(line);
        }
    }
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines.join("\n")
}

/// `text`, in Markdown or as code, as Pango markup in parts, with code
/// blocks as `code` gives them.
fn marked(text: MarkedString, code: &impl Fn(&str, &str) -> String) -> Vec<String> {
    match text {
        MarkedString::String(text) => markdown::markup(&text, code),
        MarkedString::LanguageString(text) if text.value.trim().is_empty() => Vec::new(),
        MarkedString::LanguageString(text) => vec![code(&text.language, &text.value)],
    }
}

/// Plain `text` as Pango markup, if there is any.
fn plain(text: &str) -> Vec<String> {
    let text = tidy(text);
    if text.is_empty() {
        Vec::new()
    } else {
        vec![glib::markup_escape_text(&text).into()]
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::DiagnosticSeverity;

    use super::{rank, tidy};

    #[test]
    fn tidying_keeps_single_blank_lines() {
        assert_eq!(tidy("\n  a  \n\n\n\nb\n\nc\n\n"), "  a\n\nb\n\nc");
        assert_eq!(tidy(" \n \n"), "");
    }

    #[test]
    fn worse_diagnostics_rank_higher() {
        let ranks = [
            DiagnosticSeverity::HINT,
            DiagnosticSeverity::INFORMATION,
            DiagnosticSeverity::WARNING,
            DiagnosticSeverity::ERROR,
        ]
        .map(rank);
        assert!(ranks.is_sorted() && ranks[0] < ranks[3]);
        // As a hint, which a severity no server should give is coloured as.
        assert_eq!(
            rank(serde_json::from_str("7").unwrap()),
            rank(DiagnosticSeverity::HINT)
        );
    }
}
