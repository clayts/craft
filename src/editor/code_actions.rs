//! Code actions: the right-click menu's submenu of what the language server
//! and linters offer to do at the cursor, or with the selection.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::editor::Editor;
use crate::lsp::Action;
use crate::ui::Latest;

/// A view's submenu of code actions, and the actions in it.
#[derive(Clone)]
pub struct Offered(Rc<Inner>);

struct Inner {
    menu: gio::Menu,
    actions: RefCell<Vec<Option<Action>>>,
    /// Asks for the actions, which is moot once the text, or the selection,
    /// changes.
    request: Latest,
    /// The selection, or the cursor, the actions are for, by offsets.
    at: Cell<Option<(i32, i32)>>,
    /// Whether the submenu says that there are none.
    says_none: Cell<bool>,
}

/// How many characters of an action's title show, at the most, as the
/// submenu is as wide as its widest title.
const TITLE_CHARS: usize = 80;

impl Offered {
    /// The submenu for `view`'s menu. Editing the text, or moving the cursor
    /// or the selection, empties it, as its actions are for the text as it
    /// was, where it was.
    pub fn new(view: &sourceview::View) -> Self {
        let offered = Self(Rc::new(Inner {
            menu: gio::Menu::new(),
            actions: RefCell::default(),
            request: Latest::default(),
            at: Cell::default(),
            says_none: Cell::new(false),
        }));
        let perform = gio::SimpleAction::new("perform", Some(glib::VariantTy::UINT32));
        perform.connect_activate(glib::clone!(
            #[strong]
            offered,
            move |_, index| {
                let index = index.and_then(u32::from_variant).unwrap_or(u32::MAX);
                let action =
                    (offered.0.actions.borrow_mut().get_mut(index as usize)).and_then(Option::take);
                if let Some(action) = action {
                    glib::spawn_future_local(action.perform());
                }
            }
        ));
        // Disabled, for the submenu's messages.
        let say = gio::SimpleAction::new("say", None);
        say.set_enabled(false);
        let group = gio::SimpleActionGroup::new();
        group.add_action(&perform);
        group.add_action(&say);
        view.insert_action_group("code", Some(&group));
        offered.withdraw();
        let buffer = view.buffer();
        buffer.connect_changed(glib::clone!(
            #[strong]
            offered,
            move |_| offered.withdraw()
        ));
        buffer.connect_mark_set(glib::clone!(
            #[strong]
            offered,
            move |buffer, _, mark| {
                let moved = (*mark == buffer.get_insert() || *mark == buffer.selection_bound())
                    && (offered.0.at.get()).is_some_and(|at| at != bounds(buffer));
                if moved {
                    offered.withdraw();
                }
            }
        ));
        offered
    }

    /// The item of the view's menu that opens the submenu.
    pub fn item(&self) -> gio::MenuItem {
        gio::MenuItem::new_submenu(Some("Code _Actions"), &self.0.menu)
    }

    /// Asks what `editor`'s server and linters offer to do with its
    /// selection, or at its cursor, and lists it, preferred actions first.
    pub fn offer(&self, editor: &Editor) {
        self.withdraw();
        let documents = editor.documents();
        if documents.is_empty() {
            return;
        }
        let (start, end) = editor.selection();
        let requests: Vec<_> = (documents.iter())
            .map(|document| document.code_actions(&start, &end))
            .collect();
        let request = async move {
            (futures_util::future::join_all(requests).await.into_iter())
                .flatten()
                .collect::<Vec<_>>()
        };
        let inner = &self.0;
        inner.at.set(Some(bounds(editor.buffer().upcast_ref())));
        inner.says_none.set(false);
        inner.say("Loading…");
        let inner = Rc::downgrade(inner);
        self.0.request.run(async move {
            let mut actions = request.await;
            let Some(inner) = inner.upgrade() else {
                return;
            };
            if actions.is_empty() {
                inner.says_none.set(true);
                inner.say("None");
                return;
            }
            actions.sort_by_key(|action| !action.is_preferred());
            inner.menu.remove_all();
            for (index, action) in (0_u32..).zip(&actions) {
                let title = shortened(action.title());
                // Underscores are mnemonics in menus, unless doubled.
                let item = gio::MenuItem::new(Some(&title.replace('_', "__")), None);
                item.set_action_and_target_value(Some("code.perform"), Some(&index.to_variant()));
                inner.menu.append_item(&item);
            }
            inner
                .actions
                .replace(actions.into_iter().map(Some).collect());
        });
    }

    /// Has the submenu say there are no actions, and any answer on its way
    /// go unheeded.
    fn withdraw(&self) {
        let inner = &self.0;
        inner.request.cancel();
        inner.at.set(None);
        inner.actions.take();
        if !inner.says_none.replace(true) {
            inner.say("None");
        }
    }
}

impl Inner {
    /// Has the submenu say `text`, alone.
    fn say(&self, text: &str) {
        self.menu.remove_all();
        self.menu
            .append_item(&gio::MenuItem::new(Some(text), Some("code.say")));
    }
}

/// Where the selection, or else the cursor, is in `buffer`, by offsets.
fn bounds(buffer: &gtk::TextBuffer) -> (i32, i32) {
    let (start, end) = (
        buffer.iter_at_mark(&buffer.get_insert()),
        buffer.iter_at_mark(&buffer.selection_bound()),
    );
    (start.offset(), end.offset())
}

/// `title`, cut short with an ellipsis past [`TITLE_CHARS`] characters.
fn shortened(title: &str) -> String {
    if title.chars().count() <= TITLE_CHARS {
        return title.to_owned();
    }
    let mut short: String = title.chars().take(TITLE_CHARS - 1).collect();
    short.push('…');
    short
}
