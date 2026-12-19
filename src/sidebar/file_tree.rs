//! The project's file tree, loaded lazily and kept up to date, leaving out
//! what git ignores. Each row has a menu to move or rename its file, or to
//! trash it, and can be dragged onto a folder to move it there.

mod dragging;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib, pango};

use crate::git;
use crate::sidebar::listing::{self, list_item};
use crate::ui::{display_name, menu_on_click};
use crate::window::{Window, moving};

/// The file attributes the tree reads. `standard::name` is required for
/// directory lists to resolve their children.
const ATTRIBUTES: &str =
    "standard::name,standard::display-name,standard::type,standard::fast-content-type";

/// Version control metadata, never shown.
pub const HIDDEN: [&str; 3] = [".git", ".hg", ".svn"];

/// A list view of the files under `root`, which calls `on_open` with each
/// regular file the user clicks or otherwise activates, and `on_change`
/// whenever a file comes or goes, by any means, in a folder it has loaded.
pub fn new(
    root: &gio::File,
    on_open: impl Fn(gio::File) + 'static,
    on_change: impl Fn() + 'static,
) -> gtk::ListView {
    let project = root.clone();
    let filter = gtk::CustomFilter::new(|_| false);
    let ignores = git::Ignores::new(glib::clone!(
        #[weak]
        filter,
        move || filter.changed(gtk::FilterChange::Different)
    ));
    filter.set_filter_func(glib::clone!(
        #[strong]
        ignores,
        move |item| {
            let info = info(item);
            !HIDDEN.contains(&info.display_name().as_str())
                && !(file(info).path()).is_some_and(|path| ignores.ignores(&path))
        }
    ));
    let sorter = gtk::MultiSorter::new();
    sorter.append(gtk::NumericSorter::new(Some(info_expression(|info| {
        info.file_type() != gio::FileType::Directory
    }))));
    sorter.append(
        gtk::StringSorter::builder()
            .expression(info_expression(gio::FileInfo::display_name))
            .collation(gtk::Collation::Filename)
            .build(),
    );

    let on_change: Changed = Rc::new(on_change);
    let root = directory(root, &filter, &sorter, &on_change);
    let tree = gtk::TreeListModel::new(root, false, false, move |item| {
        let info = info(item);
        (info.file_type() == gio::FileType::Directory)
            .then(|| directory(&file(info), &filter, &sorter, &on_change))
    });

    let target: Target = Rc::default();
    let factory = factory(&target);

    let view = listing::view(&tree, &factory);
    view.insert_action_group("tree", Some(&actions(&target)));
    view.add_controller(dragging::target(&view, &project));
    view.connect_activate(move |_, position| {
        let Some(row) = tree.row(position) else {
            return;
        };
        let item = row.item().expect("rows hold items");
        let info = info(&item);
        match info.file_type() {
            gio::FileType::Directory => row.set_expanded(!row.is_expanded()),
            gio::FileType::Regular => on_open(file(info)),
            _ => {}
        }
    });
    view
}

/// The file whose menu was last opened, and its row, for the menu's actions.
type Target = Rc<RefCell<Option<(gio::FileInfo, gtk::Widget)>>>;

/// What a row's menu does with the file in the row.
type Action = fn(&gio::FileInfo, &gtk::Widget);

/// The actions of a row's menu, on the file it is for.
fn actions(target: &Target) -> gio::SimpleActionGroup {
    let group = gio::SimpleActionGroup::new();
    let actions: [(&str, Action); 2] = [("move", move_to), ("trash", trash)];
    for (name, f) in actions {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(glib::clone!(
            #[strong]
            target,
            move |_, _| {
                if let Some((info, row)) = target.borrow().clone() {
                    f(&info, &row);
                }
            }
        ));
        group.add_action(&action);
    }
    group
}

/// The menu of `row`, making its file the one the menu's actions are on.
fn menu(target: &Target, row: &gtk::Widget) -> Option<gio::Menu> {
    let item = row.downcast_ref::<gtk::TreeExpander>()?.item()?;
    target.replace(Some((info(&item).clone(), row.clone())));
    let menu = gio::Menu::new();
    menu.append(Some("_Move or Rename…"), Some("tree.move"));
    menu.append(Some("Move to _Trash"), Some("tree.trash"));
    Some(menu)
}

