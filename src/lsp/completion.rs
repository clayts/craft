//! Completion: the server's suggestions for the word at the cursor, narrowed
//! down and ranked as the word grows, and inserted with their snippets and
//! imports.

use std::cell::{Cell, RefCell};
use std::cmp::{Ordering, max};
use std::future::Future;
use std::iter::Peekable;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::str::Chars;

use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, OptionFuture, Shared};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk, pango};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, Documentation, InsertTextFormat, MarkupKind,
};
use sourceview::prelude::*;

use super::actions;
use super::document::Document;
use crate::ui::Latest;

/// How many characters wide a proposal's documentation is.
const DOCUMENTATION_CHARS: i32 = 50;

/// How many characters wide a proposal's text is at the most, cut short past
/// that, the list being as wide as its widest proposal.
const WIDTH_CHARS: i32 = 45;

/// The space around the documentation's text, as around a hover's.
const MARGIN: i32 = 8;

/// How far the list may be from the word it completes, in pixels, before it
/// counts as pushed aside.
const PUSHED: f64 = 1.0;

mod imp {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::future::Future;
    use std::pin::Pin;
    use std::rc::{Rc, Weak};

    use gtk::subclass::prelude::*;
    use gtk::{gio, glib};
    use lsp_types::CompletionItem;
    use sourceview::subclass::prelude::*;

    use super::{Document, Resolution, Results};

    #[derive(Default)]
    pub struct Provider {
        pub(super) document: OnceCell<Weak<Document>>,
        /// The results shown, which typing narrows down. A request may still
        /// answer after later ones, for completion that has moved on.
        pub(super) results: RefCell<Vec<Rc<Results>>>,
        /// The cells showing proposals' comments, whose documentation those
        /// the server has yet to fill in show once it has.
        pub(super) cells: RefCell<
            Vec<(
                glib::WeakRef<sourceview::CompletionCell>,
                glib::WeakRef<super::Proposal>,
            )>,
        >,
        /// The area beside the list showing the selected proposal's
        /// documentation.
        pub(super) documentation: glib::WeakRef<gtk::ScrolledWindow>,
        /// A cell showing a proposal's text, which the word it completes is
        /// level with.
        pub(super) typed: glib::WeakRef<sourceview::CompletionCell>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Provider {
        const NAME: &'static str = "CraftCompletionProvider";
        type Type = super::Provider;
        type Interfaces = (sourceview::CompletionProvider,);
    }

    impl ObjectImpl for Provider {}

    impl CompletionProviderImpl for Provider {
        fn is_trigger(&self, _iter: &gtk::TextIter, c: char) -> bool {
            self.obj()
                .completing()
                .is_some_and(|document| document.is_completion_trigger(c))
        }

        fn populate_future(
            &self,
            context: &sourceview::CompletionContext,
        ) -> Pin<Box<dyn Future<Output = Result<gio::ListModel, glib::Error>>>> {
            self.obj().populate(context)
        }

        fn refilter(&self, context: &sourceview::CompletionContext, model: &gio::ListModel) {
            self.obj().refilter(context, model);
        }

        fn display(
            &self,
            context: &sourceview::CompletionContext,
            proposal: &sourceview::CompletionProposal,
            cell: &sourceview::CompletionCell,
        ) {
            self.obj().display(context, proposal, cell);
        }

        fn activate(
            &self,
            context: &sourceview::CompletionContext,
            proposal: &sourceview::CompletionProposal,
        ) {
            self.obj().activate(context, proposal);
        }
    }

    #[derive(Default)]
    pub struct Proposal {
        pub(super) item: OnceCell<CompletionItem>,
        /// How well the item matches the word typed, lower being better.
        pub(super) score: Cell<u32>,
        /// The item as the server fills it in, once asked for.
        pub(super) resolution: OnceCell<Resolution>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Proposal {
        const NAME: &'static str = "CraftCompletionProposal";
        type Type = super::Proposal;
        type Interfaces = (sourceview::CompletionProposal,);
    }

    impl ObjectImpl for Proposal {}
    impl CompletionProposalImpl for Proposal {}

