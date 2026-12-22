//! One tab: a location, its models, and the grid and list showing it.
use crate::{
    actions, config,
    file::{Dir, DirEvent, FileItem, exists},
    ops::{self, Kind, Op},
    search::{self, Query, Search},
    starred,
    thumb::{self, FileImage},
    window::{Where, Win},
};
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango, subclass::prelude::ObjectSubclassIsExt};
use std::{
    cell::{Cell, RefCell},
    cmp::Ordering,
    collections::HashMap,
    rc::{Rc, Weak},
    time::Duration,
};

/// (id, title, width, right-aligned)
pub const COLUMNS: &[(&str, &str, i32)] = &[
    ("name", "Name", -1),
    ("size", "Size", 90),
    ("type", "Type", 130),
    ("mime", "Detailed Type", 160),
    ("modified", "Modified", 110),
    ("accessed", "Accessed", 110),
    ("created", "Created", 110),
    ("recency", "Recency", 110),
    ("trashed", "Trashed On", 110),
    ("original", "Original Folder", 160),
    ("location", "Location", 160),
    ("owner", "Owner", 90),
    ("group", "Group", 90),
    ("permissions", "Permissions", 110),
    ("star", "Star", 44),
];
pub const CAPTIONS: &[&str] =
    &["none", "size", "type", "mime", "modified", "accessed", "created", "owner", "group", "permissions"];

pub const GRID_SIZES: &[i32] = &[48, 64, 96, 168, 256];
pub const LIST_SIZES: &[i32] = &[16, 32, 64];

pub struct Tab {
    pub widget: gtk::Overlay,
    pub selection: gtk::MultiSelection,
    pub location: RefCell<gio::File>,
    pub back: RefCell<Vec<gio::File>>,
    pub forward: RefCell<Vec<gio::File>>,
    pub query: RefCell<Option<Query>>,
    pub sort: RefCell<(String, bool)>,
    pub loading: Cell<bool>,
    pub writable: Cell<bool>,
    stack: gtk::Stack,
    status: adw::StatusPage,
    banner: adw::Banner,
    grid: gtk::GridView,
    list: gtk::ColumnView,
    floating: gtk::Box,
    floating_text: gtk::Label,
    floating_spinner: gtk::Spinner,
    root_model: gtk::FilterListModel,
    filter: gtk::CustomFilter,
    sorter: gtk::CustomSorter,
    columns: RefCell<HashMap<&'static str, gtk::ColumnViewColumn>>,
    dir: RefCell<Option<Rc<Dir>>>,
    subdirs: RefCell<HashMap<String, Rc<Dir>>>,
    search: RefCell<Option<Search>>,
    pending: RefCell<Vec<String>>,
    cells: RefCell<HashMap<FileItem, glib::WeakRef<gtk::Widget>>>,
    error: RefCell<Option<String>>,
    syncing: Cell<bool>,
    resort: Cell<bool>,
}

pub fn row_item(o: Option<glib::Object>) -> Option<FileItem> {
    o.and_downcast::<gtk::TreeListRow>()?.item().and_downcast()
}

/// Keeps a cell showing its list item, for as long as they're paired.
fn track(li: &gtk::ListItem, tab: &Weak<Tab>, main: Option<&gtk::Widget>, update: impl Fn(&FileItem) + 'static) {
    let update = Rc::new(update);
    let slot: RefCell<Option<(FileItem, glib::SignalHandlerId)>> = RefCell::new(None);
    let (tab, main) = (tab.clone(), main.map(|w| w.downgrade()));
    li.connect_item_notify(move |li| {
        if let Some((old, id)) = slot.take() {
            old.disconnect(id);
            old.imp().bound.set(old.imp().bound.get() - 1);
            if let (Some(tab), Some(_)) = (tab.upgrade(), &main) {
                tab.cells.borrow_mut().remove(&old);
            }
        }
        let Some(item) = row_item(li.item()) else { return };
        item.imp().bound.set(item.imp().bound.get() + 1);
        if let (Some(tab), Some(w)) = (tab.upgrade(), &main) {
            tab.cells.borrow_mut().insert(item.clone(), w.clone());
        }
        update(&item);
        let u = update.clone();
        let id = item.connect_changed(move |i| u(i));
        slot.replace(Some((item, id)));
    });
}

/// Shows the full text of a label as a tooltip, but only when it doesn't fit.
fn tip_when_cut(l: &gtk::Label) {
    l.set_has_tooltip(true);
    l.connect_query_tooltip(|l, _, _, _, tip| {
        tip.set_text(Some(&l.text()));
        l.layout().is_ellipsized()
    });
}

fn emblem(icon: &str, tip: &str) -> gtk::Image {
    let i = gtk::Image::from_icon_name(icon);
    i.set_tooltip_text(Some(tip));
    i.add_css_class("dim-label");
    i
}

fn fill_emblems(b: &gtk::Box, item: &FileItem, with_star: bool) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
    if with_star && item.starred() {
        b.append(&emblem("starred-symbolic", "Starred"));
    }
    if item.is_symlink() {
        b.append(&emblem("emblem-symbolic-link-symbolic", "Link"));
    }
    if !item.can("read") {
        b.append(&emblem("changes-prevent-symbolic", "Not accessible"));
    } else if !item.can("write") && !item.in_trash() {
        b.append(&emblem("emblem-readonly-symbolic", "Read-only"));
    }
}

fn style_state(w: &impl IsA<gtk::Widget>, item: &FileItem) {
    let faded = item.is_hidden() || item.imp().cut.get();
    if faded { w.add_css_class("hidden-file") } else { w.remove_css_class("hidden-file") }
}