/// Asks where to move the file `info` is of, from its row, and under what
/// name, as a path from the project's folder, then moves it there, making
/// the folders it goes into, and has its tabs edit it there, the language
/// servers first updating what refers to it, such as imports, where they
/// would and the dialog is left ticked to.
fn move_to(info: &gio::FileInfo, row: &gtk::Widget) {
    let Some(win) = row.root().and_downcast::<Window>() else {
        return;
    };
    let Some(root) = win.project() else {
        return;
    };
    let file = file(info);
    let folder = info.file_type() == gio::FileType::Directory;
    let entry = gtk::Entry::builder()
        .text(shown(&root, &file))
        .activates_default(true)
        .width_chars(32)
        .hexpand(true)
        .build();
    let choose = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text("Choose Folder")
        .build();
    let line = gtk::Box::builder().css_classes(["linked"]).build();
    line.append(&entry);
    line.append(&choose);
    let problem = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .css_classes(["caption", "error"])
        .build();
    let update = imports_check(&win, &file, folder);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&line);
    content.append(&problem);
    content.append(&update);
    let dialog = adw::AlertDialog::builder()
        .heading(if folder {
            "Move or Rename Folder"
        } else {
            "Move or Rename File"
        })
        .body(format!(
            "Where “{}” goes, from the project's folder, and under what name",
            display_name(&file)
        ))
        .extra_child(&content)
        .build();
    dialog.add_responses(&[("cancel", "_Cancel"), ("move", "_Rename")]);
    dialog.set_response_appearance("move", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("move"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("move", false);
    entry.connect_changed(glib::clone!(
        #[strong]
        file,
        #[strong]
        root,
        #[weak]
        dialog,
        #[weak]
        problem,
        move |entry| {
            let target = destination(&root, &file, &entry.text());
            check_place(&dialog, &problem, &file, target.as_ref(), folder);
        }
    ));
    choose.connect_clicked(glib::clone!(
        #[strong]
        file,
        #[strong]
        root,
        #[weak]
        entry,
        #[weak]
        win,
        move |_| choose_folder(&win, &entry, &root, &file)
    ));
    dialog.connect_response(
        Some("move"),
        glib::clone!(
            #[strong]
            file,
            #[weak]
            entry,
            #[weak]
            update,
            #[weak]
            win,
            move |_, _| {
                let Some(target) = destination(&root, &file, &entry.text()) else {
                    return;
                };
                let update = update.get_visible() && update.is_active();
                let file = file.clone();
                glib::spawn_future_local(async move {
                    moving::relocate(&win, &file, &target, folder, update).await;
                });
            }
        ),
    );
    select_name(&entry, folder);
    dialog.present(Some(&win));
}

/// Shows what is wrong with moving `file`, or folder if `folder`, to
/// `target`, if anything, in `problem`, and has `dialog` move it, or rename
/// it, should it stay in its folder, if it would.
fn check_place(
    dialog: &adw::AlertDialog,
    problem: &gtk::Label,
    file: &gio::File,
    target: Option<&gio::File>,
    folder: bool,
) {
    let wrong = target.and_then(|target| wrong_place(file, target, folder));
    problem.set_label(wrong.unwrap_or_default());
    problem.set_visible(wrong.is_some());
    let renames = (target.and_then(gio::File::parent))
        .zip(file.parent())
        .is_some_and(|(to, from)| to.equal(&from));
    dialog.set_response_label("move", if renames { "_Rename" } else { "_Move" });
    let moves = target.is_some_and(|target| !target.equal(file));
    dialog.set_response_enabled("move", moves && wrong.is_none());
}

/// Asks for a folder to move `file` into, keeping its name, starting from
/// the one that `entry` says, should it be there yet, or else the one it is
/// in, and has `entry` say the folder chosen, from the folder `root`.
fn choose_folder(win: &Window, entry: &gtk::Entry, root: &gio::File, file: &gio::File) {
    let target = destination(root, file, &entry.text());
    let start = (target.and_then(|target| target.parent()))
        .filter(|folder| folder.query_exists(gio::Cancellable::NONE))
        .or_else(|| file.parent());
    let chooser = gtk::FileDialog::builder()
        .title("Choose Folder")
        .accept_label("_Choose")
        .modal(true)
        .build();
    if let Some(start) = start {
        chooser.set_initial_folder(Some(&start));
    }
    let (win, entry, root, file) = (win.clone(), entry.clone(), root.clone(), file.clone());
    glib::spawn_future_local(async move {
        if let Ok(chosen) = chooser.select_folder_future(Some(&win)).await
            && let Some(name) = file.basename()
        {
            entry.set_text(&shown(&root, &chosen.child(name)));
        }
    });
}

/// Selects the name at the end of the path `entry` has, but for its
/// extension, unless of a `folder`, to be typed over, once its dialog has
/// given it the focus, selecting the whole of it.
fn select_name(entry: &gtk::Entry, folder: bool) {
    let (start, end) = stem(&entry.text(), folder);
    let focus = gtk::EventControllerFocus::new();
    focus.connect_enter(move |focus| {
        let Some(entry) = focus.widget().and_downcast::<gtk::Entry>() else {
            return;
        };
        // Let go of once done, but not while it is calling this.
        let focus = focus.clone();
        glib::idle_add_local_once(move || {
            entry.remove_controller(&focus);
            entry.select_region(start, end);
        });
    });
    entry.add_controller(focus);
}

/// Where in `path`, in characters, the name of the file at its end starts,
/// and where it ends, but for an extension, unless of a `folder`.
fn stem(path: &str, folder: bool) -> (i32, i32) {
    let start = path.rfind('/').map_or(0, |slash| slash + 1);
    let name = &path[start..];
    let end = match name.rfind('.') {
        Some(dot) if dot > 0 && !folder => start + dot,
        _ => path.len(),
    };
    let chars = |bytes: usize| i32::try_from(path[..bytes].chars().count()).unwrap_or(-1);
    (chars(start), chars(end))
}

/// A tickbox for the language servers to update what refers to `file`, or
/// folder if `folder`, such as imports, as it is renamed or moved: ticked,
/// and shown only should a server running for `win`'s project do so.
fn imports_check(win: &Window, file: &gio::File, folder: bool) -> gtk::CheckButton {
    gtk::CheckButton::builder()
        .label("_Update imports")
        .use_underline(true)
        .active(true)
        .visible(moving::updates_imports(win, file, folder))
        .build()
}

/// `file`'s path, from the folder `root` if it is in it.
fn shown(root: &gio::File, file: &gio::File) -> String {
    (root.relative_path(file).or_else(|| file.path())).map_or_else(
        || file.uri().into(),
        |path| path.to_string_lossy().into_owned(),
    )
}

/// Where `text` says to move `file` to: a path from the folder `root`, or
/// from the home folder after `~/`, or else from the top, if it starts with
/// `/`, keeping the file's name if it ends in `/`, as a folder to move it
/// into.
fn destination(root: &gio::File, file: &gio::File, text: &str) -> Option<gio::File> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let place = match text.strip_prefix("~/") {
        Some(rest) => gio::File::for_path(glib::home_dir()).resolve_relative_path(rest),
        None => root.resolve_relative_path(text),
    };
    if text.ends_with('/') {
        Some(place.child(file.basename()?))
    } else {
        Some(place)
    }
}