    #[derive(Default)]
    pub struct Beside {
        /// Whether the documentation is on the list's left, as there is no
        /// room on its right.
        pub(super) left: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Beside {
        const NAME: &'static str = "CraftCompletionBeside";
        type Type = super::Beside;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Beside {}

    impl LayoutManagerImpl for Beside {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            _for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let (minimum, natural) = self.obj().measure_beside(widget, orientation);
            (minimum, natural, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            self.obj().allocate_beside(widget, width, height);
        }
    }
}

/// A completion as the server fills it in, if it answers.
type Resolution = Shared<LocalBoxFuture<'static, Option<Rc<CompletionItem>>>>;

glib::wrapper! {
    pub struct Provider(ObjectSubclass<imp::Provider>)
        @implements sourceview::CompletionProvider;
}

glib::wrapper! {
    pub struct Proposal(ObjectSubclass<imp::Proposal>)
        @implements sourceview::CompletionProposal;
}

glib::wrapper! {
    /// Lays the completion's popup out with the documentation beside the
    /// list, filling its height: on its right, or on its left, over the
    /// list's margin, which moves the list as far right, and GtkSourceView
    /// moves the popup as far left to keep the list level with the word.
    pub struct Beside(ObjectSubclass<imp::Beside>)
        @extends gtk::LayoutManager;
}

impl Provider {
    pub fn new(document: Weak<Document>) -> Self {
        let provider: Self = glib::Object::new();
        provider
            .imp()
            .document
            .set(document)
            .unwrap_or_else(|_| unreachable!("the document is set once"));
        provider
    }

    fn document(&self) -> Option<Rc<Document>> {
        self.imp().document.get().and_then(Weak::upgrade)
    }

    /// The document, if it is the one, of the file's, that completes it.
    fn completing(&self) -> Option<Rc<Document>> {
        self.document().filter(|document| document.completes())
    }

    fn populate(
        &self,
        context: &sourceview::CompletionContext,
    ) -> Pin<Box<dyn Future<Output = Result<gio::ListModel, glib::Error>>>> {
        let request = self
            .completing()
            .zip(context.bounds())
            .map(|(document, (_, cursor))| {
                // The character just typed, if the server takes it to start
                // completion.
                let mut previous = cursor;
                let typed = context.activation() == sourceview::CompletionActivation::Interactive
                    && previous.backward_char();
                let trigger = typed
                    .then(|| previous.char())
                    .filter(|&c| document.is_completion_trigger(c));
                document.complete(&cursor, trigger_context(trigger))
            });
        let (provider, context) = (self.downgrade(), context.clone());
        Box::pin(async move {
            let response = OptionFuture::from(request).await.flatten();
            let (results, model) = Results::new(response, &context.word());
            if let Some(provider) = provider.upgrade() {
                let mut shown = provider.imp().results.borrow_mut();
                shown.retain(|results| results.model.upgrade().is_some());
                shown.push(results);
            }
            Ok(model.upcast())
        })
    }

    /// Narrows the results down to the word as it now is, asking the server
    /// again if it left items out.
    fn refilter(&self, context: &sourceview::CompletionContext, model: &gio::ListModel) {
        let Some(results) = self
            .imp()
            .results
            .borrow()
            .iter()
            .find(|results| {
                results
                    .model
                    .upgrade()
                    .is_some_and(|shown| shown.upcast_ref::<gio::ListModel>() == model)
            })
            .cloned()
        else {
            return;
        };
        results.refilter(&context.word());
        let (Some(document), Some((_, cursor))) = (self.document(), context.bounds()) else {
            return;
        };
        if results.incomplete.get() {
            let request = document.complete(
                &cursor,
                CompletionContext {
                    trigger_kind: CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS,
                    trigger_character: None,
                },
            );
            let (weak, context) = (Rc::downgrade(&results), context.clone());
            results.request.run(async move {
                let response = request.await;
                if let (Some(response), Some(results)) = (response, weak.upgrade()) {
                    results.replace(response);
                    results.refilter(&context.word());
                }
            });
        }
    }