impl Tab {
    pub fn new(location: gio::File) -> Rc<Self> {
        let filter = gtk::CustomFilter::new(|_| true);
        let sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
        let root_model = gtk::FilterListModel::new(None::<gio::ListModel>, Some(filter.clone()));
        let sorted = gtk::SortListModel::new(Some(root_model.clone()), Some(gtk::TreeListRowSorter::new(Some(sorter.clone()))));
        let selection = gtk::MultiSelection::new(Some(sorted));

        let grid = gtk::GridView::builder().enable_rubberband(true).max_columns(40).min_columns(1).build();
        grid.add_css_class("files-grid");
        let list = gtk::ColumnView::builder().enable_rubberband(true).show_column_separators(false).build();
        list.add_css_class("files-list");
        let scroll = |w: &gtk::Widget| gtk::ScrolledWindow::builder().child(w).vexpand(true).build();
        let stack = gtk::Stack::new();
        stack.add_named(&scroll(grid.upcast_ref()), Some("grid"));
        stack.add_named(&scroll(list.upcast_ref()), Some("list"));
        let status = adw::StatusPage::new();
        stack.add_named(&status, Some("status"));

        let banner = adw::Banner::new("");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&banner);
        content.append(&stack);

        let floating = gtk::Box::builder().spacing(8).halign(gtk::Align::End).valign(gtk::Align::End).visible(false).build();
        floating.add_css_class("floating-bar");
        let floating_spinner = gtk::Spinner::new();
        let floating_text = gtk::Label::builder().ellipsize(pango::EllipsizeMode::Middle).build();
        floating.append(&floating_spinner);
        floating.append(&floating_text);
        let widget = gtk::Overlay::builder().child(&content).build();
        widget.add_overlay(&floating);

