//! Diagnostics that a server gives as they are asked for ("pulled"), rather
//! than as it finds them, asked for as the server has the text, after each
//! pause in typing, and as the server says they may have changed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use lsp_types::request::{DocumentDiagnosticRequest, Request};
use lsp_types::{
    DiagnosticOptions, DiagnosticServerCapabilities, DocumentDiagnosticReport,
    DocumentDiagnosticReportKind, DocumentDiagnosticReportResult, ServerCapabilities,
    TextDocumentIdentifier, Uri,
};
use serde::{Deserialize, Serialize};

use super::client::{Client, Error};
use super::document::{Document, Given};
use crate::ui::{Latest, Timer};

/// How long typing must pause before the diagnostics are asked for anew.
const DELAY: Duration = Duration::from_millis(250);

/// How long to wait to ask again when the server cancels, as it may while it
/// is busy, such as loading the project.
const RETRY_DELAY: Duration = Duration::from_secs(1);

/// A request for a document's diagnostics.
enum Pull {}

impl Request for Pull {
    type Params = Params;
    type Result = DocumentDiagnosticReportResult;
    const METHOD: &'static str = DocumentDiagnosticRequest::METHOD;
}

/// What a request for a document's diagnostics gives, leaving out what it
/// lacks, rather than giving it as `null`, as `lsp_types` does, which
/// TypeScript's server refuses.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    text_document: TextDocumentIdentifier,
    #[serde(skip_serializing_if = "Option::is_none")]
    identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_result_id: Option<String>,
}

/// The diagnostics a server gives on request.
pub(super) struct Puller {
    document: Weak<Document>,
    /// The server's ID for the diagnostics last shown, for it to answer that
    /// they are unchanged, rather than give them again.
    result_id: RefCell<Option<String>>,
    /// Waits for typing to pause.
    timer: Timer,
    /// The request under way, which only counts if it is the latest.
    request: Latest,
}

impl Puller {
    pub(super) fn new(document: Weak<Document>) -> Self {
        Self {
            document,
            result_id: RefCell::default(),
            timer: Timer::default(),
            request: Latest::default(),
        }
    }

    /// Asks for the diagnostics once typing pauses.
    pub(super) fn schedule(&self) {
        self.after(DELAY);
    }

    fn after(&self, delay: Duration) {
        let document = self.document.clone();
        self.timer.start(delay, move || {
            if let Some(document) = document.upgrade() {
                document.pull();
            }
        });
    }

    /// Asks for `document`'s diagnostics now, and shows them, carried
    /// forward through any edits since.
    pub(super) fn pull(&self, document: &Document) {
        self.timer.stop();
        let Some(identifier) = (document.capabilities())
            .and_then(|capabilities| Some(options(&capabilities)?.identifier.clone()))
        else {
            return;
        };
        let client = Rc::clone(document.client());
        let params = Params {
            text_document: TextDocumentIdentifier::new(document.uri().clone()),
            identifier,
            previous_result_id: self.result_id.borrow().clone(),
        };
        let (weak, version) = (self.document.clone(), document.version());
        self.request.run(async move {
            let response = client.request::<Pull>(params).await;
            if let Some(document) = weak.upgrade() {
                document.puller().receive(&document, response, version);
            }
        });
    }

    /// Forgets the diagnostics, as the server has stopped, or no longer
    /// gives them so, and stops asking for them.
    pub(super) fn clear(&self) {
        self.timer.stop();
        self.request.cancel();
        self.result_id.take();
    }

    /// Shows the diagnostics of `response`, to a request made at `version`,
    /// or asks again later, if the server could not answer for now.
    fn receive(
        &self,
        document: &Document,
        response: Result<DocumentDiagnosticReportResult, Error>,
        version: i32,
    ) {
        let client = document.client();
        let related = match response {
            Ok(DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report))) => {
                let full = report.full_document_diagnostic_report;
                let shown =
                    client.diagnosed(document.uri(), Some(version), full.items, Given::Pulled);
                // Should they not show, they are not what shows.
                self.result_id.replace(full.result_id.filter(|_| shown));
                report.related_documents
            }
            Ok(DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Unchanged(
                report,
            ))) => {
                let unchanged = report.unchanged_document_diagnostic_report;
                self.result_id.replace(Some(unchanged.result_id));
                report.related_documents
            }
            Ok(DocumentDiagnosticReportResult::Partial(partial)) => partial.related_documents,
            Err(Error::Server(err)) if err.asks_again() => {
                self.after(RETRY_DELAY);
                None
            }
            Err(_) => None,
        };
        show_related(client, related);
    }
}

/// Shows the diagnostics a server gives of other documents, with those of one
/// asked for, as what it found there changed too.
fn show_related(client: &Client, related: Option<HashMap<Uri, DocumentDiagnosticReportKind>>) {
    for (uri, report) in related.into_iter().flatten() {
        // Unchanged since the ID given for them, which only one of them gets.
        let DocumentDiagnosticReportKind::Full(report) = report else {
            continue;
        };
        // Its ID is for what shows no longer.
        if let Some(document) = client.document(&uri) {
            document.puller().result_id.take();
        }
        client.diagnosed(&uri, None, report.items, Given::Pulled);
    }
}

/// How a server gives diagnostics on request, if it does.
pub(super) fn options(capabilities: &ServerCapabilities) -> Option<&DiagnosticOptions> {
    match capabilities.diagnostic_provider.as_ref()? {
        DiagnosticServerCapabilities::Options(options) => Some(options),
        DiagnosticServerCapabilities::RegistrationOptions(options) => {
            Some(&options.diagnostic_options)
        }
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::TextDocumentIdentifier;

    use super::Params;

    #[test]
    fn requests_leave_out_what_they_lack() {
        let params = Params {
            text_document: TextDocumentIdentifier::new("file:///a.ts".parse().unwrap()),
            identifier: None,
            previous_result_id: None,
        };
        assert_eq!(
            serde_json::to_string(&params).unwrap(),
            r#"{"textDocument":{"uri":"file:///a.ts"}}"#
        );
    }
}