    fn display(
        &self,
        context: &sourceview::CompletionContext,
        proposal: &sourceview::CompletionProposal,
        cell: &sourceview::CompletionCell,
    ) {
        let Some(proposal) = proposal.downcast_ref::<Proposal>() else {
            return;
        };
        let item = proposal.item();
        match cell.column() {
            sourceview::CompletionColumn::TypedText => {
                let word = glib::casefold(context.word());
                match sourceview::Completion::fuzzy_highlight(&item.label, &word) {
                    Some(attributes) => cell.set_text_with_attributes(&item.label, &attributes),
                    None => cell.set_text(Some(&item.label)),
                }
                // So many characters wide at the most, GtkSourceView cutting
                // it short past that.
                if let Some(label) = cell.widget().and_downcast::<gtk::Label>() {
                    label.set_max_width_chars(WIDTH_CHARS);
                }
                measure_again(cell);
                self.imp().typed.set(Some(cell));
            }
            // All of a proposal's documentation shows beside the list, so it
            // needs no details or comment in it, which leaves the comment's
            // row hidden.
            sourceview::CompletionColumn::Details => {}
            sourceview::CompletionColumn::Comment => {
                // Only the selected proposal shows this: have the server
                // fill it in, as the server may leave out its documentation
                // until then, and so that it is ready if chosen.
                let Some(document) = self.document() else {
                    return;
                };
                let resolution = proposal.resolve(&document);
                let resolved = resolution
                    .as_ref()
                    .and_then(|r| r.peek().cloned().flatten());
                self.show_documentation(
                    cell,
                    describe(&document, resolved.as_deref().unwrap_or(item), item),
                );
                let Some(resolution) = resolution.filter(|r| r.peek().is_none()) else {
                    return;
                };
                // Filled in later, it shows, if the cell still shows this
                // proposal.
                let mut cells = self.imp().cells.borrow_mut();
                cells.retain(|(own, _)| own.upgrade().is_some_and(|own| own != *cell));
                cells.push((cell.downgrade(), proposal.downgrade()));
                drop(cells);
                let (provider, cell, proposal) =
                    (self.downgrade(), cell.downgrade(), proposal.downgrade());
                glib::spawn_future_local(async move {
                    let resolved = resolution.await;
                    let (Some(provider), Some(cell), Some(proposal), Some(resolved)) = (
                        provider.upgrade(),
                        cell.upgrade(),
                        proposal.upgrade(),
                        resolved,
                    ) else {
                        return;
                    };
                    let shows = (provider.imp().cells.borrow().iter()).any(|(own, shown)| {
                        own.upgrade().is_some_and(|own| own == cell)
                            && shown.upgrade().is_some_and(|shown| shown == proposal)
                    });
                    if let (true, Some(document)) = (shows, provider.document()) {
                        let markup = describe(&document, &resolved, proposal.item());
                        provider.show_documentation(&cell, markup);
                    }
                });
            }
            _ => cell.set_text(None),
        }
    }

    /// Shows `markup`, the documentation of the proposal the comment `cell`
    /// is for, beside its list. Without documentation, hides it, unless it is
    /// on the list's left, where it stays, empty, so as not to move the list.
    fn show_documentation(&self, cell: &sourceview::CompletionCell, markup: Option<String>) {
        let (Some(assistant), Some(list)) = (
            cell.ancestor(gtk::Popover::static_type())
                .and_downcast::<gtk::Popover>(),
            cell.parent().and_then(|row| row.parent()),
        ) else {
            return;
        };
        let documentation = (self.imp().documentation.upgrade())
            .filter(|shown| shown.parent().as_ref() == Some(&list))
            .unwrap_or_else(|| self.documentation_area(&assistant, &list));
        let left = list.has_css_class("documentation-left");
        if markup.is_none() && !left {
            documentation.set_visible(false);
            list.remove_css_class("documented");
            return;
        }
        let label = gtk::Label::builder()
            .label(markup.unwrap_or_default())
            .use_markup(true)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .xalign(0.0)
            .yalign(0.0)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        documentation.set_child(Some(&label));
        // As tall at the most as the list is, with as many proposals as it
        // shows at once, scrolling past that. Only then, as a scrolled window
        // is never shorter than a scrollbar it may show, even one that shows
        // only while it scrolls.
        let margins = label.margin_top() + label.margin_bottom();
        let most = list_height(&list).unwrap_or(0).max(margins);
        documentation.set_max_content_height(most);
        let (_, width, _, _) = documentation.measure(gtk::Orientation::Horizontal, -1);
        let (_, height, _, _) = label.measure(gtk::Orientation::Vertical, width - MARGIN * 2);
        documentation.set_vscrollbar_policy(if height + margins > most {
            gtk::PolicyType::Automatic
        } else {
            gtk::PolicyType::Never
        });
        documentation.vadjustment().set_value(0.0);
        documentation.set_visible(true);
        list.add_css_class("documented");
    }