        let tab = Rc::new(Self {
            widget,
            selection,
            location: RefCell::new(location.clone()),
            back: Default::default(),
            forward: Default::default(),
            query: Default::default(),
            sort: RefCell::new(("name".into(), false)),
            loading: Cell::new(false),
            writable: Cell::new(true),
            stack,
            status,
            banner,
            grid,
            list,
            floating,
            floating_text,
            floating_spinner,
            root_model,
            filter,
            sorter,
            columns: Default::default(),
            dir: Default::default(),
            subdirs: Default::default(),
            search: Default::default(),
            pending: Default::default(),
            cells: Default::default(),
            error: Default::default(),
            syncing: Cell::new(false),
            resort: Cell::new(false),
        });
        tab.update_filter();
        tab.build_grid();
        tab.build_list();
        tab.connect_input();
        tab.apply_view();
        tab.load(location);
        tab
    }

    pub fn win(&self) -> Option<Rc<Win>> {
        Win::of(&self.widget)
    }

    fn notify(&self) {
        if let Some(w) = self.win() {
            w.refresh();
        }
    }

    // ------------------------------------------------------------ navigation

    pub fn go(self: &Rc<Self>, to: gio::File) {
        let from = self.location.borrow().clone();
        if from.equal(&to) && self.query.borrow().is_none() {
            return;
        }
        self.forward.borrow_mut().clear();
        self.back.borrow_mut().push(from.clone());
        self.arrive(to, &from);
    }

    /// `steps` < 0 goes back.
    pub fn travel(self: &Rc<Self>, steps: i32) {
        let (from, to) = if steps < 0 { (&self.back, &self.forward) } else { (&self.forward, &self.back) };
        let origin = self.location.borrow().clone();
        for _ in 0..steps.abs() {
            let Some(next) = from.borrow_mut().pop() else { break };
            to.borrow_mut().push(self.location.replace(next));
        }
        let here = self.location.borrow().clone();
        if !here.equal(&origin) {
            self.arrive(here, &origin);
        }
    }

    pub fn up(self: &Rc<Self>) {
        let parent = self.location.borrow().parent();
        if let Some(p) = parent {
            self.go(p);
        }
    }

    /// Loads `to`, selecting the folder we just came out of.
    fn arrive(self: &Rc<Self>, to: gio::File, from: &gio::File) {
        let mut child = Some(from.clone());
        while let Some(c) = child {
            if c.has_parent(Some(&to)) {
                self.pending.replace(vec![c.uri().into()]);
                break;
            }
            child = c.parent();
        }
        self.load(to);
    }

    pub fn reload(self: &Rc<Self>) {
        if self.query.borrow().is_some() {
            let q = self.query.take();
            self.set_query(q);
            return;
        }
        let selected = self.selected().iter().map(|i| i.uri()).collect();
        self.pending.replace(selected);
        let here = self.location.borrow().clone();
        self.load(here);
    }

    fn load(self: &Rc<Self>, file: gio::File) {
        self.search.take();
        self.query.take();
        self.error.take();
        self.location.replace(file.clone());
        self.load_sort(&file);
        self.update_banner();
        self.update_columns();

        let store = gio::ListStore::new::<FileItem>();
        self.set_store(&store);
        self.dir.take();
        self.loading.set(true);
        if file.has_uri_scheme("starred") {
            self.load_starred(&store);
            self.loading.set(false);
        } else {
            let weak = Rc::downgrade(self);
            let here = file.clone();
            let dir = Dir::open(file, store, move |event| {
                let Some(tab) = weak.upgrade().filter(|t| t.location.borrow().equal(&here)) else { return };
                match event {
                    DirEvent::Loaded(result) => {
                        tab.loading.set(false);
                        if let Err(e) = result {
                            tab.load_failed(&here, &e);
                        }
                        tab.focus_view();
                        tab.notify();
                    }
                    DirEvent::Changed => tab.queue_resort(),
                    DirEvent::Gone => {
                        let mut up = here.parent();
                        while up.as_ref().is_some_and(|u| !exists(u)) {
                            up = up.and_then(|u| u.parent());
                        }
                        tab.load(up.unwrap_or_else(|| gio::File::for_path(glib::home_dir())));
                        return;
                    }
                }
                tab.select_pending();
                tab.update_state();
            });
            self.dir.replace(Some(dir));
        }
        self.update_state();
        self.notify();
    }

    fn load_starred(&self, store: &gio::ListStore) {
        let (mut items, mut gone) = (Vec::new(), Vec::new());
        for uri in starred::all() {
            match FileItem::query(&gio::File::for_uri(&uri)) {
                Ok(i) => items.push(i),
                Err(e) if e.matches(gio::IOErrorEnum::NotFound) => gone.push(uri),
                Err(_) => {}
            }
        }
        // Files on unplugged drives are "not found" too, so gone files are only hidden.
        drop(gone);
        store.extend_from_slice(&items);
    }

    fn load_failed(self: &Rc<Self>, file: &gio::File, e: &glib::Error) {
        if e.matches(gio::IOErrorEnum::NotDirectory) {
            // A path to a file: show it in its folder.
            if let Some(p) = file.parent() {
                self.pending.replace(vec![file.uri().into()]);
                self.load(p);
            }
        } else if e.matches(gio::IOErrorEnum::NotMounted) {
            let op = gtk::MountOperation::new(self.win().map(|w| w.window.clone()).as_ref());
            let (weak, file) = (Rc::downgrade(self), file.clone());
            self.loading.set(true);
            glib::spawn_future_local(async move {
                let r = file.mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op)).await;
                let Some(tab) = weak.upgrade().filter(|t| t.location.borrow().equal(&file)) else { return };
                match r {
                    Err(e) if !e.matches(gio::IOErrorEnum::AlreadyMounted) => {
                        tab.loading.set(false);
                        tab.error.replace(Some(e.message().into()));
                        tab.update_state();
                    }
                    _ => tab.load(file),
                }
            });
        } else {
            self.error.replace(Some(e.message().into()));
        }
    }

    pub fn stop(&self) {
        self.search.take();
        self.loading.set(false);
        self.update_state();
        self.notify();
    }

    // ------------------------------------------------------------ search

    pub fn set_query(self: &Rc<Self>, query: Option<Query>) {
        if *self.query.borrow() == query {
            return;
        }
        self.search.take();
        let was_searching = self.query.borrow().is_some();
        let Some(q) = query else {
            let here = self.location.borrow().clone();
            self.load(here);
            return;
        };
        self.query.replace(Some(q.clone()));
        if !was_searching {
            self.sort.replace(("relevance".into(), true));
            self.sort_changed();
        }
        self.dir.take();
        let store = gio::ListStore::new::<FileItem>();
        self.set_store(&store);
        self.loading.set(!q.is_empty());
        if !q.is_empty() {
            let here = self.location.borrow().clone();
            let recursive = config::allows("search-recursive", &here);
            let weak = Rc::downgrade(self);
            let s = search::start(q, here, recursive, config::flag("show-hidden"), store, move || {
                if let Some(tab) = weak.upgrade() {
                    tab.loading.set(false);
                    tab.update_state();
                    tab.notify();
                }
            });
            self.search.replace(Some(s));
        }
        self.update_state();
        self.notify();
    }

    // ------------------------------------------------------------ models

    fn set_store(self: &Rc<Self>, store: &gio::ListStore) {
        self.subdirs.borrow_mut().clear();
        let tree = config::flag("tree-view") && !self.is_grid() && self.query.borrow().is_none();
        let model = gtk::TreeListModel::new(store.clone(), false, false, move |o| {
            // Called just to learn whether a row can expand, so load nothing yet.
            let item = o.downcast_ref::<FileItem>()?;
            (tree && item.is_dir()).then(|| gio::ListStore::new::<FileItem>().upcast())
        });
        self.root_model.set_model(Some(&model));
        let weak = Rc::downgrade(self);
        store.connect_items_changed(move |_, _, _, _| {
            if let Some(t) = weak.upgrade() {
                t.update_state();
            }
        });
    }

    fn row_expanded(self: &Rc<Self>, row: &gtk::TreeListRow) {
        let Some(item) = row.item().and_downcast::<FileItem>() else { return };
        let uri = item.uri();
        if !row.is_expanded() {
            let inside = format!("{uri}/");
            self.subdirs.borrow_mut().retain(|u, _| *u != uri && !u.starts_with(&inside));
        } else if let Some(store) = row.children().and_downcast::<gio::ListStore>()
            && self.subdirs.borrow().get(&uri).is_none_or(|d| d.store != store)
        {
            let weak = Rc::downgrade(self);
            let dir = Dir::open(item.target(), store, move |_| {
                if let Some(t) = weak.upgrade() {
                    t.select_pending();
                }
            });
            self.subdirs.borrow_mut().insert(uri, dir);
        }
    }

    pub fn update_filter(&self) {
        let hidden = config::flag("show-hidden");
        self.filter.set_filter_func(move |o| {
            hidden || !o.downcast_ref::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<FileItem>().is_some_and(|i| i.is_hidden())
        });
        self.update_state();
    }

    /// Where the current order is remembered; searches and virtual folders don't.
    fn load_sort(&self, file: &gio::File) {
        self.writable.set(true);
        let mut sort = (config::get("sort-by"), config::flag("sort-reverse"));
        if file.has_uri_scheme("trash") {
            sort = ("trashed".into(), true);
        } else if file.has_uri_scheme("recent") {
            sort = ("recency".into(), true);
        } else if file.is_native() {
            if file.path() == glib::user_special_dir(glib::UserDirectory::Downloads) {
                sort = ("modified".into(), true);
            }
            let info = file.query_info("metadata::penguin-sort,access::can-write", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE);
            if let Ok(info) = info {
                self.writable.set(info.boolean("access::can-write"));
                if let Some((by, rev)) = info.attribute_string("metadata::penguin-sort").as_deref().and_then(|s| s.split_once(',')) {
                    sort = (by.into(), rev == "true");
                }
            }
        }
        self.sort.replace(sort);
        self.sort_changed();
    }

    pub fn set_sort(&self, by: &str, reverse: bool) {
        self.sort.replace((by.into(), reverse));
        self.sort_changed();
        let here = self.location.borrow().clone();
        if self.query.borrow().is_none() && here.is_native() {
            let _ = here.set_attribute_string(
                "metadata::penguin-sort",
                &format!("{by},{reverse}"),
                gio::FileQueryInfoFlags::NONE,
                gio::Cancellable::NONE,
            );
        }
        self.notify();
    }

    pub fn sort_changed(&self) {
        let (by, reverse) = self.sort.borrow().clone();
        let folders_first = config::flag("folders-first");
        let key = by.clone();
        self.sorter.set_sort_func(move |a, b| {
            let (Some(a), Some(b)) = (a.downcast_ref::<FileItem>(), b.downcast_ref::<FileItem>()) else {
                return gtk::Ordering::Equal;
            };
            let folders = if folders_first { b.is_dir().cmp(&a.is_dir()) } else { Ordering::Equal };
            folders
                .then_with(|| {
                    let o = if key == "name" { a.compare_names(b) } else { a.compare(b, &key) };
                    if reverse { o.reverse() } else { o }
                })
                .then_with(|| a.compare_names(b))
                .into()
        });
        // Show the order in the list header too.
        self.syncing.set(true);
        let order = if reverse { gtk::SortType::Descending } else { gtk::SortType::Ascending };
        let column = self.columns.borrow().get(by.as_str()).filter(|c| c.column_view().is_some()).cloned();
        self.list.sort_by_column(column.as_ref(), order);
        self.syncing.set(false);
    }

    /// Re-sorts after files changed, at most once a second.
    fn queue_resort(self: &Rc<Self>) {
        if self.sort.borrow().0 == "name" || self.resort.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_secs(1), move || {
            if let Some(t) = weak.upgrade() {
                t.resort.set(false);
                t.sorter.changed(gtk::SorterChange::Different);
            }
        });
    }

    // ------------------------------------------------------------ selection

    pub fn items(&self) -> impl Iterator<Item = FileItem> + '_ {
        (0..self.selection.n_items()).filter_map(|i| row_item(self.selection.item(i)))
    }

    pub fn selected(&self) -> Vec<FileItem> {
        let set = self.selection.selection();
        (0..set.size()).filter_map(|n| row_item(self.selection.item(set.nth(n as u32)))).collect()
    }

    pub fn selected_files(&self) -> Vec<gio::File> {
        self.selected().iter().map(|i| i.target()).collect()
    }

    /// Selects files now or as soon as they appear.
    pub fn select_files(&self, files: &[gio::File]) {
        self.pending.replace(files.iter().map(|f| f.uri().into()).collect());
        self.select_pending();
    }

    fn select_pending(&self) {
        if self.pending.borrow().is_empty() {
            return;
        }
        let mut found = Vec::new();
        for (pos, item) in self.items().enumerate() {
            let uri = item.uri();
            if self.pending.borrow().contains(&uri) {
                found.push(pos as u32);
            }
        }
        if found.is_empty() {
            return;
        }
        self.selection.unselect_all();
        for p in &found {
            self.selection.select_item(*p, false);
        }
        self.scroll_to(found[0]);
        if found.len() >= self.pending.borrow().len() || !self.loading.get() {
            self.pending.take();
        }
    }

    fn scroll_to(&self, pos: u32) {
        let (grid, list, is_grid) = (self.grid.clone(), self.list.clone(), self.is_grid());
        // After layout: the view may not know its size yet.
        glib::idle_add_local_once(move || {
            let n = if is_grid { grid.model() } else { list.model() }.map_or(0, |m| m.n_items());
            if pos >= n {
            } else if is_grid {
                grid.scroll_to(pos, gtk::ListScrollFlags::FOCUS, None);
            } else {
                list.scroll_to(pos, None, gtk::ListScrollFlags::FOCUS, None);
            }
        });
    }

    pub fn invert_selection(&self) {
        let all = gtk::Bitset::new_range(0, self.selection.n_items());
        let new = all.copy();
        new.subtract(&self.selection.selection());
        self.selection.set_selection(&new, &all);
    }

    pub fn select_matching(&self, pattern: &str) {
        let pattern = pattern.to_lowercase();
        self.selection.unselect_all();
        for (n, i) in self.items().enumerate() {
            if glob(&pattern, &i.name().to_lowercase()) {
                self.selection.select_item(n as u32, false);
            }
        }
    }

    /// The on-screen cell of an item, for anchoring popovers.
    pub fn cell(&self, item: &FileItem) -> Option<gtk::Widget> {
        self.cells.borrow().get(item).and_then(|w| w.upgrade())
    }

    // ------------------------------------------------------------ appearance

    pub fn is_grid(&self) -> bool {
        config::get("view") != "list"
    }

    pub fn focus_view(&self) {
        // Only when the user isn't already typing somewhere.
        let focus = self.widget.root().and_then(|r| r.focus());
        if focus.is_none_or(|f| !f.is::<gtk::Text>()) {
            if self.is_grid() { self.grid.grab_focus() } else { self.list.grab_focus() };
        }
    }

    fn set_rubberband(&self, on: bool) {
        self.grid.set_enable_rubberband(on);
        self.list.set_enable_rubberband(on);
    }

    /// Like `focus_view`, but also takes focus away from an entry.
    pub fn focus_results(&self) {
        if self.is_grid() { self.grid.grab_focus() } else { self.list.grab_focus() };
    }

    /// Applies view mode, zoom, captions, columns and click policy.
    pub fn apply_view(self: &Rc<Self>) {
        let grid = self.is_grid();
        let none = None::<&gtk::MultiSelection>;
        // The hidden view gets no model, so it costs nothing.
        self.grid.set_model(none);
        self.list.set_model(none);
        self.build_factory();
        self.update_columns();
        if grid {
            self.grid.set_model(Some(&self.selection));
        } else {
            self.list.set_model(Some(&self.selection));
        }
        let single = config::get("click-policy") == "single";
        self.grid.set_single_click_activate(single);
        self.list.set_single_click_activate(single);
        self.update_state();
    }

    fn update_banner(self: &Rc<Self>) {
        let here = self.location.borrow();
        let trash = here.has_uri_scheme("trash");
        let scripts = here.path().is_some_and(|p| p == actions::scripts_dir());
        let templates = here.path().is_some() && here.path() == glib::user_special_dir(glib::UserDirectory::Templates);
        self.banner.set_button_label(trash.then_some("Empty _Trash…"));
        if trash {
            self.banner.set_title("Items in the trash still take up space");
        } else if scripts {
            self.banner.set_title("Executable files in this folder will appear in the Scripts menu");
        } else if templates {
            self.banner.set_title("Files in this folder can be used as templates for new documents");
        }
        self.banner.set_revealed(scripts || templates);
    }

    pub fn update_state(&self) {
        let here = self.location.borrow().clone();
        let empty = self.selection.n_items() == 0;
        if here.has_uri_scheme("trash") {
            self.banner.set_revealed(!empty && self.query.borrow().is_none());
        }
        let page = |icon: &str, title: &str, text: &str| {
            self.status.set_icon_name(Some(icon));
            self.status.set_title(title);
            self.status.set_description(Some(&glib::markup_escape_text(text)));
        };
        if let Some(e) = &*self.error.borrow() {
            page("dialog-error-symbolic", "Unable to Access Location", e);
        } else if let Some(q) = &*self.query.borrow() {
            if q.is_empty() {
                page("edit-find-symbolic", "Search This Folder", "");
            } else {
                page("edit-find-symbolic", "No Results Found", "Try a different search.");
            }
        } else if here.has_uri_scheme("trash") {
            page("user-trash-symbolic", "Trash Is Empty", "");
        } else if here.has_uri_scheme("starred") {
            page("starred-symbolic", "No Starred Files", "");
        } else if here.has_uri_scheme("recent") {
            page("document-open-recent-symbolic", "No Recent Files", "");
        } else if here.has_uri_scheme("network") {
            page("network-computer-symbolic", "No Known Connections", "Enter an address below to connect to a server.");
        } else {
            page("folder-symbolic", "Folder Is Empty", "");
        }
        let show = if self.error.borrow().is_some() || (empty && !self.loading.get()) {
            "status"
        } else if self.is_grid() {
            "grid"
        } else {
            "list"
        };
        self.stack.set_visible_child_name(show);
        self.update_floating();
    }

    fn update_floating(&self) {
        let loading = self.loading.get();
        self.floating_spinner.set_visible(loading);
        self.floating_spinner.set_spinning(loading);
        let text = if self.selection.selection().is_empty() {
            match (loading, self.query.borrow().is_some()) {
                (true, true) => "Searching…".into(),
                (true, false) => "Loading…".into(),
                _ => String::new(),
            }
        } else {
            describe(&self.selected())
        };
        self.floating.set_visible(!text.is_empty());
        self.floating_text.set_text(&text);
    }

    // ------------------------------------------------------------ cells

    fn build_grid(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.grid.connect_activate(move |_, pos| {
            if let Some(t) = weak.upgrade() {
                t.activate(pos);
            }
        });
    }

    fn activate(self: &Rc<Self>, pos: u32) {
        let mut items = self.selected();
        let clicked = row_item(self.selection.item(pos));
        // Opening a whole selection must include the item that was activated.
        if let Some(c) = clicked.filter(|c| !items.contains(c)) {
            items = vec![c];
        }
        actions::open(self, items, Where::Here);
    }

    fn build_factory(self: &Rc<Self>) {
        let f = gtk::SignalListItemFactory::new();
        let size = GRID_SIZES[config::int("grid-zoom").clamp(0, 4) as usize];
        let weak = Rc::downgrade(self);
        f.connect_setup(move |_, li| {
            let li = li.downcast_ref::<gtk::ListItem>().unwrap();
            let cell = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).valign(gtk::Align::Start).build();
            cell.set_width_request((size + 34).max(100));
            cell.add_css_class("file-cell");
            let image = FileImage::new(size);
            let frame = gtk::Overlay::builder().child(&image).height_request(size).build();
            let emblems = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).halign(gtk::Align::End).valign(gtk::Align::Center).build();
            frame.add_overlay(&emblems);
            cell.append(&frame);
            let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let label = || gtk::Label::builder().justify(gtk::Justification::Center).ellipsize(pango::EllipsizeMode::Middle).max_width_chars(8).hexpand(true).build();
            let name = label();
            name.set_wrap(true);
            name.set_wrap_mode(pango::WrapMode::WordChar);
            name.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
            name.set_lines(3);
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrInt::new_insert_hyphens(false));
            name.set_attributes(Some(&attrs));
            labels.append(&name);
            tip_when_cut(&name);
            let captions: Vec<_> = config::list("captions").into_iter().filter(|c| c != "none").map(|id| {
                let l = label();
                l.add_css_class("caption");
                l.add_css_class("dim-label");
                labels.append(&l);
                (id, l)
            }).collect();
            cell.append(&labels);
            li.set_child(Some(&cell));
            attach(&cell, li, &weak);
            let c = cell.clone();
            track(li, &weak, Some(cell.upcast_ref()), move |item| {
                image.show(item);
                name.set_text(&item.name());
                for (id, l) in &captions {
                    l.set_text(&item.field(id));
                }
                item.load_count();
                fill_emblems(&emblems, item, true);
                style_state(&c, item);
                thumb::request(item);
            });
        });
        if self.is_grid() {
            self.grid.set_factory(Some(&f));
        }
        if let Some(c) = self.columns.borrow().get("name") {
            c.set_factory(Some(&self.name_factory()));
        }
    }

    fn name_factory(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let f = gtk::SignalListItemFactory::new();
        let size = LIST_SIZES[config::int("list-zoom").clamp(0, 2) as usize];
        let weak = Rc::downgrade(self);
        f.connect_setup(move |_, li| {
            let li = li.downcast_ref::<gtk::ListItem>().unwrap();
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            cell.add_css_class("file-cell");
            let image = FileImage::new(size);
            let frame = gtk::Box::builder().width_request(size).height_request(size).valign(gtk::Align::Center).build();
            image.set_hexpand(true);
            frame.append(&image);
            let name = gtk::Label::builder().ellipsize(pango::EllipsizeMode::Middle).xalign(0.0).build();
            let path = gtk::Label::builder().ellipsize(pango::EllipsizeMode::Start).xalign(0.0).visible(false).build();
            path.add_css_class("caption");
            path.add_css_class("dim-label");
            let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
            text.append(&name);
            tip_when_cut(&name);
            text.append(&path);
            let emblems = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let quote = gtk::Label::builder().wrap(true).max_width_chars(60).selectable(true).build();
            let snippet = gtk::MenuButton::builder()
                .icon_name("quotation-symbolic").tooltip_text("Full Text Match").valign(gtk::Align::Center).visible(false)
                .popover(&gtk::Popover::builder().child(&quote).build()).build();
            snippet.add_css_class("flat");
            let expander = gtk::TreeExpander::builder().child(&frame).indent_for_icon(true).focusable(false).build();
            cell.append(&expander);
            cell.append(&text);
            cell.append(&emblems);
            cell.append(&snippet);
            li.set_child(Some(&cell));
            attach(&cell, li, &weak);

            let slot: RefCell<Option<(gtk::TreeListRow, glib::SignalHandlerId)>> = RefCell::new(None);
            let (e, w) = (expander.clone(), weak.clone());
            li.connect_item_notify(move |li| {
                if let Some((row, id)) = slot.take() {
                    row.disconnect(id);
                }
                let row = li.item().and_downcast::<gtk::TreeListRow>();
                e.set_list_row(row.as_ref());
                let tree = config::flag("tree-view") && w.upgrade().is_some_and(|t| t.query.borrow().is_none());
                e.set_hide_expander(!tree);
                e.set_indent_for_icon(tree);
                if let Some(row) = row {
                    let w = w.clone();
                    let id = row.connect_expanded_notify(move |r| {
                        if let Some(t) = w.upgrade() {
                            t.row_expanded(r);
                        }
                    });
                    slot.replace(Some((row, id)));
                }
            });
            let (c, w) = (cell.clone(), weak.clone());
            track(li, &weak, Some(cell.upcast_ref()), move |item| {
                image.show(item);
                name.set_text(&item.name());
                let here = w.upgrade().map(|t| (t.query.borrow().is_some(), t.location.borrow().clone()));
                let (searching, here) = here.unzip();
                let virt = here.is_some_and(|h| h.has_uri_scheme("recent") || h.has_uri_scheme("starred"));
                path.set_visible(searching == Some(true) || virt);
                if path.is_visible() {
                    path.set_text(&item.field("location"));
                }
                let hit = item.imp().snippet.borrow().clone();
                snippet.set_visible(hit.is_some());
                quote.set_text(&hit.unwrap_or_default());
                fill_emblems(&emblems, item, false);
                style_state(&c, item);
                thumb::request(item);
            });
        });
        f
    }

    fn build_list(self: &Rc<Self>) {
        for (id, title, width) in COLUMNS {
            let factory = if *id == "name" { self.name_factory() } else { self.text_factory(id) };
            let c = gtk::ColumnViewColumn::new(Some(if *id == "star" { "" } else { title }), Some(factory));
            c.set_id(Some(id));
            c.set_expand(*id == "name");
            c.set_resizable(*id != "star");
            if *width > 0 {
                c.set_fixed_width(*width);
            }
            // Makes the header clickable; the real sorting is in `sort_changed`.
            c.set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
            self.columns.borrow_mut().insert(id, c);
        }
        if let Some(s) = self.list.sorter().and_downcast::<gtk::ColumnViewSorter>() {
            let weak = Rc::downgrade(self);
            s.connect_changed(move |s, _| {
                let Some(t) = weak.upgrade().filter(|t| !t.syncing.get()) else { return };
                if let Some(id) = s.primary_sort_column().and_then(|c| c.id()) {
                    t.set_sort(&id, s.primary_sort_order() == gtk::SortType::Descending);
                }
            });
        }
        let weak = Rc::downgrade(self);
        self.list.connect_activate(move |_, pos| {
            if let Some(t) = weak.upgrade() {
                t.activate(pos);
            }
        });
    }

    fn text_factory(self: &Rc<Self>, id: &'static str) -> gtk::SignalListItemFactory {
        let f = gtk::SignalListItemFactory::new();
        let weak = Rc::downgrade(self);
        f.connect_setup(move |_, li| {
            let li = li.downcast_ref::<gtk::ListItem>().unwrap();
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.add_css_class("file-cell");
            if id == "star" {
                let b = gtk::ToggleButton::builder().valign(gtk::Align::Center).halign(gtk::Align::Center).hexpand(true).focusable(false).build();
                b.add_css_class("flat");
                b.add_css_class("circular");
                b.add_css_class("star");
                b.add_css_class("dim-label");
                cell.append(&b);
                let (l, w) = (li.downgrade(), weak.clone());
                b.connect_clicked(move |b| {
                    if let (Some(item), Some(tab)) = (l.upgrade().and_then(|l| row_item(l.item())), w.upgrade()) {
                        actions::set_starred(&tab, &[item], b.is_active());
                    }
                });
                track(li, &weak, None, move |item| {
                    let on = item.starred();
                    b.set_active(on);
                    b.set_icon_name(if on { "starred-symbolic" } else { "non-starred-symbolic" });
                    b.set_tooltip_text(Some(if on { "Unstar" } else { "Star" }));
                });
            } else {
                let l = gtk::Label::builder().ellipsize(pango::EllipsizeMode::End).xalign(0.0).hexpand(true).build();
                l.add_css_class("dim-label");
                l.add_css_class("numeric");
                cell.append(&l);
                track(li, &weak, None, move |item| {
                    l.set_text(&item.field(id));
                    if id == "size" {
                        item.load_count();
                    }
                });
            }
            li.set_child(Some(&cell));
            attach(&cell, li, &weak);
        });
        f
    }

    /// Shows the chosen columns, plus what the location calls for.
    pub fn update_columns(&self) {
        let here = self.location.borrow();
        let mut ids: Vec<String> = std::iter::once("name".into()).chain(config::list("columns")).collect();
        let special: &[&str] = match () {
            _ if here.has_uri_scheme("trash") => &["original", "trashed"],
            _ if here.has_uri_scheme("recent") => &["recency"],
            _ => &[],
        };
        if !special.is_empty() {
            ids.retain(|i| i != "modified" && i != "star");
            ids.extend(special.iter().map(|s| s.to_string()));
        }
        let old = self.list.columns();
        let shown: Vec<_> = (0..old.n_items()).filter_map(|i| old.item(i).and_downcast::<gtk::ColumnViewColumn>()?.id()).collect();
        if shown.iter().map(|s| s.as_str()).eq(ids.iter().map(String::as_str)) {
            return;
        }
        while let Some(c) = old.item(0).and_downcast::<gtk::ColumnViewColumn>() {
            self.list.remove_column(&c);
        }
        for id in ids {
            if let Some(c) = self.columns.borrow().get(id.as_str()) {
                self.list.append_column(c);
            }
        }
    }

    // ------------------------------------------------------------ input

    fn connect_input(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.selection.connect_selection_changed(move |_, _, _| {
            if let Some(t) = weak.upgrade() {
                t.update_floating();
            }
        });
        let weak = Rc::downgrade(self);
        self.banner.connect_button_clicked(move |b| {
            if weak.upgrade().is_some() {
                actions::empty_trash(b);
            }
        });

        // Clicks on empty space. Cells claim theirs first.
        let click = gtk::GestureClick::builder().button(0).build();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |g, _, x, y| {
            let Some(t) = weak.upgrade() else { return };
            let mut hit = t.stack.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(w) = hit {
                if w.has_css_class("file-cell") || w.is::<gtk::Button>() || w.is::<gtk::Scrollbar>() || w.css_name() == "header" {
                    return;
                }
                hit = w.parent();
            }
            let held = g.current_event_state().intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK);
            match g.current_button() {
                gdk::BUTTON_PRIMARY if !held => {
                    t.selection.unselect_all();
                    t.focus_view();
                }
                gdk::BUTTON_SECONDARY => {
                    t.selection.unselect_all();
                    actions::popup(&t, &actions::background_menu(&t), t.stack.upcast_ref(), x, y);
                }
                _ => {}
            }
        });
        self.stack.add_controller(click);

        // Dropping on empty space puts files in this folder.
        let weak = Rc::downgrade(self);
        self.stack.add_controller(drop_target(move || {
            let t = weak.upgrade()?;
            let ok = t.query.borrow().is_none();
            ok.then(|| t.location.borrow().clone())
        }));

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let stop = glib::Propagation::Stop;
            let Some((t, w)) = weak.upgrade().and_then(|t| t.win().map(|w| (t, w))) else { return glib::Propagation::Proceed };
            let modified = state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK);
            if modified {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::space => actions::preview(&t),
                gdk::Key::Escape => drop(t.selection.unselect_all()),
                _ => match key.to_unicode() {
                    Some(c @ ('/' | '~')) => w.start_location(Some(&c.to_string())),
                    // Just start typing to search.
                    Some(c) if !c.is_control() && !c.is_whitespace() => w.start_search(Some(&c.to_string())),
                    _ => return glib::Propagation::Proceed,
                },
            }
            stop
        });
        self.widget.add_controller(keys);

        // Left and Right fold the tree. Captured, or the list would move between columns.
        let fold = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(self);
        fold.connect_key_pressed(move |_, key, _, state| {
            let proceed = glib::Propagation::Proceed;
            let mods = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SHIFT_MASK;
            let open = match key {
                gdk::Key::Right => true,
                gdk::Key::Left => false,
                _ => return proceed,
            };
            let Some(t) = weak.upgrade().filter(|_| config::flag("tree-view") && !state.intersects(mods)) else { return proceed };
            let set = t.selection.selection();
            let row = (set.size() == 1).then(|| t.selection.item(set.nth(0))).flatten().and_downcast::<gtk::TreeListRow>();
            let Some(row) = row else { return proceed };
            if row.is_expandable() && row.is_expanded() != open {
                row.set_expanded(open);
            } else if let Some(p) = row.parent().filter(|_| !open) {
                let at = (0..t.selection.n_items()).find(|i| t.selection.item(*i).as_ref() == Some(p.upcast_ref()));
                if let Some(at) = at {
                    t.list.scroll_to(at, None, gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT, None);
                }
            }
            glib::Propagation::Stop
        });
        self.list.add_controller(fold);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll.connect_scroll(move |c, _, dy| {
            if !c.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) {
                return glib::Propagation::Proceed;
            }
            zoom(if dy < 0.0 { 1 } else { -1 });
            glib::Propagation::Stop
        });
        self.stack.add_controller(scroll);
    }
}

