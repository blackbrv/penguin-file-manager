//! `FileItem` (one row in a view), live directory loading, and formatting.
use crate::{config, starred};
use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

const ATTRS: &str = "standard::type,standard::name,standard::display-name,standard::edit-name,standard::size,\
standard::is-hidden,standard::is-backup,standard::is-symlink,standard::symlink-target,standard::fast-content-type,\
standard::target-uri,time::*,unix::mode,unix::uid,unix::gid,owner::*,access::*,trash::*,recent::modified,\
id::file,id::filesystem,metadata::custom-icon,metadata::custom-icon-name,mountable::*";
/// Content sniffing opens every file, so it's only asked for up front on virtual
/// file systems, where names say nothing.
const ATTRS_REMOTE: &str = ",standard::icon,standard::content-type";

pub fn attrs(file: &gio::File) -> String {
    let sniff = if file.is_native() { "" } else { ATTRS_REMOTE };
    format!("{ATTRS}{sniff}")
}

mod imp {
    use super::*;
    use std::{cell::OnceCell, sync::OnceLock};

    #[derive(Default)]
    pub struct FileItem {
        pub file: OnceCell<gio::File>,
        pub info: RefCell<gio::FileInfo>,
        pub key: RefCell<Option<glib::FilenameCollationKey>>,
        pub content_type: RefCell<Option<String>>,
        pub texture: RefCell<Option<gtk::gdk::Texture>>,
        pub thumb_tried: Cell<bool>,
        /// Number of children of a folder; -1 while unknown.
        pub count: Cell<i64>,
        pub count_tried: Cell<bool>,
        /// How many cells are showing this item.
        pub bound: Cell<u32>,
        pub cut: Cell<bool>,
        pub relevance: Cell<u32>,
        pub snippet: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileItem {
        const NAME: &'static str = "PenguinFileItem";
        type Type = super::FileItem;
    }

    impl ObjectImpl for FileItem {
        fn signals() -> &'static [glib::subclass::Signal] {
            static S: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            S.get_or_init(|| vec![glib::subclass::Signal::builder("changed").build()])
        }
    }
}

glib::wrapper! {
    pub struct FileItem(ObjectSubclass<imp::FileItem>);
}

impl FileItem {
    pub fn new(file: gio::File, info: gio::FileInfo) -> Self {
        let o: Self = glib::Object::new();
        o.imp().count.set(-1);
        o.imp().cut.set(crate::actions::is_cut(&file));
        let _ = o.imp().file.set(file);
        o.set_info(info);
        o
    }

    /// Blocking query; only for single files.
    pub fn query(file: &gio::File) -> Result<Self, glib::Error> {
        let info = file.query_info(&attrs(file), gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE)?;
        Ok(Self::new(file.clone(), info))
    }

    fn set_info(&self, info: gio::FileInfo) {
        let imp = self.imp();
        // A symlink reports itself; resolve what it points at so folders open.
        if info.is_symlink() && info.file_type() == gio::FileType::SymbolicLink
            && let Ok(target) = self.file().query_info(
                "standard::type,standard::fast-content-type,standard::size",
                gio::FileQueryInfoFlags::NONE,
                gio::Cancellable::NONE,
            )
        {
            info.set_file_type(target.file_type());
            info.set_size(target.size());
            if let Some(t) = target.attribute_string("standard::fast-content-type") {
                info.set_attribute_string("standard::fast-content-type", &t);
            }
        }
        imp.key.replace(Some(glib::FilenameCollationKey::from(info.display_name())));
        imp.content_type.replace(None);
        imp.info.replace(info);
    }

    pub fn update(&self, info: gio::FileInfo) {
        let mtime = self.modified();
        self.set_info(info);
        if self.modified() != mtime {
            self.imp().texture.replace(None);
            self.imp().thumb_tried.set(false);
            self.imp().count_tried.set(false);
        }
        self.changed();
    }

    pub fn changed(&self) {
        self.emit_by_name::<()>("changed", &[]);
    }

    pub fn connect_changed(&self, f: impl Fn(&Self) + 'static) -> glib::SignalHandlerId {
        self.connect_local("changed", false, move |v| {
            f(&v[0].get().unwrap());
            None
        })
    }

    pub fn file(&self) -> &gio::File {
        self.imp().file.get().unwrap()
    }
    pub fn info(&self) -> gio::FileInfo {
        self.imp().info.borrow().clone()
    }
    pub fn uri(&self) -> String {
        self.file().uri().into()
    }