    /// The area for documentation beside `list`, in `assistant`, the
    /// completion's popup, which lays the list out with it, on the list's
    /// right, or on its left if the popup is pushed aside for want of room on
    /// the right, until it hides.
    fn documentation_area(
        &self,
        assistant: &gtk::Popover,
        list: &gtk::Widget,
    ) -> gtk::ScrolledWindow {
        let documentation = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .css_classes(["documentation", "undershoot-top", "undershoot-bottom"])
            .visible(false)
            .build();
        // First, so that the style sheet takes the list to be last, as
        // GtkSourceView's does, rounding it at the bottom.
        documentation.insert_after(list, None::<&gtk::Widget>);
        // So many characters wide, in the popup's font, and the list's margin
        // as wide, for it on the list's left.
        let width = documentation
            .pango_context()
            .metrics(None, None)
            .approximate_char_width()
            * DOCUMENTATION_CHARS
            / pango::SCALE;
        documentation.set_width_request(width);
        set_left_margin(width);
        let beside: Beside = glib::Object::new();
        list.set_layout_manager(Some(beside.clone()));
        assistant.connect_unmap(glib::clone!(
            #[weak]
            list,
            #[weak]
            beside,
            move |_| {
                beside.imp().left.set(false);
                list.remove_css_class("documentation-left");
            }
        ));
        let follow = glib::clone!(
            #[weak(rename_to = provider)]
            self,
            #[weak]
            list,
            #[weak]
            beside,
            #[weak]
            documentation,
            move |assistant: &gtk::Popover| {
                let Some(popup) = assistant.surface().and_downcast::<gdk::Popup>() else {
                    return;
                };
                popup.connect_layout(glib::clone!(
                    #[weak]
                    provider,
                    #[weak]
                    list,
                    #[weak]
                    beside,
                    #[weak]
                    documentation,
                    #[weak]
                    assistant,
                    move |popup, _, _| {
                        let Some(typed) = provider.imp().typed.upgrade() else {
                            return;
                        };
                        if beside.imp().left.get()
                            || !documentation.is_visible()
                            || !pushed(&assistant, popup, &typed)
                        {
                            return;
                        }
                        // Moved as far left as the documentation is wide, as
                        // GtkSourceView moves it once it sees the list's
                        // margin, which it would only once the list changes.
                        beside.imp().left.set(true);
                        list.add_css_class("documentation-left");
                        let (x, y) = assistant.offset();
                        assistant.set_offset(x - documentation.width(), y);
                    }
                ));
            }
        );
        if assistant.is_realized() {
            follow(assistant);
        }
        assistant.connect_realize(move |assistant| follow(assistant));
        self.imp().documentation.set(Some(&documentation));
        documentation
    }