/// `*` and `?` matching.
fn glob(pattern: &str, text: &str) -> bool {
    use glib::translate::{ToGlibPtr, from_glib};
    unsafe { from_glib(glib::ffi::g_pattern_match_simple(pattern.to_glib_none().0, text.to_glib_none().0)) }
}

/// Steps the zoom level; 0 resets it.
pub fn zoom(step: i32) {
    let (key, max, default) = if config::get("view") == "list" { ("list-zoom", 2, 0) } else { ("grid-zoom", 4, 2) };
    config::set(key, if step == 0 { default } else { (config::int(key) + step).clamp(0, max) });
}

/// Right and middle click, dragging, and dropping onto folders.
fn attach(cell: &gtk::Box, li: &gtk::ListItem, tab: &Weak<Tab>) {
    let item = {
        let li = li.downgrade();
        move || li.upgrade().and_then(|l| row_item(l.item()))
    };
    let click = gtk::GestureClick::builder().button(0).build();
    let (l, t, it, c) = (li.downgrade(), tab.clone(), item.clone(), cell.downgrade());
    click.connect_pressed(move |g, _, x, y| {
        let (Some(li), Some(tab), Some(item), Some(cell)) = (l.upgrade(), t.upgrade(), it(), c.upgrade()) else { return };
        match g.current_button() {
            gdk::BUTTON_SECONDARY => {
                g.set_state(gtk::EventSequenceState::Claimed);
                if !li.is_selected() {
                    tab.selection.select_item(li.position(), true);
                }
                actions::popup(&tab, &actions::selection_menu(&tab), cell.upcast_ref(), x, y);
            }
            gdk::BUTTON_MIDDLE => {
                g.set_state(gtk::EventSequenceState::Claimed);
                actions::open(&tab, vec![item], Where::Tab);
            }
            _ => {}
        }
    });
    // Dragging from a file moves it; only drags from empty space draw a selection box.
    let t = tab.clone();
    click.connect_begin(move |_, _| t.upgrade().iter().for_each(|t| t.set_rubberband(false)));
    let t = tab.clone();
    click.connect_end(move |_, _| t.upgrade().iter().for_each(|t| t.set_rubberband(true)));
    cell.add_controller(click);

    let drag = gtk::DragSource::builder().actions(gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK).build();
    let (l, t) = (li.downgrade(), tab.clone());
    drag.connect_prepare(move |_, _, _| {
        let (li, tab) = (l.upgrade()?, t.upgrade()?);
        if !li.is_selected() {
            tab.selection.select_item(li.position(), true);
        }
        let files: Vec<_> = tab.selected().iter().map(|i| if i.in_trash() { i.file().clone() } else { i.target() }).collect();
        Some(gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()))
    });
    let (c, it) = (cell.downgrade(), item.clone());
    drag.connect_drag_begin(move |s, _| {
        if let (Some(cell), Some(item)) = (c.upgrade(), it()) {
            let icon = gtk::IconTheme::for_display(&cell.display()).lookup_by_gicon(
                &item.icon(), 48, cell.scale_factor(), cell.direction(), gtk::IconLookupFlags::empty());
            s.set_icon(Some(&icon), 24, 24);
        }
    });
    cell.add_controller(drag);

    let it = item.clone();
    let target = drop_target(move || it().filter(|i| i.is_dir() && !i.in_trash()).map(|i| i.target()));
    // Hovering over a folder opens it, so files can be dropped deeper.
    let timer: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
    let (tm, t) = (timer.clone(), tab.clone());
    target.connect_enter(move |_, _, _| {
        if let Some(folder) = item().filter(|i| i.is_dir()) {
            let (t, slot) = (t.clone(), tm.clone());
            let id = glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                slot.take();
                if let Some(t) = t.upgrade() {
                    t.go(folder.target());
                }
            });
            if let Some(old) = tm.replace(Some(id)) {
                old.remove();
            }
        }
        gdk::DragAction::COPY
    });
    let stop = move || {
        if let Some(id) = timer.take() {
            id.remove();
        }
    };
    let s = stop.clone();
    target.connect_leave(move |_| s());
    target.connect_current_drop_notify(move |t| {
        if t.current_drop().is_none() {
            stop();
        }
    });
    cell.add_controller(target);
}