/// What is wrong with moving `file`, or folder if `folder`, to `target`, if
/// anything.
fn wrong_place(file: &gio::File, target: &gio::File, folder: bool) -> Option<&'static str> {
    if folder && target.has_prefix(file) {
        Some("A folder cannot go into itself")
    } else if !target.equal(file) && target.query_exists(gio::Cancellable::NONE) {
        Some("There is already a file there")
    } else {
        None
    }
}

/// Moves the file `info` is of to the trash, and closes its tabs, but for
/// those with unsaved changes.
fn trash(info: &gio::FileInfo, row: &gtk::Widget) {
    let Some(win) = row.root().and_downcast::<Window>() else {
        return;
    };
    let file = file(info);
    glib::spawn_future_local(async move {
        if let Err(err) = win.trash(&file).await {
            win.report("move to the trash", &file, &err);
        }
    });
}

/// Rows for files: an icon for the kind and the name, with a menu whose
/// actions are on `target`.
fn factory(target: &Target) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(glib::clone!(
        #[strong]
        target,
        move |_, item| {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&gtk::Image::new());
            content.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(pango::EllipsizeMode::End)
                    .build(),
            );
            let expander = gtk::TreeExpander::builder().child(&content).build();
            expander.add_controller(menu_on_click(glib::clone!(
                #[strong]
                target,
                move |row| menu(&target, row)
            )));
            expander.add_controller(dragging::source(&expander));
            list_item(item).set_child(Some(&expander));
        }
    ));
    factory.connect_bind(|_, item| {
        let item = list_item(item);
        let row = item
            .item()
            .and_downcast::<gtk::TreeListRow>()
            .expect("tree items are rows");
        let expander = expander(item);
        let content = expander.child().expect("expanders hold content");
        let image = (content.first_child())
            .and_downcast::<gtk::Image>()
            .expect("content starts with an icon");
        let label = (image.next_sibling())
            .and_downcast::<gtk::Label>()
            .expect("then a name");
        let object = row.item().expect("rows hold items");
        let info = info(&object);
        image.set_from_gicon(&icon(info));
        label.set_label(&info.display_name());
        expander.set_list_row(Some(&row));
    });
    factory.connect_unbind(|_, item| expander(list_item(item)).set_list_row(None));
    factory
}