    fn activate(
        &self,
        context: &sourceview::CompletionContext,
        proposal: &sourceview::CompletionProposal,
    ) {
        let (Some(document), Some(bounds), Some(proposal)) = (
            self.document(),
            context.bounds(),
            proposal.downcast_ref::<Proposal>(),
        ) else {
            return;
        };
        let item = proposal.item();
        let Some(resolution) = proposal.resolve(&document) else {
            insert(&document, item, bounds);
            return;
        };
        if let Some(resolved) = resolution.peek() {
            insert(&document, resolved.as_deref().unwrap_or(item), bounds);
            return;
        }
        // The server has yet to answer: insert the item once it has, in place
        // of the word, keeping text typed after it meanwhile.
        let buffer = document.buffer().clone();
        let word = (
            buffer.create_mark(None, &bounds.0, true),
            buffer.create_mark(None, &bounds.1, true),
        );
        let (document, item) = (Rc::downgrade(&document), item.clone());
        glib::spawn_future_local(async move {
            let resolved = resolution.await;
            let bounds = (buffer.iter_at_mark(&word.0), buffer.iter_at_mark(&word.1));
            buffer.delete_mark(&word.0);
            buffer.delete_mark(&word.1);
            if let Some(document) = document.upgrade() {
                insert(&document, resolved.as_deref().unwrap_or(&item), bounds);
            }
        });
    }
}

/// The context of a request made on typing `trigger`, or on asking.
fn trigger_context(trigger: Option<char>) -> CompletionContext {
    CompletionContext {
        trigger_kind: if trigger.is_some() {
            CompletionTriggerKind::TRIGGER_CHARACTER
        } else {
            CompletionTriggerKind::INVOKED
        },
        trigger_character: trigger.map(String::from),
    }
}

/// One request's completions, narrowed down and ranked as the word grows.
struct Results {
    /// Every item the server gave.
    store: gio::ListStore,
    /// The items matching the word, best first, while shown.
    model: glib::WeakRef<gtk::SortListModel>,
    filter: gtk::CustomFilter,
    sorter: gtk::CustomSorter,
    /// The word typed so far, casefolded.
    word: Rc<RefCell<String>>,
    /// Whether the server left items out, to ask again as the word grows.
    incomplete: Cell<bool>,
    /// The request asking again, while under way, which only counts if it
    /// is the latest, as the server can drop the others.
    request: Latest,
}

impl Results {
    /// The results of `response`, with the model showing them.
    fn new(response: Option<CompletionResponse>, word: &str) -> (Rc<Self>, gtk::SortListModel) {
        let word = Rc::new(RefCell::new(String::from(glib::casefold(word))));
        let filter = gtk::CustomFilter::new(glib::clone!(
            #[strong]
            word,
            move |proposal| proposal_of(proposal).matches(&word.borrow())
        ));
        let sorter = gtk::CustomSorter::new(|a, b| proposal_of(a).rank(proposal_of(b)).into());
        let store = gio::ListStore::new::<Proposal>();
        let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let model = gtk::SortListModel::new(Some(filtered), Some(sorter.clone()));
        let results = Rc::new(Self {
            model: model.downgrade(),
            store,
            filter,
            sorter,
            word,
            incomplete: Cell::new(false),
            request: Latest::default(),
        });
        if let Some(response) = response {
            results.replace(response);
        }
        (results, model)
    }

    fn replace(&self, response: CompletionResponse) {
        let (items, incomplete) = match response {
            CompletionResponse::Array(items) => (items, false),
            CompletionResponse::List(list) => (list.items, list.is_incomplete),
        };
        let proposals: Vec<Proposal> = items.into_iter().map(Proposal::new).collect();
        self.store.splice(0, self.store.n_items(), &proposals);
        self.incomplete.set(incomplete);
    }

    /// Narrows the items down to those matching `word`, and ranks them.
    fn refilter(&self, word: &str) {
        let word: String = glib::casefold(word).into();
        let narrower = word.starts_with(self.word.borrow().as_str());
        self.word.replace(word);
        // Only a narrower word leaves the scores of the other items alone.
        self.filter.changed(if narrower {
            gtk::FilterChange::MoreStrict
        } else {
            gtk::FilterChange::Different
        });
        self.sorter.changed(gtk::SorterChange::Different);
    }
}

impl Proposal {
    fn new(item: CompletionItem) -> Self {
        let proposal: Self = glib::Object::new();
        proposal
            .imp()
            .item
            .set(item)
            .unwrap_or_else(|_| unreachable!("the item is set once"));
        proposal
    }

    fn item(&self) -> &CompletionItem {
        self.imp().item.get().expect("proposals hold items")
    }

    /// The item as the server fills it in, asked for the first time, if the
    /// server may have left something out.
    fn resolve(&self, document: &Document) -> Option<Resolution> {
        let resolution = &self.imp().resolution;
        if resolution.get().is_none() {
            let request = document.resolve(self.item())?;
            let shared = async move { request.await.map(Rc::new) }
                .boxed_local()
                .shared();
            resolution
                .set(shared)
                .unwrap_or_else(|_| unreachable!("the resolution is set once"));
        }
        resolution.get().cloned()
    }

    /// Whether the item matches `word`, as a fuzzy match, noting how well.
    fn matches(&self, word: &str) -> bool {
        let item = self.item();
        let text = item.filter_text.as_deref().unwrap_or(&item.label);
        let score = sourceview::Completion::fuzzy_match(Some(text), word);
        self.imp().score.set(score.unwrap_or(u32::MAX));
        score.is_some()
    }