/// Accepts files for the folder that `dest` returns.
pub fn drop_target(dest: impl Fn() -> Option<gio::File> + 'static) -> gtk::DropTarget {
    let all = gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK;
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), all);
    target.set_preload(true);
    let dest = Rc::new(dest);
    let d = dest.clone();
    target.connect_accept(move |t, drop| d().is_some() && drop.formats().contains_type(gdk::FileList::static_type()) && !t.actions().is_empty());
    let d = dest.clone();
    target.connect_motion(move |t, _, _| match (d(), t.current_drop()) {
        (Some(dest), Some(drop)) => {
            let files = t.value_as::<gdk::FileList>().map(|l| l.files()).unwrap_or_default();
            choose_action(drop.actions(), &files, &dest)
        }
        _ => gdk::DragAction::empty(),
    });
    target.connect_drop(move |t, value, _, _| {
        let (Some(dest), Ok(list), Some(drop)) = (dest(), value.get::<gdk::FileList>(), t.current_drop()) else { return false };
        let files = list.files();
        let action = choose_action(drop.actions(), &files, &dest);
        receive(&files, &dest, action);
        !action.is_empty()
    });
    target
}

/// Modifiers leave a single action; otherwise move within a disk and copy between disks.
pub fn choose_action(offered: gdk::DragAction, files: &[gio::File], dest: &gio::File) -> gdk::DragAction {
    use gdk::DragAction as A;
    if offered == A::COPY || offered == A::MOVE || offered == A::LINK {
        return offered;
    }
    let fs = |f: &gio::File| {
        let i = f.query_info("id::filesystem", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE).ok()?;
        i.attribute_string("id::filesystem")
    };
    let same = files.first().is_none_or(|f| f.has_uri_scheme("trash") || (fs(f).is_some() && fs(f) == fs(dest)));
    let moving = dest.has_uri_scheme("trash") || same;
    if moving && offered.contains(A::MOVE) { A::MOVE } else if offered.contains(A::COPY) { A::COPY } else { A::empty() }
}