    /// The real file behind entries of virtual folders such as Recent.
    pub fn target(&self) -> gio::File {
        match self.info().attribute_string("standard::target-uri") {
            Some(u) => gio::File::for_uri(&u),
            None => self.file().clone(),
        }
    }

    pub fn name(&self) -> glib::GString {
        self.info().display_name()
    }
    pub fn edit_name(&self) -> String {
        self.info().attribute_string("standard::edit-name").unwrap_or_else(|| self.name()).into()
    }
    pub fn is_dir(&self) -> bool {
        matches!(
            self.info().file_type(),
            gio::FileType::Directory | gio::FileType::Mountable | gio::FileType::Shortcut
        )
    }
    pub fn is_hidden(&self) -> bool {
        self.info().is_hidden() || self.info().is_backup()
    }
    pub fn is_symlink(&self) -> bool {
        self.info().is_symlink()
    }
    pub fn size(&self) -> i64 {
        self.info().size()
    }
    pub fn in_trash(&self) -> bool {
        self.file().has_uri_scheme("trash")
    }
    pub fn can(&self, what: &str) -> bool {
        let info = self.info();
        let attr = format!("access::can-{what}");
        !info.has_attribute(&attr) || info.boolean(&attr)
    }

    /// Cheap, name-based type; exact once `sniff` has run.
    pub fn content_type(&self) -> String {
        let imp = self.imp();
        if let Some(t) = &*imp.content_type.borrow() {
            return t.clone();
        }
        let info = self.info();
        let t = if info.file_type() == gio::FileType::Directory {
            "inode/directory".into()
        } else {
            ["standard::content-type", "standard::fast-content-type"]
                .iter()
                .find_map(|a| info.attribute_string(a))
                .map_or("application/octet-stream".to_string(), |s| s.to_string())
        };
        imp.content_type.replace(Some(t.clone()));
        t
    }

    pub fn needs_sniff(&self) -> bool {
        self.file().is_native() && self.content_type() == "application/octet-stream" && self.size() > 0
    }

