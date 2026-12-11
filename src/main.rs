//! Craft: a code editor.

mod config;
mod diff;
mod editor;
mod git;
mod lsp;
mod scheme;
mod sidebar;
mod theme;
mod ui;
mod viewer;
mod window;

use std::cell::RefCell;

use adw::prelude::*;
use gtk::{gio, glib};

use window::Window;

const APP_ID: &str = "io.github.clayts.Craft";

thread_local! {
    /// What is wrong with the configuration, until the first window shows it.
    static CONFIG_ERRORS: RefCell<Vec<String>> = RefCell::default();
}

fn take_config_errors() -> Vec<String> {
    CONFIG_ERRORS.take()
}

fn main() -> glib::ExitCode {
    // Builder's icons for kinds of files, under the application's icon path.
    gio::resources_register_include!("icons.gresource").expect("the icons are valid");
    // Each run keeps its own windows, and the environment it was started in.
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.add_main_option(
        "debug",
        glib::Char::from(b'd'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Show GTK's and its libraries' warnings",
        None,
    );
    app.connect_handle_local_options(|_, options| {
        if !options.contains("debug") {
            quiet();
        }
        // On to opening what was asked for.
        std::ops::ControlFlow::Continue(())
    });
    app.connect_startup(startup);
    app.connect_activate(|app| Window::new(app).present());
    app.connect_open(|app, files, _hint| open(app, files));
    app.run()
}

fn startup(app: &adw::Application) {
    sourceview::init();
    libspelling::init();
    let style = gtk::CssProvider::new();
    style.load_from_string(include_str!("style.css"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &style,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        scheme::provide_colors(&display);
    }
    // Closing each window, rather than quitting outright, lets windows with
    // unsaved changes ask first.
    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &adw::Application, _, _| app.windows().iter().for_each(gtk::Window::close))
        .build();
    app.add_action_entries([quit]);
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    CONFIG_ERRORS.replace(
        (config::error().into_iter())
            .chain(theme::errors().iter().map(String::as_str))
            .map(str::to_owned)
            .chain(scheme::errors())
            .chain(lsp::config_errors())
            .collect(),
    );
    let style = match config::get().theme.style {
        config::Style::System => None,
        config::Style::Light => Some(adw::ColorScheme::ForceLight),
        config::Style::Dark => Some(adw::ColorScheme::ForceDark),
    };
    if let Some(style) = style {
        adw::StyleManager::default().set_color_scheme(style);
    }
}

/// Leaves out what GTK and its libraries log, which says nothing a user can act
/// on, but for the error that ends the editor, so that it says why.
fn quiet() {
    glib::log_set_writer_func(|level, fields| {
        if level == glib::LogLevel::Error {
            glib::log_writer_default(level, fields)
        } else {
            glib::LogWriterOutput::Handled
        }
    });
}

/// Opens each directory as a project in a window of its own, then the files
/// as tabs in the last of those windows, or else in a new one.
fn open(app: &adw::Application, files: &[gio::File]) {
    let (dirs, files): (Vec<_>, Vec<_>) = files.iter().cloned().partition(|file| {
        file.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            == gio::FileType::Directory
    });
    let mut last = None;
    for dir in &dirs {
        let window = Window::new(app);
        window.set_project(dir);
        window.present();
        last = Some(window);
    }
    if !files.is_empty() {
        let window = last.unwrap_or_else(|| Window::new(app));
        window.open_files(files);
        window.present();
    }
}