pub fn receive(files: &[gio::File], dest: &gio::File, action: gdk::DragAction) {
    if dest.has_uri_scheme("starred") {
        starred::set(&files.iter().map(|f| f.uri().into()).collect::<Vec<_>>(), true);
        actions::refresh_all();
        return;
    }
    if dest.has_uri_scheme("trash") {
        ops::run(Op::on(Kind::Trash, files.iter().cloned()), |_| {});
        return;
    }
    let kind = match action {
        gdk::DragAction::MOVE => Kind::Move,
        gdk::DragAction::LINK => Kind::Link,
        gdk::DragAction::COPY => Kind::Copy,
        _ => return,
    };
    // Moving something to where it already is, or onto itself, is nothing.
    let files: Vec<_> = files.iter().filter(|f| !f.equal(dest) && !(kind == Kind::Move && f.has_parent(Some(dest)))).cloned().collect();
    ops::run(Op::into_dir(kind, &files, dest), |_| {});
}

/// Status text for a selection, worded like Nautilus.
fn describe(items: &[FileItem]) -> String {
    let (dirs, files): (Vec<_>, Vec<_>) = items.iter().partition(|i| i.is_dir());
    let size = || glib::format_size(files.iter().map(|f| f.size().max(0) as u64).sum::<u64>());
    let mut parts = Vec::new();
    match dirs[..] {
        [] => {}
        [d] => parts.push(match d.field("size") {
            s if s.is_empty() => format!("“{}” selected", d.name()),
            s => format!("“{}” selected (containing {s})", d.name()),
        }),
        _ => parts.push(format!("{} folders selected", dirs.len())),
    }
    let other = if dirs.is_empty() { "" } else { "other " };
    match files[..] {
        [] => {}
        [f] if dirs.is_empty() => parts.push(format!("“{}” selected ({})", f.name(), size())),
        [_] => parts.push(format!("1 {other}item selected ({})", size())),
        _ => parts.push(format!("{} {other}items selected ({})", files.len(), size())),
    }
    parts.join(", ")
}