    /// Looks inside the file when its name doesn't tell the type.
    pub fn sniff(&self) {
        if self.needs_sniff()
            && let Ok(i) =
                self.file().query_info("standard::content-type", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        {
            self.set_content_type(i.content_type().map(Into::into));
        }
    }
    pub fn set_content_type(&self, t: Option<String>) {
        if t.is_some() {
            self.imp().content_type.replace(t);
        }
    }

    pub fn icon(&self) -> gio::Icon {
        let info = self.info();
        if let Some(u) = info.attribute_string("metadata::custom-icon") {
            return gio::FileIcon::new(&gio::File::for_uri(&u)).upcast();
        }
        if let Some(n) = info.attribute_string("metadata::custom-icon-name") {
            return gio::ThemedIcon::with_default_fallbacks(&n).upcast();
        }
        if let Some(i) = info.has_attribute("standard::icon").then(|| info.icon()).flatten() {
            return i;
        }
        if self.is_dir()
            && let Some(path) = self.file().path()
            && let Some(name) = special_folder_icon(&path)
        {
            return gio::ThemedIcon::from_names(&[name, "folder"]).upcast();
        }
        gio::content_type_get_icon(&self.content_type())
    }

    fn time(&self, attr: &str) -> i64 {
        self.info().attribute_uint64(attr) as i64
    }
    pub fn modified(&self) -> i64 {
        self.time("time::modified")
    }
    pub fn trashed(&self) -> Option<glib::DateTime> {
        self.info().deletion_date()
    }
    pub fn mode(&self) -> u32 {
        self.info().attribute_uint32("unix::mode")
    }
    pub fn starred(&self) -> bool {
        starred::contains(&self.target().uri())
    }

    /// Text of a list column or grid caption.
    pub fn field(&self, id: &str) -> String {
        let info = self.info();
        let date = |attr| match self.time(attr) {
            0 => String::new(),
            t => format_time(t),
        };
        match id {
            "name" => self.name().into(),
            "size" if self.is_dir() => match self.imp().count.get() {
                -1 => String::new(),
                1 => "1 item".into(),
                n => format!("{n} items"),
            },
            "size" => glib::format_size(self.size() as u64).into(),
            "type" => gio::content_type_get_description(&self.content_type()).into(),
            "mime" => self.content_type(),
            "modified" => date("time::modified"),
            "accessed" => date("time::access"),
            "created" => date("time::created"),
            "recency" => match info.attribute_int64("recent::modified") {
                0 => String::new(),
                t => format_time(t),
            },
            "trashed" => self.trashed().map_or(String::new(), |t| format_time(t.to_unix())),
            "original" => info.attribute_byte_string("trash::orig-path").map_or(String::new(), |p| {
                PathBuf::from(p.as_str()).parent().map_or(String::new(), |p| p.display().to_string())
            }),
            "owner" => info.attribute_string("owner::user").unwrap_or_default().into(),
            "group" => info.attribute_string("owner::group").unwrap_or_default().into(),
            "permissions" if info.has_attribute("unix::mode") => mode_string(self.mode()),
            "location" => self.target().parent().map_or(String::new(), |p| pretty(&p)),
            _ => String::new(),
        }
    }

    pub fn compare(&self, other: &Self, by: &str) -> Ordering {
        let num = |attr| self.time(attr).cmp(&other.time(attr));
        let text = |id| self.field(id).cmp(&other.field(id));
        match by {
            "size" => {
                let key = |i: &Self| (!i.is_dir(), if i.is_dir() { i.imp().count.get() } else { i.size() });
                key(self).cmp(&key(other))
            }
            "modified" => num("time::modified"),
            "accessed" => num("time::access"),
            "created" => num("time::created"),
            "recency" => {
                let key = |i: &Self| i.info().attribute_int64("recent::modified");
                key(self).cmp(&key(other))
            }
            "trashed" => {
                let key = |i: &Self| i.trashed().map_or(0, |t| t.to_unix());
                key(self).cmp(&key(other))
            }
            "relevance" => self.imp().relevance.get().cmp(&other.imp().relevance.get()),
            "star" => self.starred().cmp(&other.starred()),
            "type" => (!self.is_dir()).cmp(&!other.is_dir()).then_with(|| text("type")),
            "mime" | "owner" | "group" | "permissions" | "location" | "original" => text(by),
            _ => Ordering::Equal,
        }
    }

    pub fn compare_names(&self, other: &Self) -> Ordering {
        self.imp().key.borrow().cmp(&other.imp().key.borrow()).then_with(|| self.name().cmp(&other.name()))
    }

    /// Counts children off the main thread, the first time a cell wants it.
    pub fn load_count(&self) {
        let imp = self.imp();
        if !self.is_dir() || imp.count_tried.replace(true) || !config::allows("counts", self.file()) {
            return;
        }
        let Some(path) = self.file().path() else { return };
        let hidden = config::flag("show-hidden");
        let item = self.downgrade();
        glib::spawn_future_local(async move {
            let n = gio::spawn_blocking(move || {
                std::fs::read_dir(path).ok().map(|d| {
                    d.flatten().filter(|e| hidden || !e.file_name().as_encoded_bytes().starts_with(b".")).count() as i64
                })
            });
            if let (Ok(Some(n)), Some(item)) = (n.await, item.upgrade()) {
                item.imp().count.set(n);
                item.changed();
            }
        });
    }
}

fn special_folder_icon(path: &std::path::Path) -> Option<&'static str> {
    use glib::UserDirectory::*;
    if path == glib::home_dir() {
        return Some("user-home");
    }
    [
        (Desktop, "user-desktop"),
        (Documents, "folder-documents"),
        (Downloads, "folder-download"),
        (Music, "folder-music"),
        (Pictures, "folder-pictures"),
        (PublicShare, "folder-publicshare"),
        (Templates, "folder-templates"),
        (Videos, "folder-videos"),
    ]
    .into_iter()
    .find(|(d, _)| glib::user_special_dir(*d).as_deref() == Some(path))
    .map(|(_, i)| i)
}

/// `drwxr-xr-x`
pub fn mode_string(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o060000 => 'b',
        0o020000 => 'c',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '-',
    };
    let mut s = String::from(kind);
    for (shift, special, set, unset) in [(6, 0o4000, 's', 'S'), (3, 0o2000, 's', 'S'), (0, 0o1000, 't', 'T')] {
        let bits = mode >> shift;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => set,
            (false, true) => unset,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    s
}

pub fn format_time(unix: i64) -> String {
    let (Ok(t), Ok(now)) = (glib::DateTime::from_unix_local(unix), glib::DateTime::now_local()) else {
        return String::new();
    };
    let f = |s: &str| t.format(s).map(|s| s.trim().to_string()).unwrap_or_default();
    if config::get("date-format") == "detailed" {
        return f("%Y-%m-%d %H:%M:%S");
    }
    let midnight = glib::DateTime::from_local(now.year(), now.month(), now.day_of_month(), 0, 0, 0.0)
        .map_or(now.to_unix(), |d| d.to_unix());
    if (midnight..midnight + 86400).contains(&unix) {
        f("%H:%M")
    } else if (midnight - 86400..midnight).contains(&unix) {
        "Yesterday".into()
    } else if t.year() == now.year() {
        f("%-d %b")
    } else {
        f("%-d %b %Y")
    }
}