/// Called as a file comes or goes in a folder loaded.
type Changed = Rc<dyn Fn()>;

/// The filtered, sorted, monitored contents of `dir`, calling `changed`
/// once it has loaded, whenever a file comes or goes.
fn directory(
    dir: &gio::File,
    filter: &gtk::CustomFilter,
    sorter: &gtk::MultiSorter,
    changed: &Changed,
) -> gio::ListModel {
    let list = gtk::DirectoryList::new(Some(ATTRIBUTES), gio::File::NONE);
    // Not as it loads, nor as a file's details are read again, which
    // replaces its item in place.
    let changed = changed.clone();
    list.connect_items_changed(move |list, _, removed, added| {
        if !list.is_loading() && removed != added {
            changed();
        }
    });
    // GTK builds and drops a child model for every directory row it shows,
    // only to learn that the row is expandable. Starting the load from idle
    // means only models that are kept, for expanded rows, touch the disk.
    let weak = list.downgrade();
    let dir = dir.clone();
    glib::idle_add_local_once(move || {
        if let Some(list) = weak.upgrade() {
            list.set_file(Some(&dir));
        }
    });
    let filtered = gtk::FilterListModel::new(Some(list), Some(filter.clone()));
    gtk::SortListModel::new(Some(filtered), Some(sorter.clone())).upcast()
}

/// An expression evaluating `f` on the file info it is applied to.
fn info_expression<T: glib::value::ValueType>(
    f: impl Fn(&gio::FileInfo) -> T + 'static,
) -> gtk::ClosureExpression {
    gtk::ClosureExpression::with_callback(gtk::Expression::NONE, move |values| {
        f(&values[0].get().expect("expressions apply to file infos"))
    })
}

/// GNOME Builder's icons for files by how their names start, as Builder
/// gives them: for files saying what a project is, and building it.
const BY_START: &[(&str, &str)] = &[
    ("README", "text-x-readme-symbolic"),
    ("NEWS", "text-x-changelog-symbolic"),
    ("CHANGELOG", "text-x-changelog-symbolic"),
    ("COPYING", "text-x-copying-symbolic"),
    ("LICENSE", "text-x-copying-symbolic"),
    ("AUTHORS", "text-x-authors-symbolic"),
    ("MAINTAINERS", "text-x-authors-symbolic"),
    ("Dockerfile", "craft-docker-symbolic"),
    ("Containerfile", "craft-docker-symbolic"),
    ("package.json", "text-makefile-symbolic"),
    ("pom.xml", "text-makefile-symbolic"),
    ("build.gradle", "text-makefile-symbolic"),
    ("Cargo.toml", "text-makefile-symbolic"),
    ("pyproject.toml", "text-makefile-symbolic"),
    ("requirements.txt", "text-makefile-symbolic"),
    ("go.mod", "text-makefile-symbolic"),
    ("wscript", "text-makefile-symbolic"),
    // direnv's, such as `.envrc.local` beside an `.envrc`, which are shell
    // scripts, as the editor takes them.
    (".envrc", "text-x-script-symbolic"),
];

