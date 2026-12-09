//! Helpers the interface shares: popovers, prompts, menus, signal handlers,
//! tasks, timers, and how files are named to the user.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

/// Shows `popover` from `widget`, unparenting it once closed.
pub fn pop_up(popover: &impl IsA<gtk::Popover>, widget: &impl IsA<gtk::Widget>) {
    let popover: &gtk::Popover = popover.upcast_ref();
    popover.set_parent(widget);
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        // Later, as whatever closed it may still use it, unless a parent being
        // destroyed has let it go by then.
        glib::idle_add_local_once(move || {
            if popover.parent().is_some() {
                popover.unparent();
            }
        });
    });
    popover.popup();
}

/// A popover asking for text in `entry`, taken by Enter or by a suggested
/// button labelled `label`, once the caller makes the button sensitive.
/// Returns the popover, its content, to add to, and the button.
pub fn prompt(entry: &gtk::Entry, label: &str) -> (gtk::Popover, gtk::Box, gtk::Button) {
    entry.set_activates_default(true);
    let button = gtk::Button::builder()
        .label(label)
        .use_underline(true)
        .sensitive(false)
        .css_classes(["suggested-action"])
        .build();
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.append(entry);
    line.append(&button);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    content.append(&line);
    let popover = gtk::Popover::builder()
        .child(&content)
        .default_widget(&button)
        .position(gtk::PositionType::Bottom)
        .build();
    (popover, content, button)
}

/// A gesture showing the menu that `menu` gives for a widget, if any, where
/// it is right-clicked.
pub fn menu_on_click(
    menu: impl Fn(&gtk::Widget) -> Option<gio::Menu> + 'static,
) -> gtk::GestureClick {
    let click = gtk::GestureClick::builder()
        .button(gdk::BUTTON_SECONDARY)
        .build();
    click.connect_pressed(move |click, _, x, y| {
        let Some(widget) = click.widget() else {
            return;
        };
        let Some(menu) = menu(&widget) else {
            return;
        };
        click.set_state(gtk::EventSequenceState::Claimed);
        #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
        let at = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
        let popover = gtk::PopoverMenu::builder()
            .menu_model(&menu)
            .has_arrow(false)
            .halign(gtk::Align::Start)
            .pointing_to(&at)
            .build();
        pop_up(&popover, &widget);
    });
    click
}

/// A signal handler calling `method` on `object` while it lives.
pub fn calls<O: glib::object::ObjectType, T>(object: &O, method: fn(&O)) -> impl Fn(&T) + 'static {
    let object = object.downgrade();
    move |_| {
        if let Some(object) = object.upgrade() {
            method(&object);
        }
    }
}

/// A task of which only the latest counts: running one aborts the one
/// before, as does dropping this.
#[derive(Default)]
pub struct Latest(RefCell<Option<glib::JoinHandle<()>>>);

impl Latest {
    pub fn run(&self, task: impl Future<Output = ()> + 'static) {
        self.replace(Some(glib::spawn_future_local(task)));
    }

    pub fn cancel(&self) {
        self.replace(None);
    }

    fn replace(&self, task: Option<glib::JoinHandle<()>>) {
        if let Some(earlier) = self.0.replace(task) {
            earlier.abort();
        }
    }
}

impl Drop for Latest {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A restartable timeout, calling what it was last started with unless
/// stopped or dropped first.
#[derive(Default)]
pub struct Timer(Rc<RefCell<Option<glib::SourceId>>>);

impl Timer {
    /// Calls `f` after `delay`, in place of any call waiting.
    pub fn start(&self, delay: Duration, f: impl FnOnce() + 'static) {
        let waiting = Rc::downgrade(&self.0);
        let source = glib::timeout_add_local_once(delay, move || {
            if let Some(waiting) = waiting.upgrade() {
                waiting.take();
            }
            f();
        });
        if let Some(earlier) = self.0.replace(Some(source)) {
            earlier.remove();
        }
    }

    pub fn stop(&self) {
        if let Some(waiting) = self.0.take() {
            waiting.remove();
        }
    }

    pub fn is_waiting(&self) -> bool {
        self.0.borrow().is_some()
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Asks in a dialog over `widget`, with `heading` and `body`, whether to do
/// what a destructive button, `label`, does. Returns whether to.
pub async fn confirm(
    widget: &impl IsA<gtk::Widget>,
    heading: &str,
    body: &str,
    label: &str,
) -> bool {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", "_Cancel"), ("confirm", label)]);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.choose_future(Some(widget)).await == "confirm"
}

/// The icons of what stages changes, unstages them, discards them, and goes
/// to them.
pub const STAGE_ICON: &str = "craft-stage-symbolic";
pub const UNSTAGE_ICON: &str = "craft-unstage-symbolic";
pub const DISCARD_ICON: &str = "craft-discard-symbolic";
pub const GO_TO_ICON: &str = "adw-external-link-symbolic";

/// The style of a button made with [`click_twice`], clicked once: a
/// destructive button's.
const ARMED: &str = "destructive-action";

/// Makes `button` one to click twice: clicked, it turns red, and clicked
/// again, it does `act`, unless the pointer has left it between, when it
/// turns back. Not the focus, which a list takes from it as it is pressed.
pub fn click_twice(button: &gtk::Button, act: impl Fn(&gtk::Button) + 'static) {
    button.connect_clicked(move |button| {
        if button.has_css_class(ARMED) {
            button.remove_css_class(ARMED);
            act(button);
        } else {
            button.add_css_class(ARMED);
        }
    });
    let motion = gtk::EventControllerMotion::new();
    motion.connect_leave(|motion| {
        if let Some(button) = motion.widget() {
            button.remove_css_class(ARMED);
        }
    });
    button.add_controller(motion);
}

/// Turns `button`, made with [`click_twice`], back from red, as what it
/// would act on changes.
pub fn disarm(button: &gtk::Button) {
    button.remove_css_class(ARMED);
}

/// Shows all of `text`, a failure of `what`, such as a server, in a dialog
/// over `parent`, to read or copy.
pub fn details(parent: &impl IsA<gtk::Widget>, what: &str, text: &str) {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .xalign(0.0)
        .build();
    let dialog = adw::AlertDialog::builder()
        .heading(what)
        .extra_child(&label)
        .build();
    dialog.add_responses(&[("copy", "_Copy"), ("close", "_Close")]);
    dialog.set_default_response(Some("close"));
    let text = text.to_owned();
    dialog.connect_response(Some("copy"), move |dialog, _| {
        dialog.clipboard().set_text(&text);
    });
    dialog.present(Some(parent));
}

/// `file`'s path, with the home folder as `~`, or else its URI.
pub fn location(file: &gio::File) -> String {
    let path = file.parse_name().to_string();
    match path.strip_prefix(&*glib::home_dir().to_string_lossy()) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path,
    }
}

/// The name of `file` as shown to the user.
pub fn display_name(file: &gio::File) -> String {
    file.basename().map_or_else(
        || file.uri().into(),
        |name| glib::filename_display_name(name).into(),
    )
}

/// Runs `test` on GTK's thread, with `GtkSourceView` ready, unless there is
/// no display for GTK, as in a build's sandbox.
#[cfg(test)]
pub fn with_gtk(test: impl FnOnce() + Send + std::panic::UnwindSafe + 'static) {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("skipped, as GTK has no display");
        return;
    }
    gtk::test_synced(|| {
        sourceview::init();
        test();
    });
}
