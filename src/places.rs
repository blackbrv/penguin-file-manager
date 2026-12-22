//! The sidebar: built-in places, bookmarks, and drives.
use crate::{
    actions, config, dialogs,
    file::{FileItem, exists, pretty},
    properties, view,
    window::{Where, Win},
};
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use std::{cell::RefCell, path::PathBuf, rc::{Rc, Weak}};

#[derive(Clone)]
struct Place {
    section: u8,
    name: String,
    icon: gio::Icon,
    file: Option<gio::File>,
    tip: String,
    bookmark: bool,
    mount: Option<gio::Mount>,
    volume: Option<gio::Volume>,
}

pub struct Places {
    pub list: gtk::ListBox,
    pub widget: gtk::ScrolledWindow,
    entries: RefCell<Vec<Place>>,
    win: RefCell<Weak<Win>>,
    handlers: RefCell<Vec<(glib::Object, glib::SignalHandlerId)>>,
}

impl Drop for Places {
    fn drop(&mut self) {
        // The volume monitor is shared and outlives the window.
        for (o, id) in self.handlers.take() {
            o.disconnect(id);
        }
    }
}

// ---------------------------------------------------------------- bookmarks (shared with GTK and Nautilus)

fn bookmarks_path() -> PathBuf {
    glib::user_config_dir().join("gtk-3.0/bookmarks")
}

fn parse(text: &str) -> Vec<(String, Option<String>)> {
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| match l.split_once(' ') {
        Some((u, name)) => (u.into(), Some(name.into())),
        None => (l.into(), None),
    }).collect()
}

fn bookmarks() -> Vec<(String, Option<String>)> {
    parse(&std::fs::read_to_string(bookmarks_path()).unwrap_or_default())
}

fn save(marks: &[(String, Option<String>)]) {
    let text: String = marks.iter().map(|(u, n)| match n {
        Some(n) => format!("{u} {n}\n"),
        None => format!("{u}\n"),
    }).collect();
    let _ = std::fs::create_dir_all(bookmarks_path().parent().unwrap());
    // Replaces atomically: other apps use this file too.
    if let Err(e) = glib::file_set_contents(bookmarks_path(), text.as_bytes()) {
        dialogs::error("Could Not Save Bookmarks", e.message());
    }
    Win::all().iter().for_each(|w| {
        w.places.rebuild();
        w.refresh();
    });
}

pub fn is_bookmarked(f: &gio::File) -> bool {
    bookmarks().iter().any(|b| b.0 == f.uri())
}

pub fn add_bookmark(f: &gio::File) {
    if !is_bookmarked(f) {
        let mut all = bookmarks();
        all.push((f.uri().into(), None));
        save(&all);
    }
}

pub fn remove_bookmark(f: &gio::File) {
    let mut all = bookmarks();
    all.retain(|b| b.0 != f.uri());
    save(&all);
}

fn rename_bookmark(f: &gio::File, name: &str) {
    let mut all = bookmarks();
    if let Some(b) = all.iter_mut().find(|b| b.0 == f.uri()) {
        b.1 = (!name.trim().is_empty()).then(|| name.trim().to_string());
    }
    save(&all);
}

/// Moves one bookmark to where another is.
fn reorder(from: &str, to: &str) {
    let mut all = bookmarks();
    let at = |all: &[(String, _)], u: &str| all.iter().position(|b| b.0 == u);
    if let (Some(a), Some(b)) = (at(&all, from), at(&all, to)) {
        let m = all.remove(a);
        all.insert(b, m);
        save(&all);
    }
}

