//! An open image: a file shown as a picture, scaled down to fit if it is
//! larger than the tab, and shown anew as other programs change it.

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib};

use crate::editor::MAX_SIZE;
use crate::ui::display_name;

/// How large, in pixels at the most each way, vector images are drawn, to
/// be scaled down to fit the tab.
const VECTOR_SIZE: i32 = 1024;

/// How long the file's events must stop for before it is read anew.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

mod imp {
    use std::cell::RefCell;
    use std::marker::PhantomData;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gio, glib};

    use crate::ui::display_name;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::Viewer)]
    pub struct Viewer {
        /// The file shown.
        #[property(get = Self::file, set = Self::set_file, type = gio::File)]
        file: RefCell<Option<gio::File>>,
        /// The file's name.
        #[property(get = Self::title, type = String)]
        title: PhantomData<String>,
        pub(super) picture: gtk::Picture,
        /// Watches the file for changes made by other programs.
        pub(super) monitor: RefCell<Option<gio::FileMonitor>>,
        /// Waits for the file's events to stop, as one change can bring
        /// several, such as replacing it, which creates it, then is done.
        pub(super) settle: crate::ui::Timer,
        /// The reading anew under way, which a later one makes moot.
        pub(super) reload: crate::ui::Latest,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Viewer {
        const NAME: &'static str = "CraftViewer";
        type Type = super::Viewer;
        type ParentType = adw::Bin;
    }

    #[glib::derived_properties]
    impl ObjectImpl for Viewer {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            // Its own size, unless that is larger than the tab.
            self.picture.set_content_fit(gtk::ContentFit::ScaleDown);
            self.picture.set_margin_top(12);
            self.picture.set_margin_bottom(12);
            self.picture.set_margin_start(12);
            self.picture.set_margin_end(12);
            obj.set_child(Some(&self.picture));
            obj.add_css_class("view");
            // Focusable, so that it can take the focus from the sidebar.
            obj.set_focusable(true);
        }
    }

    impl WidgetImpl for Viewer {}
    impl BinImpl for Viewer {}

    impl Viewer {
        fn file(&self) -> gio::File {
            (self.file.borrow().clone()).expect("viewers are made with a file")
        }

        /// Shows `file` from now on, as it is moved.
        fn set_file(&self, file: gio::File) {
            let obj = self.obj();
            self.file.replace(Some(file));
            self.picture.set_alternative_text(Some(&self.title()));
            obj.watch();
            obj.notify_title();
        }

        fn title(&self) -> String {
            display_name(&self.file())
        }
    }
}

glib::wrapper! {
    pub struct Viewer(ObjectSubclass<imp::Viewer>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Viewer {
    /// Whether `file` is an image to view rather than text to edit, by its
    /// name.
    pub fn shows(file: &gio::File) -> bool {
        let Some(name) = file.basename() else {
            return false;
        };
        let (kind, _) = gio::content_type_guess(Some(name), None::<&[u8]>);
        let mime = gio::content_type_get_mime_type(&kind);
        mime.is_some_and(|mime| mime.starts_with("image/"))
    }

    /// Reads the image in `file` into a new viewer.
    pub async fn open(file: gio::File) -> Result<Self, glib::Error> {
        let texture = load(&file).await?;
        let viewer: Self = glib::Object::builder().property("file", &file).build();
        viewer.imp().picture.set_paintable(Some(&texture));
        viewer.update_tooltip(&texture);
        Ok(viewer)
    }

    /// Says the image's size as the pointer rests on it, unless it is drawn
    /// at any size.
    fn update_tooltip(&self, texture: &gdk::Texture) {
        let size = (!is_vector(&self.file()))
            .then(|| format!("{} × {} pixels", texture.width(), texture.height()));
        self.imp().picture.set_tooltip_text(size.as_deref());
    }

    /// Watches the file for other programs' changes.
    fn watch(&self) {
        let imp = self.imp();
        if let Some(monitor) = imp.monitor.take() {
            monitor.cancel();
        }
        let Ok(monitor) =
            (self.file()).monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        else {
            return;
        };
        let viewer = self.downgrade();
        monitor.connect_changed(move |_, _, _, event| {
            // Written in place, a file gets a hint once done; replaced, it is
            // created.
            let written = matches!(
                event,
                gio::FileMonitorEvent::ChangesDoneHint | gio::FileMonitorEvent::Created
            );
            if let (true, Some(viewer)) = (written, viewer.upgrade()) {
                let weak = viewer.downgrade();
                viewer.imp().settle.start(SETTLE, move || {
                    if let Some(viewer) = weak.upgrade() {
                        let reading = viewer.clone();
                        (viewer.imp().reload).run(async move { reading.reload().await });
                    }
                });
            }
        });
        imp.monitor.replace(Some(monitor));
    }

    /// Shows the file anew, unless it cannot be read as an image now, as
    /// while it is half written.
    async fn reload(&self) {
        let file = self.file();
        if let Ok(texture) = load(&file).await
            && self.file().equal(&file)
        {
            self.imp().picture.set_paintable(Some(&texture));
            self.update_tooltip(&texture);
        }
    }
}

/// Reads the image in `file`, decoding it on another thread.
async fn load(file: &gio::File) -> Result<gdk::Texture, glib::Error> {
    let size = file
        .query_info_future(
            gio::FILE_ATTRIBUTE_STANDARD_SIZE,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await?
        .size();
    if u64::try_from(size).is_ok_and(|size| size > MAX_SIZE) {
        return Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            &format!("It is larger than {} MB", MAX_SIZE >> 20),
        ));
    }
    let (bytes, _) = file.load_contents_future().await?;
    let bytes = glib::Bytes::from_owned(bytes);
    let name = display_name(file);
    let vector = is_vector(file);
    gio::spawn_blocking(move || {
        if vector {
            // Drawn large, as it can be, rather than at its own size, often
            // that of an icon.
            let stream = gio::MemoryInputStream::from_bytes(&bytes);
            let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
                &stream,
                VECTOR_SIZE,
                VECTOR_SIZE,
                true,
                gio::Cancellable::NONE,
            )?;
            Ok(gdk::Texture::for_pixbuf(&pixbuf))
        } else {
            gdk::Texture::from_bytes(&bytes)
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            &format!("Could not decode “{name}”"),
        ))
    })
}

/// Whether `file` is a vector image, by its name, to be drawn at any size.
fn is_vector(file: &gio::File) -> bool {
    (file.basename().as_deref())
        .and_then(std::path::Path::extension)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("svg") || extension.eq_ignore_ascii_case("svgz")
        })
}