    /// Better matches first, then in the server's order.
    fn rank(&self, other: &Self) -> Ordering {
        self.imp()
            .score
            .get()
            .cmp(&other.imp().score.get())
            .then_with(|| sort_key(self.item()).cmp(sort_key(other.item())))
    }
}

/// Where the server ranks `item` among its others.
fn sort_key(item: &CompletionItem) -> &str {
    item.sort_text.as_deref().unwrap_or(&item.label)
}

fn proposal_of(object: &glib::Object) -> &Proposal {
    object
        .downcast_ref()
        .expect("completion models hold proposals")
}

/// What `item` is, as Pango markup: its signature, in the file's language,
/// then all its documentation, set out, if there is any.
fn describe(
    document: &Document,
    item: &CompletionItem,
    original: &CompletionItem,
) -> Option<String> {
    let mut parts = Vec::new();
    // As the server sent it at first, should it leave it out in filling the
    // item in.
    let detail = (item.detail.as_deref())
        .or(original.detail.as_deref())
        .filter(|detail| !detail.trim().is_empty());
    if let Some(detail) = detail {
        parts.push(document.code(detail));
    }
    let documentation = item
        .documentation
        .as_ref()
        .map(|documentation| match documentation {
            Documentation::String(text) => (text.trim(), false),
            Documentation::MarkupContent(markup) => {
                (markup.value.trim(), markup.kind == MarkupKind::Markdown)
            }
        });
    match documentation {
        Some(("", _)) | None => {}
        Some((text, true)) => parts.extend(document.markdown(text)),
        Some((text, false)) => parts.push(glib::markup_escape_text(text).into()),
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// Sets the margin of the completion list on the documentation's right, as
/// wide as the documentation, `width` pixels: `GtkSourceView` keeps the list
/// level with the word it completes only by the margins of the widgets it is
/// in, which a style sheet gives.
fn set_left_margin(width: i32) {
    thread_local! {
        static STYLE: (gtk::CssProvider, Cell<i32>) = {
            let provider = gtk::CssProvider::new();
            if let Some(display) = gdk::Display::default() {
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
            (provider, Cell::new(0))
        };
    }
    STYLE.with(|(provider, shown)| {
        if shown.replace(width) != width {
            provider.load_from_string(&format!(
                "GtkSourceAssistant.completion box.documentation-left \
                 > scrolledwindow:not(.documentation) {{ margin-left: {width}px; }}"
            ));
        }
    });
}

/// Whether the completion's popup `assistant`, shown in `popup`, is pushed
/// aside from the word it completes, which the proposals' text, as in the
/// cell `typed`, would otherwise be level with, for want of room on screen.
fn pushed(
    assistant: &gtk::Popover,
    popup: &gdk::Popup,
    typed: &sourceview::CompletionCell,
) -> bool {
    let (Some(view), (true, word), Some(text)) = (
        assistant.parent(),
        assistant.pointing_to(),
        typed.compute_point(assistant, &graphene::Point::zero()),
    ) else {
        return false;
    };
    let Some(root) = view.root() else {
        return false;
    };
    #[expect(clippy::cast_precision_loss, reason = "pixels fit")]
    let Some(word) = view.compute_point(&root, &graphene::Point::new(word.x() as f32, 0.0)) else {
        return false;
    };
    // In the surfaces' coordinates, those of the popup relative to the
    // window's.
    let (window_x, _) = root.surface_transform();
    let (popup_x, _) = assistant.surface_transform();
    let word = window_x + f64::from(word.x());
    let text = f64::from(popup.position_x()) + popup_x + f64::from(text.x());
    text < word - PUSHED
}

/// Has the list showing the proposal's text in `cell` measured again once
/// laid out, so that it is as tall and wide as its proposals, as
/// `GtkSourceView` fills its rows in while laying it out, but measures it again
/// only once something else changes.
fn measure_again(cell: &sourceview::CompletionCell) {
    if let Some(list) = cell.ancestor(gtk::ScrolledWindow::static_type()) {
        glib::idle_add_local_once(move || list.queue_resize());
    }
}

impl Beside {
    /// The children of the popup's `widget` laid out, the documentation and
    /// the others, which make up the list, one above the other.
    fn children(widget: &gtk::Widget) -> (Option<gtk::Widget>, Vec<gtk::Widget>) {
        let mut documentation = None;
        let mut others = Vec::new();
        let mut child = widget.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if !widget.should_layout() {
                continue;
            }
            if widget.has_css_class("documentation") {
                documentation = Some(widget);
            } else {
                others.push(widget);
            }
        }
        (documentation, others)
    }

    fn measure_beside(&self, widget: &gtk::Widget, orientation: gtk::Orientation) -> (i32, i32) {
        let (documentation, others) = Self::children(widget);
        let sizes = others
            .iter()
            .map(|child| child.measure(orientation, -1))
            .map(|(minimum, natural, _, _)| (minimum, natural));
        let list = match orientation {
            gtk::Orientation::Horizontal => sizes.fold((0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1))),
            _ => sizes.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        };
        let Some(documentation) = documentation else {
            return list;
        };
        let (_, width, _, _) = documentation.measure(gtk::Orientation::Horizontal, -1);
        let (minimum, natural, _, _) = documentation.measure(
            orientation,
            match orientation {
                gtk::Orientation::Horizontal => -1,
                _ => width,
            },
        );
        match orientation {
            // On the left, over the list's margin.
            gtk::Orientation::Horizontal if self.imp().left.get() => list,
            gtk::Orientation::Horizontal => (list.0 + minimum, list.1 + natural),
            _ => (list.0.max(minimum), list.1.max(natural)),
        }
    }

    fn allocate_beside(&self, widget: &gtk::Widget, width: i32, height: i32) {
        let (documentation, others) = Self::children(widget);
        let documentation_width = documentation.as_ref().map_or(0, |documentation| {
            documentation.measure(gtk::Orientation::Horizontal, -1).1
        });
        let left = self.imp().left.get();
        let list_width = if left {
            width
        } else {
            width - documentation_width
        };
        if let Some(documentation) = documentation {
            let x = if left { 0 } else { list_width };
            documentation.allocate(documentation_width, height, -1, Some(at(x, 0)));
        }
        // One above the other, the first taking what the others leave, or
        // only what it needs if the documentation is taller, as the list
        // finds which proposal is clicked from its height. Its last proposal
        // then is not in the popup's corner, to be rounded as that is.
        let heights: Vec<i32> = others
            .iter()
            .map(|child| child.measure(gtk::Orientation::Vertical, list_width).1)
            .collect();
        let rest = height - heights.iter().skip(1).sum::<i32>();
        let shorter = heights.first().is_some_and(|&first| first < rest);
        if shorter {
            widget.add_css_class("documentation-taller");
        } else {
            widget.remove_css_class("documentation-taller");
        }
        let mut y = 0;
        for (index, child) in others.iter().enumerate() {
            let child_height = if index == 0 && !shorter {
                rest
            } else {
                heights[index]
            };
            child.allocate(list_width, child_height, -1, Some(at(0, y)));
            y += child_height;
        }
    }
}

/// How tall the list in `list`, the completion's popup's box, is with as many
/// proposals as it shows at once, if it has one.
fn list_height(list: &gtk::Widget) -> Option<i32> {
    let mut child = list.first_child();
    while let Some(widget) = child {
        if let Some(scrolled) = widget.downcast_ref::<gtk::ScrolledWindow>()
            && !scrolled.has_css_class("documentation")
        {
            let rows = scrolled.child()?;
            let row = rows.first_child()?.first_child()?;
            let shown = i32::try_from(rows.property::<u32>("n-rows")).ok()?;
            let (_, height, _, _) = row.measure(gtk::Orientation::Vertical, -1);
            return Some(height * shown);
        }
        child = widget.next_sibling();
    }
    None
}

/// Where a child is, `x` and `y` pixels into its parent.
#[expect(clippy::cast_precision_loss, reason = "pixels fit")]
fn at(x: i32, y: i32) -> gsk::Transform {
    gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32))
}

/// Inserts `item` in place of the word between `bounds`, with the item's other
/// edits, such as imports, as one undoable action.
fn insert(document: &Document, item: &CompletionItem, bounds: (gtk::TextIter, gtk::TextIter)) {
    let (buffer, view, encoding) = (document.buffer(), document.view(), document.encoding());
    let (word, cursor) = bounds;
    // Typing may have gone on while the server filled the item in.
    let moved_on = buffer.iter_at_mark(&buffer.get_insert()) != cursor;
    // The server's edit is for the text it was asked about: it extends over
    // what has been typed since.
    let (start, end, text) = match &item.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => (edit.range.start, edit.range.end, &edit.new_text),
        Some(CompletionTextEdit::InsertAndReplace(edit)) => {
            (edit.insert.start, edit.insert.end, &edit.new_text)
        }
        None => {
            let text = item.insert_text.as_ref().unwrap_or(&item.label);
            (encoding.position(&word), encoding.position(&cursor), text)
        }
    };
    let (mut start, mut end) = (
        encoding.iter_at(buffer, start),
        max(encoding.iter_at(buffer, end), cursor),
    );
    let word_start = start.offset();
    let plain: &gtk::TextBuffer = buffer.upcast_ref();
    // The item's other edits, last first, those after the word ahead of
    // those before it.
    let others = actions::mark(
        plain,
        encoding,
        item.additional_text_edits.as_deref().unwrap_or_default(),
    );
    let after = (others.iter())
        .take_while(|(start, ..)| buffer.iter_at_mark(start).offset() > word_start)
        .count();