/// Builder's icons for files by their whole names, and by their endings,
/// where GIO's kinds of files are of no help.
const BY_NAME: &[(&str, &str)] = &[
    (".gitignore", "builder-vcs-git-symbolic"),
    (".gitattributes", "builder-vcs-git-symbolic"),
    (".gitmodules", "builder-vcs-git-symbolic"),
    (".editorconfig", "format-indent-more-symbolic"),
    // direnv's, which are shell scripts, as the editor takes them.
    ("direnvrc", "text-x-script-symbolic"),
    // Lock files, whatever is in them, as GtkSourceView takes every
    // `.lock` file for TOML.
    ("package-lock.json", "craft-lock-symbolic"),
];
const BY_END: &[(&str, &str)] = &[
    (".md", "text-markdown-symbolic"),
    (".swift", "text-swift-symbolic"),
    (".ino", "text-arduino-symbolic"),
    (".nix", "text-x-nix-symbolic"),
    (".lock", "craft-lock-symbolic"),
];

/// Builder's icons for kinds of files that GIO names another way.
const BY_KIND: &[(&str, &str)] = &[
    ("application-x-ruby", "text-x-ruby-symbolic"),
    ("application-javascript", "text-x-javascript-symbolic"),
    ("text-javascript", "text-x-javascript-symbolic"),
    ("application-json", "craft-json-symbolic"),
    ("application-sql", "text-sql-symbolic"),
    ("text-x-python3", "text-x-python-symbolic"),
    ("text-x-meson", "text-makefile-symbolic"),
    ("text-x-cmake", "text-makefile-symbolic"),
    ("text-x-makefile", "text-makefile-symbolic"),
];

/// Icons for the languages `GtkSourceView` takes files for, by its names for
/// them, where Builder has none: Seti's and Simple Icons', named `craft-*`,
/// or else Builder's for one like it.
const BY_LANGUAGE: &[(&str, &str)] = &[
    ("asciidoc", "craft-asciidoc-symbolic"),
    ("astro", "craft-astro-symbolic"),
    ("automake", "text-makefile-symbolic"),
    ("awk", "text-x-script-symbolic"),
    ("bibtex", "craft-bibtex-symbolic"),
    ("c-sharp", "craft-c-sharp-symbolic"),
    ("commonlisp", "craft-commonlisp-symbolic"),
    ("csv", "craft-csv-symbolic"),
    ("cuda", "craft-cuda-symbolic"),
    ("d", "craft-d-symbolic"),
    ("dart", "craft-dart-symbolic"),
    ("desktop", "craft-desktop-symbolic"),
    ("diff", "builder-vcs-git-symbolic"),
    ("docbook", "text-xml-symbolic"),
    ("docker", "craft-docker-symbolic"),
    ("dpatch", "builder-vcs-git-symbolic"),
    ("dtd", "text-xml-symbolic"),
    ("erb", "craft-erb-symbolic"),
    ("erb-html", "craft-erb-symbolic"),
    ("erb-js", "craft-js-erb-symbolic"),
    ("erlang", "craft-erlang-symbolic"),
    ("fish", "text-x-script-symbolic"),
    ("fortran", "craft-fortran-symbolic"),
    ("fsharp", "craft-fsharp-symbolic"),
    ("gdscript", "craft-gdscript-symbolic"),
    ("genie", "text-x-vala-symbolic"),
    ("gradle", "craft-gradle-symbolic"),
    ("gtkrc", "craft-gtkrc-symbolic"),
    ("haskell", "craft-haskell-symbolic"),
    ("haskell-literate", "craft-haskell-symbolic"),
    ("haxe", "craft-haxe-symbolic"),
    ("ini", "craft-ini-symbolic"),
    ("jade", "craft-jade-symbolic"),
    ("java", "craft-java-symbolic"),
    ("json", "craft-json-symbolic"),
    ("jsx", "craft-react-symbolic"),
    ("julia", "craft-julia-symbolic"),
    ("kotlin", "craft-kotlin-symbolic"),
    ("latex", "craft-latex-symbolic"),
    ("less", "craft-less-symbolic"),
    ("libtool", "text-makefile-symbolic"),
    ("logcat", "craft-logcat-symbolic"),
    ("lua", "craft-lua-symbolic"),
    ("m4", "text-makefile-symbolic"),
    ("mallard", "text-xml-symbolic"),
    ("mxml", "text-xml-symbolic"),
    ("nsis", "craft-nsis-symbolic"),
    ("objc", "craft-objc-symbolic"),
    ("ocaml", "craft-ocaml-symbolic"),
    ("pascal", "craft-pascal-symbolic"),
    ("perl", "craft-perl-symbolic"),
    ("pkgconfig", "text-makefile-symbolic"),
    ("powershell", "craft-powershell-symbolic"),
    ("prolog", "craft-prolog-symbolic"),
    ("r", "craft-r-symbolic"),
    ("reasonml", "craft-reasonml-symbolic"),
    ("scala", "craft-scala-symbolic"),
    ("scilab", "craft-scilab-symbolic"),
    ("scss", "craft-scss-symbolic"),
    ("sh", "text-x-script-symbolic"),
    ("solidity", "craft-solidity-symbolic"),
    ("sweave", "craft-r-symbolic"),
    ("tcl", "text-x-script-symbolic"),
    ("terraform", "craft-terraform-symbolic"),
    ("todotxt", "craft-todotxt-symbolic"),
    ("toml", "craft-toml-symbolic"),
    ("typescript", "craft-typescript-symbolic"),
    ("typescript-jsx", "craft-react-symbolic"),
    ("vbnet", "craft-dotnet-symbolic"),
    ("xslt", "text-xml-symbolic"),
    ("yaml", "craft-yaml-symbolic"),
    ("zig", "craft-zig-symbolic"),
];