/// The name of a well-known location, or its file name.
pub fn title(f: &gio::File) -> String {
    let virt = [("trash:///", "Trash"), ("recent:///", "Recent"), ("starred:///", "Starred"), ("network:///", "Network"), ("computer:///", "Computer")];
    if let Some((_, t)) = virt.iter().find(|v| f.uri() == v.0) {
        return t.to_string();
    }
    if let Some(p) = f.path() {
        if p == glib::home_dir() {
            return "Home".into();
        }
        if p.as_os_str() == "/" {
            return "Computer".into();
        }
    }
    if let Some(m) = mounts().into_iter().find(|m| m.root().equal(f)) {
        return m.name().into();
    }
    match f.basename() {
        Some(n) if f.is_native() => n.to_string_lossy().into_owned(),
        // Names of remote files can differ from what's in their address.
        _ => f.query_info("standard::display-name", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .map(|i| i.display_name().to_string())
            .unwrap_or_else(|_| f.basename().map_or(f.uri().to_string(), |n| n.to_string_lossy().into_owned())),
    }
}

pub fn mounts() -> Vec<gio::Mount> {
    gio::VolumeMonitor::get().mounts().into_iter().filter(|m| !m.is_shadowed()).collect()
}

fn themed(name: &str) -> gio::Icon {
    gio::ThemedIcon::new(name).upcast()
}

fn collect() -> Vec<Place> {
    let mut out = Vec::new();
    let mut add = |section, name: &str, icon: &str, file: gio::File| {
        let tip = pretty(&file);
        out.push(Place { section, name: name.into(), icon: themed(icon), file: Some(file), tip, bookmark: false, mount: None, volume: None });
    };
    let home = glib::home_dir();
    add(0, "Home", "user-home-symbolic", gio::File::for_path(&home));
    if config::flag("show-recent") {
        add(0, "Recent", "document-open-recent-symbolic", gio::File::for_uri("recent:///"));
    }
    if config::flag("show-starred") {
        add(0, "Starred", "starred-symbolic", gio::File::for_uri("starred:///"));
    }
    if let Some(d) = glib::user_special_dir(glib::UserDirectory::Desktop).filter(|d| *d != home && config::flag("show-desktop") && d.is_dir()) {
        add(0, "Desktop", "user-desktop-symbolic", gio::File::for_path(d));
    }
    if config::flag("show-network") {
        add(0, "Network", "network-computer-symbolic", gio::File::for_uri("network:///"));
    }
    add(0, "Trash", "user-trash-symbolic", gio::File::for_uri("trash:///"));

    for (uri, name) in bookmarks() {
        let file = gio::File::for_uri(&uri);
        // Local bookmarks whose folder is gone stay hidden until it's back.
        if file.is_native() && !file.query_exists(gio::Cancellable::NONE) {
            continue;
        }
        let icon = match file.path() {
            Some(p) => {
                use glib::UserDirectory::*;
                let known = [(Documents, "folder-documents-symbolic"), (Downloads, "folder-download-symbolic"), (Music, "folder-music-symbolic"),
                    (Pictures, "folder-pictures-symbolic"), (Videos, "folder-videos-symbolic"), (Templates, "folder-templates-symbolic")];
                known.iter().find(|k| glib::user_special_dir(k.0).as_ref() == Some(&p)).map_or("folder-symbolic", |k| k.1)
            }
            None => "folder-remote-symbolic",
        };
        let name = name.unwrap_or_else(|| file.basename().map_or(uri, |n| n.to_string_lossy().into_owned()));
        let tip = pretty(&file);
        out.push(Place { section: 1, name, icon: themed(icon), file: Some(file), tip, bookmark: true, mount: None, volume: None });
    }

    let monitor = gio::VolumeMonitor::get();
    for v in monitor.volumes() {
        let mount = v.get_mount();
        let file = mount.as_ref().map(|m| m.root());
        let tip = file.as_ref().map_or_else(|| v.identifier("unix-device").unwrap_or_default().to_string(), pretty);
        out.push(Place { section: 2, name: v.name().into(), icon: v.symbolic_icon(), file, tip, bookmark: false, mount, volume: Some(v) });
    }
    for m in monitor.mounts() {
        if m.volume().is_none() && !m.is_shadowed() {
            let root = m.root();
            let tip = pretty(&root);
            out.push(Place { section: 2, name: m.name().into(), icon: m.symbolic_icon(), file: Some(root), tip, bookmark: false, mount: Some(m), volume: None });
        }
    }
    out
}

impl Places {
    pub fn new() -> Rc<Self> {
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
        list.add_css_class("places");
        list.add_css_class("navigation-sidebar");
        list.set_header_func(|row, before| {
            let section = |r: &gtk::ListBoxRow| r.widget_name();
            let split = before.is_some_and(|b| section(b) != section(row));
            row.set_header(split.then(|| gtk::Separator::new(gtk::Orientation::Horizontal)).as_ref());
        });
        let widget = gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
        let me = Rc::new(Self { list, widget, entries: Default::default(), win: Default::default(), handlers: Default::default() });
        let weak = Rc::downgrade(&me);
        me.list.connect_row_activated(move |_, row| {
            if let Some(me) = weak.upgrade() {
                let place = me.entries.borrow().get(row.index() as usize).cloned();
                if let Some(p) = place {
                    me.open(&p, Where::Here);
                }
            }
        });
        let monitor = gio::VolumeMonitor::get();
        for signal in ["mount-added", "mount-removed", "mount-changed", "volume-added", "volume-removed", "volume-changed"] {
            let weak = Rc::downgrade(&me);
            let id = monitor.connect_local(signal, false, move |_| {
                if let Some(me) = weak.upgrade() {
                    me.rebuild();
                }
                None
            });
            me.handlers.borrow_mut().push((monitor.clone().upcast(), id));
        }
        // Folders dropped below the rows become bookmarks.
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
        drop.connect_drop(|_, v, _, _| {
            let Ok(files) = v.get::<gdk::FileList>() else { return false };
            let folder = |f: &gio::File| f.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) == gio::FileType::Directory;
            files.files().iter().filter(|f| folder(f)).for_each(add_bookmark);
            true
        });
        me.widget.add_controller(drop);
        me.rebuild();
        me
    }

    pub fn attach(&self, win: &Rc<Win>) {
        self.win.replace(Rc::downgrade(win));
    }

    pub fn rebuild(self: &Rc<Self>) {
        let entries = collect();
        self.list.remove_all();
        for p in &entries {
            self.list.append(&self.row(p));
        }
        self.entries.replace(entries);
        if let Some(w) = self.win.borrow().upgrade() {
            self.select(&w.tab().location.borrow());
        }
    }

    /// Highlights the row of the current location, if it has one.
    pub fn select(&self, here: &gio::File) {
        let at = self.entries.borrow().iter().position(|p| p.file.as_ref().is_some_and(|f| f.equal(here)));
        let row = at.and_then(|i| self.list.row_at_index(i as i32));
        self.list.select_row(row.as_ref());
    }

    fn row(self: &Rc<Self>, p: &Place) -> gtk::ListBoxRow {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        b.append(&gtk::Image::from_gicon(&p.icon));
        b.append(&gtk::Label::builder().label(&p.name).xalign(0.0).hexpand(true).ellipsize(pango::EllipsizeMode::Middle).build());
        let row = gtk::ListBoxRow::builder().child(&b).tooltip_text(&p.tip).name(p.section.to_string()).build();
        if p.mount.as_ref().is_some_and(|m| m.can_eject() || m.can_unmount()) {
            let eject = gtk::Button::builder().icon_name("media-eject-symbolic").tooltip_text("Eject").valign(gtk::Align::Center).build();
            eject.add_css_class("flat");
            let (weak, place) = (Rc::downgrade(self), p.clone());
            eject.connect_clicked(move |_| {
                if let Some(me) = weak.upgrade() {
                    me.eject(&place);
                }
            });
            b.append(&eject);
        }
        let click = gtk::GestureClick::builder().button(0).build();
        let (weak, place, r) = (Rc::downgrade(self), p.clone(), row.downgrade());
        click.connect_pressed(move |g, _, x, y| {
            let (Some(me), Some(row)) = (weak.upgrade(), r.upgrade()) else { return };
            match g.current_button() {
                gdk::BUTTON_MIDDLE => me.open(&place, Where::Tab),
                gdk::BUTTON_SECONDARY => me.menu(&place, &row, x, y),
                _ => return,
            }
            g.set_state(gtk::EventSequenceState::Claimed);
        });
        row.add_controller(click);
        if let Some(f) = p.file.clone().filter(|f| f.has_uri_scheme("starred") || f.has_uri_scheme("trash") || !actions::is_virtual(f)) {
            row.add_controller(view::drop_target(move || Some(f.clone())));
        }
        if let Some(uri) = p.file.as_ref().filter(|_| p.bookmark).map(|f| f.uri().to_string()) {
            let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
            let u = uri.clone();
            drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&u.to_value())));
            row.add_controller(drag);
            let drop = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
            drop.connect_drop(move |_, v, _, _| {
                if let Ok(from) = v.get::<String>() {
                    let to = uri.clone();
                    // After the drop is over: this replaces the rows involved.
                    glib::idle_add_local_once(move || reorder(&from, &to));
                }
                true
            });
            row.add_controller(drop);
        }
        row
    }

    fn open(&self, p: &Place, place: Where) {
        let Some(win) = self.win.borrow().upgrade() else { return };
        if let Some(f) = &p.file {
            return win.open(f.clone(), place);
        }
        let Some(v) = p.volume.clone() else { return };
        let op = gtk::MountOperation::new(Some(&win.window));
        glib::spawn_future_local(async move {
            match v.mount_future(gio::MountMountFlags::NONE, Some(&op)).await {
                Ok(()) => {
                    if let Some(m) = v.get_mount() {
                        win.open(m.root(), place);
                    }
                }
                Err(e) if e.matches(gio::IOErrorEnum::FailedHandled) => {}
                Err(e) => dialogs::error(&format!("Unable to Access “{}”", v.name()), e.message()),
            }
        });
    }

    fn eject(&self, p: &Place) {
        let (Some(m), Some(win)) = (p.mount.clone(), self.win.borrow().upgrade()) else { return };
        // Step out first, or our own folder watch keeps the drive busy.
        let root = m.root();
        for t in Win::all_tabs() {
            let inside = { let l = t.location.borrow(); l.equal(&root) || l.has_prefix(&root) };
            if inside {
                t.go(gio::File::for_path(glib::home_dir()));
            }
        }
        let op = gtk::MountOperation::new(Some(&win.window));
        glib::spawn_future_local(async move {
            let r = if m.can_eject() {
                m.eject_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op)).await
            } else {
                m.unmount_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op)).await
            };
            match r {
                Ok(()) => win.toast(&format!("“{}” can be safely removed", m.name()), false),
                Err(e) if e.matches(gio::IOErrorEnum::FailedHandled) => {}
                Err(e) => dialogs::error(&format!("Unable to Eject “{}”", m.name()), e.message()),
            }
        });
    }

    fn menu(self: &Rc<Self>, p: &Place, row: &gtk::ListBoxRow, x: f64, y: f64) {
        let group = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        let mut section = gio::Menu::new();
        #[allow(clippy::type_complexity)]
        let add = |section: &gio::Menu, id: &str, label: &str, f: Box<dyn Fn(&Rc<Self>, &Place)>| {
            let a = gio::SimpleAction::new(id, None);
            let (me, p) = (self.clone(), p.clone());
            a.connect_activate(move |_, _| f(&me, &p));
            group.add_action(&a);
            section.append(Some(label), Some(&format!("place.{id}")));
        };
        add(&section, "open", "_Open", Box::new(|me, p| me.open(p, Where::Here)));
        add(&section, "tab", "Open in New _Tab", Box::new(|me, p| me.open(p, Where::Tab)));
        add(&section, "window", "Open in New _Window", Box::new(|me, p| me.open(p, Where::Window)));
        menu.append_section(None, &section);
        section = gio::Menu::new();
        if p.bookmark {
            add(&section, "rename", "Rena_me…", Box::new(|me, p| me.rename(p)));
            add(&section, "remove", "_Remove", Box::new(|_, p| p.file.iter().for_each(remove_bookmark)));
        }
        if p.file.as_ref().is_some_and(|f| f.has_uri_scheme("trash")) {
            add(&section, "empty", "Empty _Trash…", Box::new(|me, _| actions::empty_trash(&me.list)));
        }
        if p.mount.is_some() {
            add(&section, "eject", "_Eject", Box::new(|me, p| me.eject(p)));
        }
        menu.append_section(None, &section);
        section = gio::Menu::new();
        if p.file.as_ref().is_some_and(|f| !actions::is_virtual(f)) {
            add(&section, "properties", "_Properties", Box::new(|me, p| {
                if let (Some(w), Some(Ok(i))) = (me.win.borrow().upgrade(), p.file.as_ref().map(FileItem::query)) {
                    properties::show(&w.window, vec![i]);
                }
            }));
        }
        menu.append_section(None, &section);
        self.widget.insert_action_group("place", Some(&group));
        let at = row.compute_point(&self.widget, &gtk::graphene::Point::new(x as f32, y as f32));
        let at = at.unwrap_or_else(gtk::graphene::Point::zero);
        actions::popup_at(self.widget.upcast_ref(), &menu, at.x() as i32, at.y() as i32);
    }

    fn rename(&self, p: &Place) {
        let Some(file) = p.file.clone() else { return };
        let d = adw::AlertDialog::new(Some("Rename Bookmark"), None);
        let e = gtk::Entry::builder().text(&p.name).activates_default(true).build();
        d.set_extra_child(Some(&e));
        d.add_response("cancel", "_Cancel");
        d.add_response("ok", "_Rename");
        d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        d.set_default_response(Some("ok"));
        d.set_focus(Some(&e));
        d.connect_response(Some("ok"), move |_, _| rename_bookmark(&file, &e.text()));
        d.present(Some(&self.list));
    }
}

/// The closest folder that still exists, for tabs whose drive went away.
pub fn surviving(mut f: gio::File) -> gio::File {
    while !exists(&f) {
        match f.parent() {
            Some(p) => f = p,
            None => return gio::File::for_path(glib::home_dir()),
        }
    }
    f
}

#[cfg(test)]
mod tests {
    #[test]
    fn bookmark_lines() {
        let b = super::parse("file:///a\nfile:///b%20c My Name\n\n");
        assert_eq!(b, [("file:///a".into(), None), ("file:///b%20c".into(), Some("My Name".into()))]);
    }
}