/// A location as people write it: `~/x` for local files, URIs otherwise.
pub fn pretty(file: &gio::File) -> String {
    match file.path() {
        Some(p) => match p.strip_prefix(glib::home_dir()) {
            Ok(r) if r.as_os_str().is_empty() => "~".into(),
            Ok(r) => format!("~/{}", r.display()),
            Err(_) => p.display().to_string(),
        },
        None => file.uri().into(),
    }
}

pub fn parse_location(text: &str, base: &gio::File) -> gio::File {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/')) {
        return gio::File::for_path(glib::home_dir().join(rest.trim_start_matches('/')));
    }
    if text.starts_with('/') {
        gio::File::for_path(text)
    } else if text.contains("://") || glib::Uri::peek_scheme(text).is_some() {
        gio::File::for_uri(text)
    } else {
        base.resolve_relative_path(text)
    }
}

/// Splits so that `photo.tar.gz` gives `("photo", ".tar.gz")`.
pub fn split_ext(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.').filter(|d| *d > 0) else { return (name, "") };
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.len() > 10 || ext.contains(' ') {
        return (name, "");
    }
    let at = name[..dot].rfind(".tar").filter(|t| *t > 0 && t + 4 == dot).unwrap_or(dot);
    name.split_at(at)
}

/// `note.txt` → `note (Copy).txt` → `note (Copy 2).txt`
pub fn copy_name(name: &str, is_dir: bool, n: u32) -> String {
    let (stem, ext) = if is_dir { (name, "") } else { split_ext(name) };
    let base = match stem.rfind(" (Copy") {
        Some(i) if stem.ends_with(')') && stem[i + 6..stem.len() - 1].trim().chars().all(|c| c.is_ascii_digit()) => &stem[..i],
        _ => stem,
    };
    if n == 1 { format!("{base} (Copy){ext}") } else { format!("{base} (Copy {n}){ext}") }
}

/// What's wrong with a file name, if anything.
pub fn name_error(name: &str, dir: Option<&gio::File>, current: Option<&str>) -> Option<&'static str> {
    if name.is_empty() {
        Some("")
    } else if name.contains('/') {
        Some("Names cannot contain “/”.")
    } else if name == "." || name == ".." {
        Some("A file cannot be called “.” or “..”.")
    } else if name.len() > 255 {
        Some("Name is too long.")
    } else if Some(name) != current && dir.is_some_and(|d| exists(&d.child(name))) {
        Some("A file or folder with that name already exists.")
    } else {
        None
    }
}

/// Unlike `query_exists`, also true for broken symlinks.
pub fn exists(f: &gio::File) -> bool {
    f.query_info("standard::type", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE).is_ok()
}

// ---------------------------------------------------------------- directories

/// A folder kept in sync with a `ListStore` for as long as this value lives.
pub struct Dir {
    pub file: gio::File,
    pub store: gio::ListStore,
    by_uri: RefCell<HashMap<String, FileItem>>,
    pending: RefCell<HashSet<String>>,
    monitor: RefCell<Option<gio::FileMonitor>>,
    cancellable: gio::Cancellable,
    on_event: Box<dyn Fn(DirEvent)>,
}

pub enum DirEvent {
    Loaded(Result<(), glib::Error>),
    /// Entries were added, removed or modified after loading.
    Changed,
    /// The folder itself is gone.
    Gone,
}

impl Drop for Dir {
    fn drop(&mut self) {
        self.cancellable.cancel();
        if let Some(m) = self.monitor.take() {
            m.cancel();
        }
    }
}