/// The symbolic icon for a file named `name`, from its name alone.
pub fn icon_for(name: &str) -> gio::ThemedIcon {
    let info = gio::FileInfo::new();
    info.set_name(name);
    let (kind, _) = gio::content_type_guess(Some(name), None);
    info.set_attribute_string(gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE, &kind);
    icon(&info)
}

/// The symbolic icon for the kind of file `info` describes: GNOME Builder's,
/// picked as Builder picks it, or else Craft's for its language, or else the
/// icon theme's, or else a text file's, which code most often is.
/// Each is found once, by its file's name and kind, as rows are bound
/// again and again while the tree scrolls.
fn icon(info: &gio::FileInfo) -> gio::ThemedIcon {
    thread_local! {
        static FOUND: RefCell<HashMap<(PathBuf, glib::GString), gio::ThemedIcon>> =
            RefCell::default();
    }
    let name = info.name();
    let kind = info
        .attribute_string(gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE)
        .unwrap_or_default();
    let key = (name, kind);
    if let Some(icon) = FOUND.with_borrow(|found| found.get(&key).cloned()) {
        return icon;
    }
    let icon = find_icon(&key.0, key.1.clone());
    FOUND.with_borrow_mut(|found| found.insert(key, icon.clone()));
    icon
}

fn find_icon(name: &Path, mut kind: glib::GString) -> gio::ThemedIcon {
    // GIO says only that an empty file is empty, which its name says more of.
    if kind == "application/x-zerosize" {
        kind = gio::content_type_guess(Some(name), None).0;
    }
    // Leaving out the full-colour names GIO gives as later choices.
    let theirs = gio::content_type_get_symbolic_icon(&kind)
        .downcast::<gio::ThemedIcon>()
        .map(|icon| icon.names())
        .unwrap_or_default();
    let mut names: Vec<&str> = (theirs.iter())
        .map(glib::GString::as_str)
        .filter(|name| name.ends_with("-symbolic"))
        .collect();
    let name = name.to_string_lossy();
    // Folders keep theirs, as Builder's for READMEs and the like would not
    // look like folders.
    if kind != "inode/directory" {
        let found = (BY_NAME.iter())
            .find(|(whole, _)| *whole == name)
            .or_else(|| BY_START.iter().find(|(start, _)| name.starts_with(start)))
            .or_else(|| BY_END.iter().find(|(end, _)| name.ends_with(end)))
            .map(|&(_, icon)| icon)
            // Builder's for GIO's own name for the kind, then Craft's for the
            // language, then Builder's for those GIO falls back on, such as a
            // script's.
            .or_else(|| builder(names.first()?))
            .or_else(|| {
                let content_type = Some(kind.as_str()).filter(|kind| !kind.is_empty());
                let language = (sourceview::LanguageManager::default())
                    .guess_language(Some(&*name), content_type)?;
                (BY_LANGUAGE.iter())
                    .find(|(id, _)| *id == language.id())
                    .map(|&(_, icon)| icon)
            })
            .or_else(|| names.iter().skip(1).find_map(|theirs| builder(theirs)));
        match found {
            // Alone, as GTK would take any of the theme's icons named after
            // it over Builder's, which are Craft's own, beside those of
            // hicolor.
            Some(icon) if bundled(icon) => return gio::ThemedIcon::new(icon),
            // The theme's, should it have it, as for `.editorconfig`, else
            // GIO's.
            Some(icon) => names.insert(0, icon),
            None => {}
        }
    }
    names.push("text-x-generic-symbolic");
    gio::ThemedIcon::from_names(&names)
}