    buffer.begin_user_action();
    // The word goes first, for undoing to come back to it, and the item's
    // text last, as a snippet takes any later edit for its own: after what
    // the other edits insert where the word began, and before what they
    // insert where it ended.
    buffer.delete(&mut start, &mut end);
    let mut others = others.into_iter();
    let place = buffer.create_mark(None, &start, true);
    for (start, end, text) in others.by_ref().take(after) {
        actions::replace(plain, &start, &end, text);
    }
    let at = buffer.iter_at_mark(&place);
    buffer.delete_mark(&place);
    let place = buffer.create_mark(None, &at, false);
    for (start, end, text) in others {
        actions::replace(plain, &start, &end, text);
    }
    let mut iter = buffer.iter_at_mark(&place);
    buffer.delete_mark(&place);
    match item.insert_text_format {
        Some(InsertTextFormat::SNIPPET) => match sourceview::Snippet::new_parsed(text) {
            // Its fields are for filling in, unless typing has moved on.
            Ok(snippet) if !moved_on => view.push_snippet(&snippet, Some(&mut iter)),
            _ => buffer.insert(&mut iter, &snippet_text(text)),
        },
        _ => buffer.insert(&mut iter, text),
    }
    buffer.end_user_action();
}

/// The text a snippet inserts, without its tab stops: placeholders become
/// their default text, and choices their first option.
fn snippet_text(snippet: &str) -> String {
    let mut text = String::new();
    expand(&mut snippet.chars().peekable(), &mut text, false);
    text
}

fn expand(chars: &mut Peekable<Chars<'_>>, text: &mut String, nested: bool) {
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                Some(&next) if matches!(next, '$' | '}' | '\\' | ',' | '|') => {
                    text.push(next);
                    chars.next();
                }
                _ => text.push('\\'),
            },
            '$' => match chars.peek() {
                Some('{') => {
                    chars.next();
                    while chars
                        .next_if(|&c| c.is_alphanumeric() || c == '_')
                        .is_some()
                    {}
                    match chars.next() {
                        Some(':') => expand(chars, text, true),
                        Some('|') => choose(chars, text),
                        _ => {}
                    }
                }
                Some(&c) if c.is_alphanumeric() || c == '_' => {
                    while chars
                        .next_if(|&c| c.is_alphanumeric() || c == '_')
                        .is_some()
                    {}
                }
                _ => text.push('$'),
            },
            '}' if nested => return,
            c => text.push(c),
        }
    }
}

/// Keeps the first option of a choice, skipping the rest and its end.
fn choose(chars: &mut Peekable<Chars<'_>>, text: &mut String) {
    let mut first = true;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next()
                    && first
                {
                    text.push(next);
                }
            }
            ',' => first = false,
            '|' => {
                chars.next_if_eq(&'}');
                return;
            }
            c if first => text.push(c),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::snippet_text;

    #[test]
    fn snippets_become_their_default_text() {
        assert_eq!(snippet_text("hello($0)"), "hello()");
        assert_eq!(
            snippet_text("call(${1:name}, ${2:count})$0"),
            "call(name, count)"
        );
        assert_eq!(snippet_text("${1:outer ${2:inner}}"), "outer inner");
        assert_eq!(snippet_text("${1|one,two|} \\$5 \\}"), "one $5 }");
        assert_eq!(snippet_text("$TM_FILENAME ${2} $"), "  $");
    }
}