impl Dir {
    pub fn open(file: gio::File, store: gio::ListStore, on_event: impl Fn(DirEvent) + 'static) -> Rc<Self> {
        let dir = Rc::new(Self {
            file,
            store,
            by_uri: Default::default(),
            pending: Default::default(),
            monitor: Default::default(),
            cancellable: gio::Cancellable::new(),
            on_event: Box::new(on_event),
        });
        // Watch before listing so nothing slips through in between.
        if let Ok(m) = dir.file.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, Some(&dir.cancellable)) {
            let weak = Rc::downgrade(&dir);
            m.connect_changed(move |_, file, other, event| {
                let Some(dir) = weak.upgrade() else { return };
                use gio::FileMonitorEvent::*;
                if file.equal(&dir.file) {
                    if matches!(event, Deleted | MovedOut | Unmounted) {
                        (dir.on_event)(DirEvent::Gone);
                    }
                    return;
                }
                dir.touch(file);
                if let Some(other) = other {
                    dir.touch(other);
                }
            });
            dir.monitor.replace(Some(m));
        }
        let (weak, file, cancellable) = (Rc::downgrade(&dir), dir.file.clone(), dir.cancellable.clone());
        glib::spawn_future_local(async move {
            let load = async {
                let list = file
                    .enumerate_children_future(
                        &attrs(&file),
                        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                        glib::Priority::DEFAULT,
                    )
                    .await?;
                // Small first batch for a fast first paint, then large ones.
                let mut batch = 200;
                loop {
                    let infos = list.next_files_future(batch, glib::Priority::DEFAULT).await?;
                    let Some(dir) = weak.upgrade().filter(|_| !infos.is_empty()) else { return Ok(()) };
                    dir.insert(infos.into_iter().map(|i| (file.child(i.name()), i)));
                    batch = 5000;
                }
            };
            let result = load.await;
            if let Some(dir) = weak.upgrade().filter(|_| !cancellable.is_cancelled()) {
                (dir.on_event)(DirEvent::Loaded(result));
            }
        });
        dir
    }

    fn insert(&self, files: impl Iterator<Item = (gio::File, gio::FileInfo)>) {
        let mut new = Vec::new();
        {
            let mut map = self.by_uri.borrow_mut();
            for (file, info) in files {
                map.entry(file.uri().into()).or_insert_with(|| {
                    let item = FileItem::new(file, info);
                    new.push(item.clone());
                    item
                });
            }
        }
        self.store.extend_from_slice(&new);
    }

    /// Queues a re-check of `file`, batching bursts of events.
    fn touch(self: &Rc<Self>, file: &gio::File) {
        if !file.has_parent(Some(&self.file)) {
            return;
        }
        let first = {
            let mut p = self.pending.borrow_mut();
            p.insert(file.uri().into());
            p.len() == 1
        };
        if !first {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            glib::timeout_future(Duration::from_millis(80)).await;
            let Some(pending) = weak.upgrade().map(|d| d.pending.take()) else { return };
            let (mut gone, mut new) = (HashSet::new(), Vec::new());
            for uri in pending {
                let file = gio::File::for_uri(&uri);
                let info = file
                    .query_info_future(&attrs(&file), gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, glib::Priority::DEFAULT)
                    .await;
                let Some(dir) = weak.upgrade() else { return };
                let known = dir.by_uri.borrow().get(&uri).cloned();
                match (info, known) {
                    (Ok(info), Some(item)) => item.update(info),
                    (Ok(info), None) => new.push((file, info)),
                    (Err(_), Some(item)) => {
                        dir.by_uri.borrow_mut().remove(&uri);
                        gone.insert(item);
                    }
                    (Err(_), None) => {}
                }
            }
            let Some(dir) = weak.upgrade() else { return };
            if !gone.is_empty() {
                dir.store.retain(|o| !o.downcast_ref::<FileItem>().is_some_and(|i| gone.contains(i)));
            }
            dir.insert(new.into_iter());
            (dir.on_event)(DirEvent::Changed);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(split_ext("a.tar.gz"), ("a", ".tar.gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_ext("Mr. Smith goes"), ("Mr. Smith goes", ""));
        assert_eq!(copy_name("a.txt", false, 1), "a (Copy).txt");
        assert_eq!(copy_name("a (Copy).txt", false, 2), "a (Copy 2).txt");
        assert_eq!(copy_name("v1.0", true, 1), "v1.0 (Copy)");
        assert_eq!(copy_name("é (Copyé)", true, 1), "é (Copyé) (Copy)");
        assert!(name_error("a/b", None, None).is_some());
        assert!(name_error("ok", None, None).is_none());
    }

    #[test]
    fn modes() {
        assert_eq!(mode_string(0o100644), "-rw-r--r--");
        assert_eq!(mode_string(0o041777), "drwxrwxrwt");
        assert_eq!(mode_string(0o104755), "-rwsr-xr-x");
    }

    #[test]
    fn locations() {
        let base = gio::File::for_path("/usr");
        assert_eq!(parse_location("/etc", &base).path().unwrap(), PathBuf::from("/etc"));
        assert_eq!(parse_location("lib", &base).path().unwrap(), PathBuf::from("/usr/lib"));
        assert_eq!(parse_location("~/x", &base).path().unwrap(), glib::home_dir().join("x"));
        assert!(parse_location("smb://host/share", &base).has_uri_scheme("smb"));
    }
}