/// Builder's icon for the kind of file GIO's icon `theirs` is for, if any.
fn builder(theirs: &str) -> Option<&str> {
    let kind = theirs.strip_suffix("-symbolic")?;
    (BY_KIND.iter())
        .find(|(own, _)| *own == kind)
        .map(|&(_, icon)| icon)
        .or_else(|| bundled(theirs).then_some(theirs))
}

/// Where Craft's resources hold Builder's icons for kinds of files.
const BUILDER: &str = "/io/github/clayts/Craft/icons/scalable/mimetypes";

/// Whether Craft bundles Builder's icon `name`.
fn bundled(name: &str) -> bool {
    let path = format!("{BUILDER}/{name}.svg");
    gio::resources_get_info(&path, gio::ResourceLookupFlags::NONE).is_ok()
}

fn info(item: &glib::Object) -> &gio::FileInfo {
    item.downcast_ref()
        .expect("directory lists hold file infos")
}

fn file(info: &gio::FileInfo) -> gio::File {
    info.attribute_object("standard::file")
        .and_downcast()
        .expect("directory lists set standard::file")
}

fn expander(item: &gtk::ListItem) -> gtk::TreeExpander {
    item.child()
        .and_downcast()
        .expect("list items hold expanders")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gtk::gio;
    use gtk::prelude::*;

    use super::{
        BY_END, BY_KIND, BY_LANGUAGE, BY_NAME, BY_START, bundled, destination, stem, wrong_place,
    };

    /// Icons the tables name that are the icon theme's, not Builder's.
    const THEME: &[&str] = &["format-indent-more-symbolic"];

    /// Fails should the tables name an icon Craft does not bundle, as when
    /// Builder's are taken afresh, and it has renamed or dropped one.
    #[test]
    fn builder_has_every_icon_named() {
        gio::resources_register_include!("icons.gresource").expect("the icons are valid");
        let named = [BY_START, BY_NAME, BY_END, BY_KIND, BY_LANGUAGE].concat();
        let missing: Vec<&str> = (named.iter())
            .map(|&(_, icon)| icon)
            .filter(|icon| !THEME.contains(icon) && !bundled(icon))
            .collect();
        assert!(missing.is_empty(), "Builder has no {missing:?}");
    }

    #[test]
    fn places_are_paths_from_the_project_to_where_nothing_is() {
        let root = std::env::temp_dir().join(format!("craft-move-{}", std::process::id()));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        for name in ["src/main.rs", "src/helper.rs"] {
            fs::write(root.join(name), "").unwrap();
        }
        let project = gio::File::for_path(&root);
        let file = gio::File::for_path(root.join("src/main.rs"));
        let to = |text| destination(&project, &file, text).and_then(|file| file.path());
        assert_eq!(to(" "), None);
        assert_eq!(to("src/app.rs"), Some(root.join("src/app.rs")));
        assert_eq!(to("src/../main.rs"), Some(root.join("main.rs")));
        assert_eq!(to("/elsewhere/main.rs"), Some("/elsewhere/main.rs".into()));
        // Into a folder, keeping its name.
        assert_eq!(to("lib/"), Some(root.join("lib/main.rs")));
        let wrong = |from: &gio::File, text, folder| {
            wrong_place(from, &destination(&project, from, text).unwrap(), folder)
        };
        assert_eq!(wrong(&file, "src/main.rs", false), None);
        assert_eq!(wrong(&file, "lib/new/main.rs", false), None);
        assert!(wrong(&file, "src/helper.rs", false).is_some());
        let lib = gio::File::for_path(root.join("lib"));
        assert!(wrong(&lib, "lib/inner", true).is_some());
        assert_eq!(wrong(&lib, "src/lib", true), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn names_are_selected_but_for_their_extensions() {
        assert_eq!(stem("src/main.rs", false), (4, 8));
        assert_eq!(stem("main.rs", false), (0, 4));
        assert_eq!(stem("src/.envrc", false), (4, 10));
        assert_eq!(stem("src/lib.d", true), (4, 9));
        assert_eq!(stem("é/ü.rs", false), (2, 3));
    }
}
