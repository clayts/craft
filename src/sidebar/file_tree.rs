//! The project's file tree, loaded lazily and kept up to date, leaving out
//! what git ignores. Each row has a menu to rename or trash its file, and a
//! dot while servers find the file, or one in the folder, wrong.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib, pango};
use lsp_types::DiagnosticSeverity;

use crate::git;
use crate::sidebar::listing::{self, list_item};
use crate::ui::{display_name, menu_on_click, pop_up, prompt};
use crate::window::Window;

/// The file attributes the tree reads. `standard::name` is required for
/// directory lists to resolve their children.
const ATTRIBUTES: &str =
    "standard::name,standard::display-name,standard::type,standard::fast-content-type";

/// Version control metadata, never shown.
pub const HIDDEN: [&str; 3] = [".git", ".hg", ".svn"];

/// Marks on the tree's rows for files, and folders of files, that servers
/// find wrong.
#[derive(Clone, Default)]
pub struct Marks(Rc<MarksInner>);

#[derive(Default)]
struct MarksInner {
    /// How bad the worst that servers find in each file is, and in the files
    /// in each folder, by its URI.
    worst: RefCell<HashMap<String, DiagnosticSeverity>>,
    /// Each row's dot, and the URI of the file it is for, as last bound.
    dots: RefCell<Vec<(glib::WeakRef<gtk::Widget>, String)>>,
}

impl Marks {
    /// Marks the files in `worst`, by URI, and the folders they are in, as
    /// badly as the worst found in them, and unmarks all others.
    pub fn set(&self, worst: &HashMap<String, DiagnosticSeverity>) {
        let mut marked: HashMap<String, DiagnosticSeverity> = HashMap::new();
        for (uri, &severity) in worst {
            // Up through its folders, until one is marked as badly already,
            // as are those it is in.
            let mut at = uri.as_str();
            loop {
                match marked.get_mut(at) {
                    Some(marked) if *marked <= severity => break,
                    Some(marked) => *marked = severity,
                    None => {
                        marked.insert(at.to_owned(), severity);
                    }
                }
                let Some(end) = at.rfind('/') else {
                    break;
                };
                at = &at[..end];
            }
        }
        self.0.worst.replace(marked);
        for (dot, uri) in &*self.0.dots.borrow() {
            if let Some(dot) = dot.upgrade() {
                self.mark(&dot, uri);
            }
        }
    }

    /// Has `dot` mark the file at `uri` from now on.
    fn bind(&self, dot: &gtk::Widget, uri: &str) {
        let mut dots = self.0.dots.borrow_mut();
        dots.retain(|(own, _)| own.upgrade().is_some_and(|own| own != *dot));
        dots.push((dot.downgrade(), uri.to_owned()));
        drop(dots);
        self.mark(dot, uri);
    }

    /// Shows `dot` in the colour of the worst found in the file or folder at
    /// `uri`, or hides it.
    fn mark(&self, dot: &gtk::Widget, uri: &str) {
        let worst = self.0.worst.borrow().get(uri).copied();
        let Some(severity @ (DiagnosticSeverity::ERROR | DiagnosticSeverity::WARNING)) = worst
        else {
            dot.set_visible(false);
            return;
        };
        let class = crate::sidebar::diagnostics::severity_class(severity);
        dot.set_css_classes(&["problem-dot", class]);
        dot.set_visible(true);
    }
}

/// A list view of the files under `root`, which calls `on_open` with each
/// regular file the user clicks or otherwise activates, and its marks.
pub fn new(root: &gio::File, on_open: impl Fn(gio::File) + 'static) -> (gtk::ListView, Marks) {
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

    let root = directory(root, &filter, &sorter);
    let tree = gtk::TreeListModel::new(root, false, false, move |item| {
        let info = info(item);
        (info.file_type() == gio::FileType::Directory)
            .then(|| directory(&file(info), &filter, &sorter))
    });

    let target: Target = Rc::default();
    let marks = Marks::default();
    let factory = factory(&target, &marks);

    let view = listing::view(&tree, &factory);
    view.insert_action_group("tree", Some(&actions(&target)));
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
    (view, marks)
}

/// The file whose menu was last opened, and its row, for the menu's actions.
type Target = Rc<RefCell<Option<(gio::FileInfo, gtk::Widget)>>>;

/// What a row's menu does with the file in the row.
type Action = fn(&gio::FileInfo, &gtk::Widget);

/// The actions of a row's menu, on the file it is for.
fn actions(target: &Target) -> gio::SimpleActionGroup {
    let group = gio::SimpleActionGroup::new();
    let actions: [(&str, Action); 2] = [("rename", rename), ("trash", trash)];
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
    menu.append(Some("_Rename…"), Some("tree.rename"));
    menu.append(Some("Move to _Trash"), Some("tree.trash"));
    Some(menu)
}

/// Asks for a new name for the file `info` is of, from its row, then renames
/// it, and has its tabs edit it under that name.
fn rename(info: &gio::FileInfo, row: &gtk::Widget) {
    let Some(win) = row.root().and_downcast::<Window>() else {
        return;
    };
    let file = file(info);
    let name = display_name(&file);
    let folder = info.file_type() == gio::FileType::Directory;
    let entry = gtk::Entry::builder()
        .text(&name)
        .width_chars(28)
        .hexpand(true)
        .build();
    let (popover, content, button) = prompt(&entry, "_Rename");
    let heading = gtk::Label::builder()
        .label(if folder {
            "Rename Folder"
        } else {
            "Rename File"
        })
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    content.prepend(&heading);
    let problem = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .css_classes(["caption", "error"])
        .build();
    content.append(&problem);
    entry.connect_changed(glib::clone!(
        #[strong]
        file,
        #[weak]
        button,
        #[weak]
        problem,
        #[strong]
        name,
        move |entry| {
            let text = entry.text();
            let wrong = wrong_name(&file, &text);
            problem.set_label(wrong.unwrap_or_default());
            problem.set_visible(wrong.is_some());
            button.set_sensitive(wrong.is_none() && !text.is_empty() && text != name);
        }
    ));
    button.connect_clicked(glib::clone!(
        #[strong]
        file,
        #[weak]
        entry,
        #[weak]
        popover,
        move |_| {
            let text = entry.text();
            popover.popdown();
            let (file, win) = (file.clone(), win.clone());
            glib::spawn_future_local(async move {
                match file
                    .set_display_name_future(&text, glib::Priority::DEFAULT)
                    .await
                {
                    Ok(new) => win.moved(&file, &new),
                    Err(err) => win.report("rename", &file, &err),
                }
            });
        }
    ));
    pop_up(&popover, row);
    // The name but for its extension selected, to be typed over.
    let stem = match name.rfind('.') {
        Some(dot) if dot > 0 && !folder => name[..dot].chars().count(),
        _ => name.chars().count(),
    };
    entry.grab_focus();
    entry.select_region(0, i32::try_from(stem).unwrap_or(-1));
}

/// What is wrong with `name` as a new name for `file`, if anything.
fn wrong_name(file: &gio::File, name: &str) -> Option<&'static str> {
    if name.contains('/') {
        Some("Names cannot contain “/”")
    } else if name == "." || name == ".." {
        Some("“.” and “..” are taken")
    } else if !name.is_empty()
        && *name != *display_name(file)
        && (file.parent())
            .is_some_and(|parent| parent.child(name).query_exists(gio::Cancellable::NONE))
    {
        Some("There is already a file of that name")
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

/// Rows for files: an icon for the kind, the name, and a dot from `marks`,
/// with a menu whose actions are on `target`.
fn factory(target: &Target, marks: &Marks) -> gtk::SignalListItemFactory {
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
            content.append(
                &gtk::Box::builder()
                    .valign(gtk::Align::Center)
                    .margin_end(6)
                    .visible(false)
                    .build(),
            );
            let expander = gtk::TreeExpander::builder().child(&content).build();
            expander.add_controller(menu_on_click(glib::clone!(
                #[strong]
                target,
                move |row| menu(&target, row)
            )));
            list_item(item).set_child(Some(&expander));
        }
    ));
    factory.connect_bind(glib::clone!(
        #[strong]
        marks,
        move |_, item| {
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
            let dot = content.last_child().expect("and ends with a dot");
            let object = row.item().expect("rows hold items");
            let info = info(&object);
            image.set_from_gicon(&icon(info));
            label.set_label(&info.display_name());
            marks.bind(&dot, &file(info).uri());
            expander.set_list_row(Some(&row));
        }
    ));
    factory.connect_unbind(|_, item| expander(list_item(item)).set_list_row(None));
    factory
}

/// The filtered, sorted, monitored contents of `dir`.
fn directory(
    dir: &gio::File,
    filter: &gtk::CustomFilter,
    sorter: &gtk::MultiSorter,
) -> gio::ListModel {
    let list = gtk::DirectoryList::new(Some(ATTRIBUTES), gio::File::NONE);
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
];

/// Builder's icons for files by their whole names, and by their endings,
/// where GIO's kinds of files are of no help.
const BY_NAME: &[(&str, &str)] = &[
    (".gitignore", "builder-vcs-git-symbolic"),
    (".gitattributes", "builder-vcs-git-symbolic"),
    (".gitmodules", "builder-vcs-git-symbolic"),
    (".editorconfig", "format-indent-more-symbolic"),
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
fn icon(info: &gio::FileInfo) -> gio::ThemedIcon {
    let name = info.name();
    let mut kind = info
        .attribute_string(gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE)
        .unwrap_or_default();
    // GIO says only that an empty file is empty, which its name says more of.
    if kind == "application/x-zerosize" {
        kind = gio::content_type_guess(Some(&name), None).0;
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

    use super::{BY_END, BY_KIND, BY_LANGUAGE, BY_NAME, BY_START, bundled, wrong_name};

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
    fn new_names_must_be_free_and_plain() {
        let root = std::env::temp_dir().join(format!("craft-rename-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for name in ["main.rs", "helper.rs"] {
            fs::write(root.join(name), "").unwrap();
        }
        let file = gio::File::for_path(root.join("main.rs"));
        assert_eq!(wrong_name(&file, ""), None);
        assert_eq!(wrong_name(&file, "main.rs"), None);
        assert_eq!(wrong_name(&file, "app.rs"), None);
        assert!(wrong_name(&file, "helper.rs").is_some());
        assert!(wrong_name(&file, "src/app.rs").is_some());
        assert!(wrong_name(&file, "..").is_some());
        fs::remove_dir_all(&root).unwrap();
    }
}
