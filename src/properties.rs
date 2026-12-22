//! The Properties dialog.
use crate::{
    dialogs,
    file::{FileItem, format_time, mode_string, pretty},
    thumb::{self, FileImage},
    window::{Where, Win},
};
use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::Cell, process::Command, rc::Rc, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};

/// What the access choices mean, as rwx bits: folders, then files.
const DIR_ACCESS: &[(&str, u32)] = &[("None", 0), ("List files only", 4), ("Access files", 5), ("Create and delete files", 7)];
const FILE_ACCESS: &[(&str, u32)] = &[("None", 0), ("Read-only", 4), ("Read and write", 6)];

fn row(title: &str, value: &str) -> adw::ActionRow {
    let r = adw::ActionRow::builder().title(title).subtitle(glib::markup_escape_text(value)).subtitle_selectable(true).build();
    r.add_css_class("property");
    r
}

fn exact_time(t: i64) -> String {
    glib::DateTime::from_unix_local(t).and_then(|d| d.format("%c")).map_or(format_time(t), Into::into)
}

/// Counts everything inside some folders; stops when `stop` is set.
fn measure(files: Vec<gio::File>, stop: &AtomicBool, mut report: impl FnMut(u64, u64, u64)) {
    let (mut size, mut count, mut unreadable) = (0, 0, 0);
    let mut last = Instant::now();
    let mut stack: Vec<_> = files.into_iter().map(|f| (f, true)).collect();
    while let Some((f, top)) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
        let Ok(info) = f.query_info("standard::type,standard::size", flags, gio::Cancellable::NONE) else { continue };
        if !top {
            count += 1;
        }
        if info.file_type() == gio::FileType::Directory {
            match f.enumerate_children("standard::name", flags, gio::Cancellable::NONE) {
                Ok(list) => stack.extend(list.flatten().map(|i| (f.child(i.name()), false))),
                Err(_) => unreadable += 1,
            }
        } else {
            size += info.size().max(0) as u64;
        }
        if last.elapsed() > Duration::from_millis(150) {
            last = Instant::now();
            report(size, count, unreadable);
        }
    }
    report(size, count, unreadable);
}

pub fn show(w: &impl IsA<gtk::Widget>, items: Vec<FileItem>) {
    items.iter().take(50).for_each(FileItem::sniff);
    let one = (items.len() == 1).then(|| items[0].clone());
    let dialog = adw::PreferencesDialog::builder().title("Properties").search_enabled(false).content_width(460).build();
    let page = adw::PreferencesPage::new();

    // Icon, name, type and size
    let head = adw::PreferencesGroup::new();
    let top = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).halign(gtk::Align::Center).build();
    let image = FileImage::new(if one.is_some() { 128 } else { 96 });
    image.show(&items[0]);
    let icon_box = gtk::Overlay::builder().child(&image).halign(gtk::Align::Center).build();
    top.append(&icon_box);
    let centered = |t: &str| gtk::Label::builder().label(t).justify(gtk::Justification::Center).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).selectable(true).build();
    let name = centered(&match &one {
        Some(i) => i.name().to_string(),
        None => format!("{} items", items.len()),
    });
    name.add_css_class("title-2");
    top.append(&name);
    if let Some(i) = &one {
        let kind = if i.is_symlink() { format!("Link to {}", i.field("type")) } else { i.field("type") };
        let l = centered(&kind);
        l.set_tooltip_text(Some(&i.content_type()));
        top.append(&l);
    }
    let size = centered("");
    size.add_css_class("dim-label");
    top.append(&size);
    head.add(&top);
    page.add(&head);

    let total: i64 = items.iter().filter(|i| !i.is_dir()).map(|i| i.size()).sum();
    if items.iter().any(|i| i.is_dir()) {
        let files: Vec<_> = items.iter().map(|i| i.target()).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let s = stop.clone();
        std::thread::spawn(move || measure(files, &s, |a, b, c| drop(tx.send((a, b, c)))));
        let s = stop.clone();
        dialog.connect_closed(move |_| s.store(true, Ordering::Relaxed));
        glib::timeout_add_local(Duration::from_millis(100), move || {
            while let Ok((bytes, count, unreadable)) = rx.try_recv() {
                let items = if count == 1 { "1 item".into() } else { format!("{count} items") };
                let extra = if unreadable > 0 { "\n(some contents unreadable)" } else { "" };
                size.set_text(&format!("{items}, with size {}{extra}", glib::format_size(bytes)));
            }
            let ended = matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
            if ended || stop.load(Ordering::Relaxed) { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    } else {
        size.set_text(&glib::format_size_full(total as u64, glib::FormatSizeFlags::LONG_FORMAT));
    }

    if let Some(item) = &one {
        custom_icon(&icon_box, &image, item);
        if let Some(g) = disk_usage(item) {
            page.add(&g);
        }
        page.add(&locations(item, &dialog));
        if item.in_trash() {
            let g = adw::PreferencesGroup::new();
            g.add(&row("Original Folder", &item.field("original")));
            g.add(&row("Trashed On", &item.trashed().map_or(String::new(), |t| exact_time(t.to_unix()))));
            page.add(&g);
        }
        let times = adw::PreferencesGroup::new();
        for (title, attr) in [("Accessed", "time::access"), ("Modified", "time::modified"), ("Created", "time::created")] {
            let t = item.info().attribute_uint64(attr) as i64;
            if t != 0 {
                times.add(&row(title, &exact_time(t)));
            }
        }
        page.add(&times);
        if let Some((w, h)) = item.target().path().filter(|_| item.content_type().starts_with("image/")).and_then(thumb::image_size) {
            let g = adw::PreferencesGroup::builder().title("Image").build();
            g.add(&row("Dimensions", &format!("{w} × {h} pixels")));
            page.add(&g);
        }
    }
    let have_modes = items.iter().all(|i| i.info().has_attribute("unix::mode")) && !items.iter().any(|i| i.in_trash());
    if have_modes {
        page.add(&permissions(&dialog, &items));
    }
    dialog.add(&page);
    dialog.present(Some(w));
}

fn custom_icon(over: &gtk::Overlay, image: &FileImage, item: &FileItem) {
    if !item.can("write") || !item.target().is_native() {
        return;
    }
    let b = gtk::Button::builder().halign(gtk::Align::End).valign(gtk::Align::End).build();
    b.add_css_class("circular");
    let has = Rc::new(Cell::new(item.info().attribute_string("metadata::custom-icon").is_some()));
    let look = |b: &gtk::Button, has: bool| {
        b.set_icon_name(if has { "edit-clear-symbolic" } else { "document-edit-symbolic" });
        b.set_tooltip_text(Some(if has { "Remove Custom Icon" } else { "Set Custom Icon" }));
    };
    look(&b, has.get());
    let (image, item) = (image.clone(), item.clone());
    let set = Rc::new(move |b: &gtk::Button, icon: Option<gio::File>| {
        let file = item.target();
        let none = gio::Cancellable::NONE;
        let r = match &icon {
            Some(f) => file.set_attribute_string("metadata::custom-icon", &f.uri(), gio::FileQueryInfoFlags::NONE, none),
            None => unset_metadata(&file, "metadata::custom-icon"),
        };
        if let Err(e) = r {
            return dialogs::error("Could Not Change the Icon", e.message());
        }
        has.set(icon.is_some());
        look(b, icon.is_some());
        if let Ok(new) = FileItem::query(&file) {
            image.show(&new);
            // Metadata changes aren't reported by folder watches.
            for i in Win::all_tabs().iter().flat_map(|t| t.items().collect::<Vec<_>>()).filter(|i| i.file().equal(&file)) {
                i.update(new.info());
            }
        }
    });
    let had = b.clone();
    b.connect_clicked(move |b| {
        if had.tooltip_text().as_deref() == Some("Remove Custom Icon") {
            return set(b, None);
        }
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Images"));
        filter.add_mime_type("image/*");
        let d = gtk::FileDialog::builder().title("Select Custom Icon").default_filter(&filter).build();
        let (set, b) = (set.clone(), b.clone());
        glib::spawn_future_local(async move {
            let win = b.root().and_downcast::<gtk::Window>();
            if let Ok(f) = d.open_future(win.as_ref()).await {
                set(&b, Some(f));
            }
        });
    });
    over.add_overlay(&b);
}

/// The bindings can't express "no value", which is how metadata is removed.
fn unset_metadata(file: &gio::File, attr: &str) -> Result<(), glib::Error> {
    use glib::translate::{ToGlibPtr, from_glib_full};
    unsafe {
        let mut error = std::ptr::null_mut();
        gio::ffi::g_file_set_attribute(
            file.to_glib_none().0, attr.to_glib_none().0, gio::ffi::G_FILE_ATTRIBUTE_TYPE_INVALID, std::ptr::null_mut(),
            gio::ffi::G_FILE_QUERY_INFO_NONE, std::ptr::null_mut(), &mut error);
        if error.is_null() { Ok(()) } else { Err(from_glib_full(error)) }
    }
}

/// Shown for the root of a file system.
fn disk_usage(item: &FileItem) -> Option<adw::PreferencesGroup> {
    let file = item.target();
    let root = file.path().is_some_and(|p| p.as_os_str() == "/")
        || file.find_enclosing_mount(gio::Cancellable::NONE).is_ok_and(|m| m.root().equal(&file));
    if !root {
        return None;
    }
    let info = file.query_filesystem_info("filesystem::size,filesystem::free,filesystem::used,filesystem::type", gio::Cancellable::NONE).ok()?;
    let (size, free) = (info.attribute_uint64("filesystem::size"), info.attribute_uint64("filesystem::free"));
    if size == 0 {
        return None;
    }
    let used = if info.has_attribute("filesystem::used") { info.attribute_uint64("filesystem::used") } else { size - free };
    let g = adw::PreferencesGroup::new();
    let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    let level = gtk::LevelBar::builder().value(used as f64 / size as f64).build();
    ["low", "high", "full"].iter().for_each(|o| level.remove_offset_value(Some(o)));
    b.append(&level);
    let line = gtk::Box::builder().spacing(18).homogeneous(true).build();
    for (v, t, class) in [(size, "total", ""), (used, "used", "disk-space-used"), (free, "free", "disk-space-free")] {
        let cell = gtk::Box::builder().spacing(6).halign(gtk::Align::Center).build();
        if !class.is_empty() {
            let dot = gtk::Label::new(Some("●"));
            dot.add_css_class(class);
            cell.append(&dot);
        }
        cell.append(&gtk::Label::new(Some(&format!("{} {t}", glib::format_size(v)))));
        line.append(&cell);
    }
    b.append(&line);
    g.add(&adw::PreferencesRow::builder().child(&b).activatable(false).build());
    if let Some(t) = info.attribute_string("filesystem::type") {
        g.add(&row("File System", &t));
    }
    if glib::find_program_in_path("gnome-disks").is_some() {
        let r = adw::ActionRow::builder().title("Open in Disks").activatable(true).build();
        r.add_suffix(&gtk::Image::from_icon_name("external-link-symbolic"));
        r.connect_activated(|_| {
            if let Ok(mut c) = Command::new("gnome-disks").spawn() {
                std::thread::spawn(move || c.wait());
            }
        });
        g.add(&r);
    }
    Some(g)
}

fn locations(item: &FileItem, dialog: &adw::PreferencesDialog) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    let add = |title: &str, text: String, tip: &str, dir: gio::File, select: gio::File| {
        let r = row(title, &text);
        let b = gtk::Button::builder().icon_name("folder-open-symbolic").tooltip_text(tip).valign(gtk::Align::Center).build();
        b.add_css_class("flat");
        let d = dialog.clone();
        b.connect_clicked(move |b| {
            if let Some(w) = Win::of(b) {
                d.close();
                w.open(dir.clone(), Where::Here);
                w.tab().select_files(std::slice::from_ref(&select));
            }
        });
        r.add_suffix(&b);
        g.add(&r);
    };
    let file = item.target();
    if let (Some(t), Some(parent)) = (item.is_symlink().then(|| item.info().symlink_target()).flatten(), file.parent()) {
        let target = parent.resolve_relative_path(&t);
        if let Some(dir) = target.parent() {
            add("Link Target", t.display().to_string(), "Open the Target's Location", dir, target);
        }
    }
    if let Some(p) = file.parent().filter(|_| !item.in_trash()) {
        add("Parent Folder", pretty(&p), "Open Parent Folder", p, file);
    }
    g
}

fn describe_access(item: &FileItem) -> &'static str {
    match (item.can("read"), item.can("write")) {
        (true, true) => "Read and Write",
        (true, false) => "Read-Only",
        (false, true) => "Write-Only",
        (false, false) => "None",
    }
}

fn permissions(dialog: &adw::PreferencesDialog, items: &[FileItem]) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    let r = adw::ActionRow::builder().title("Permissions").activatable(true).build();
    r.add_suffix(&gtk::Label::builder().label(describe_access(&items[0])).css_classes(["dim-label"]).build());
    r.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    let (d, all) = (dialog.clone(), items.to_vec());
    r.connect_activated(move |_| permissions_page(&d, &all));
    g.add(&r);

    let programs: Vec<_> = items.iter().filter(|i| !i.is_dir() && gio::content_type_can_be_executable(&i.content_type())).cloned().collect();
    if programs.len() == items.len() {
        let s = adw::SwitchRow::builder().title("Executable as Program").active(programs.iter().all(|i| i.mode() & 0o100 != 0)).build();
        s.set_sensitive(programs.iter().all(owned));
        s.connect_active_notify(move |s| {
            for i in &programs {
                // Whoever may read it may run it.
                let m = i.mode();
                chmod(i, if s.is_active() { m | (m & 0o444) >> 2 } else { m & !0o111 });
            }
        });
        g.add(&s);
    }
    g
}

fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map_or(u32::MAX, |m| m.uid())
}

fn owned(i: &FileItem) -> bool {
    let me = uid();
    me == 0 || i.info().attribute_uint32("unix::uid") == me
}

fn chmod(item: &FileItem, mode: u32) {
    let r = item.target().set_attribute_uint32("unix::mode", mode & 0o7777, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE);
    match r {
        Ok(()) => {
            if let Ok(new) = FileItem::query(&item.target()) {
                item.update(new.info());
            }
        }
        Err(e) => dialogs::error("Could Not Change Permissions", e.message()),
    }
}

/// Replaces the rwx bits of one class, leaving a file's execute bit alone.
fn with_access(mode: u32, shift: u32, bits: u32, is_dir: bool) -> u32 {
    let mask = if is_dir { 7 } else { 6 };
    mode & !(mask << shift) | bits << shift
}

fn my_groups() -> Vec<(u32, String)> {
    let run = |a| Command::new("id").arg(a).output().map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(String::from).collect::<Vec<_>>());
    match (run("-G"), run("-Gn")) {
        (Ok(ids), Ok(names)) => ids.iter().filter_map(|i| i.parse().ok()).zip(names).collect(),
        _ => Vec::new(),
    }
}

fn permissions_page(dialog: &adw::PreferencesDialog, items: &[FileItem]) {
    let first = items[0].clone();
    let is_dir = first.is_dir();
    let table = if is_dir { DIR_ACCESS } else { FILE_ACCESS };
    // Mixed selections can only be shown one way; act on the kind of the first.
    let same: Vec<_> = items.iter().filter(|i| i.is_dir() == is_dir).cloned().collect();
    let page = adw::PreferencesPage::new();
    let allowed = same.iter().all(owned);
    if !allowed {
        page.add(&adw::PreferencesGroup::builder().description("Only the owner can edit these permissions").build());
    }
    let summary = gtk::Label::builder().label(mode_string(first.mode())).css_classes(["dim-label", "monospace"]).build();
    let access = |shift: u32| {
        let r = adw::ComboRow::builder().title("Access").sensitive(allowed).build();
        let mask = if is_dir { 7 } else { 6 };
        let now = first.mode() >> shift & mask;
        let mut labels: Vec<&str> = table.iter().map(|t| t.0).collect();
        let at = table.iter().position(|t| t.1 == now);
        if at.is_none() {
            labels.push("Custom");
        }
        r.set_model(Some(&gtk::StringList::new(&labels)));
        r.set_selected(at.unwrap_or(table.len()) as u32);
        let (same, summary) = (same.clone(), summary.clone());
        r.connect_selected_notify(move |r| {
            if let Some((_, bits)) = table.get(r.selected() as usize) {
                same.iter().for_each(|i| chmod(i, with_access(i.mode(), shift, *bits, is_dir)));
                summary.set_text(&mode_string(same[0].mode()));
            }
        });
        r
    };
    let owner = adw::PreferencesGroup::new();
    owner.add(&row("Owner", &first.field("owner")));
    owner.add(&access(6));
    let group = adw::PreferencesGroup::new();
    let gid = first.info().attribute_uint32("unix::gid");
    let mut groups = my_groups();
    if !groups.iter().any(|g| g.0 == gid) {
        groups.insert(0, (gid, first.field("group")));
    }
    let names: Vec<&str> = groups.iter().map(|g| g.1.as_str()).collect();
    let pick = adw::ComboRow::builder().title("Group").model(&gtk::StringList::new(&names)).sensitive(allowed).build();
    pick.set_selected(groups.iter().position(|g| g.0 == gid).unwrap_or(0) as u32);
    let targets = same.clone();
    pick.connect_selected_notify(move |r| {
        let Some((gid, _)) = groups.get(r.selected() as usize) else { return };
        for i in &targets {
            if let Err(e) = i.target().set_attribute_uint32("unix::gid", *gid, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) {
                return dialogs::error("Could Not Change the Group", e.message());
            }
        }
    });
    group.add(&pick);
    group.add(&access(3));
    let others = adw::PreferencesGroup::builder().title("Other Users").build();
    others.add(&access(0));
    let raw = adw::ActionRow::builder().title("Mode").build();
    raw.add_suffix(&summary);
    others.add(&raw);
    [&owner, &group, &others].iter().for_each(|g| page.add(*g));
    if let Some(ctx) = first.target().query_info("selinux::context", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE).ok().and_then(|i| i.attribute_string("selinux::context")) {
        let g = adw::PreferencesGroup::new();
        g.add(&row("Security Context", &ctx));
        page.add(&g);
    }
    if is_dir && allowed {
        let g = adw::PreferencesGroup::new();
        let r = adw::ActionRow::builder().title("Change Permissions for Enclosed Files…").activatable(true).build();
        r.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let dirs: Vec<_> = same.iter().map(|i| i.target()).collect();
        let d = dialog.clone();
        r.connect_activated(move |_| enclosed_page(&d, dirs.clone()));
        g.add(&r);
        page.add(&g);
    }
    push(dialog, "Set Custom Permissions", &page, None);
}

fn push(dialog: &adw::PreferencesDialog, title: &str, page: &adw::PreferencesPage, end: Option<&gtk::Button>) {
    let bar = adw::HeaderBar::new();
    if let Some(b) = end {
        bar.pack_end(b);
    }
    let view = adw::ToolbarView::builder().content(page).build();
    view.add_top_bar(&bar);
    dialog.push_subpage(&adw::NavigationPage::new(&view, title));
}

fn enclosed_page(dialog: &adw::PreferencesDialog, dirs: Vec<gio::File>) {
    let page = adw::PreferencesPage::new();
    let mut rows = Vec::new();
    for (who, shift) in [("Owner", 6), ("Group", 3), ("Others", 0)] {
        let g = adw::PreferencesGroup::builder().title(who).build();
        for (title, table, is_dir) in [("Files", FILE_ACCESS, false), ("Folders", DIR_ACCESS, true)] {
            let labels: Vec<&str> = std::iter::once("Unchanged").chain(table.iter().map(|t| t.0)).collect();
            let r = adw::ComboRow::builder().title(title).model(&gtk::StringList::new(&labels)).build();
            g.add(&r);
            rows.push((r, table, shift, is_dir));
        }
        page.add(&g);
    }
    let apply = gtk::Button::with_mnemonic("C_hange");
    apply.add_css_class("suggested-action");
    let d = dialog.clone();
    apply.connect_clicked(move |b| {
        let changes: Vec<(u32, u32, bool)> = rows.iter()
            .filter_map(|(r, table, shift, dir)| Some((*shift, table.get((r.selected() as usize).checked_sub(1)?)?.1, *dir))).collect();
        let dirs = dirs.clone();
        let (d, b) = (d.clone(), b.clone());
        b.set_sensitive(false);
        glib::spawn_future_local(async move {
            let failed = gio::spawn_blocking(move || dirs.iter().map(|d| chmod_tree(d, &changes)).sum::<u32>()).await.unwrap_or(0);
            d.pop_subpage();
            if failed > 0 {
                dialogs::error("Some Permissions Were Not Changed", &format!("{failed} items could not be changed."));
            }
        });
    });
    push(dialog, "Change Permissions for Enclosed Files", &page, Some(&apply));
}

/// Applies changes to everything inside `dir`; returns how many failed.
fn chmod_tree(dir: &gio::File, changes: &[(u32, u32, bool)]) -> u32 {
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    let Ok(list) = dir.enumerate_children("standard::name,standard::type,unix::mode", flags, gio::Cancellable::NONE) else { return 1 };
    let mut failed = 0;
    for info in list.flatten() {
        let (f, is_dir) = (dir.child(info.name()), info.file_type() == gio::FileType::Directory);
        // chmod on a link would change its target, which may be anywhere.
        if info.file_type() == gio::FileType::SymbolicLink {
            continue;
        }
        let old = info.attribute_uint32("unix::mode") & 0o7777;
        let new = changes.iter().filter(|c| c.2 == is_dir).fold(old, |m, (shift, bits, _)| with_access(m, *shift, *bits, is_dir));
        let set = || new == old || f.set_attribute_uint32("unix::mode", new, flags, gio::Cancellable::NONE).is_ok();
        // Go in while we still can, whichever way access is changing.
        let first = is_dir && new & 0o500 == 0o500;
        if first && !set() {
            failed += 1;
        }
        if is_dir {
            failed += chmod_tree(&f, changes);
        }
        if !first && !set() {
            failed += 1;
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_bits() {
        assert_eq!(with_access(0o755, 0, 0, true), 0o750);
        assert_eq!(with_access(0o755, 3, 6, false), 0o775, "keeps execute on files");
        assert_eq!(with_access(0o644, 6, 4, false), 0o444);
    }

    #[test]
    fn chmod_tree_skips_links() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("penguin-chmod-{}", std::process::id()));
        std::fs::create_dir_all(d.join("in/sub")).unwrap();
        std::fs::write(d.join("outside"), "").unwrap();
        std::fs::write(d.join("in/sub/f"), "").unwrap();
        std::os::unix::fs::symlink(d.join("outside"), d.join("in/link")).unwrap();
        let mode = |p: &str| std::fs::metadata(d.join(p)).unwrap().permissions().mode() & 0o777;
        let before = mode("outside");
        assert_eq!(chmod_tree(&gio::File::for_path(d.join("in")), &[(3, 0, false), (0, 0, false)]), 0);
        assert_eq!(mode("in/sub/f") & 0o066, 0);
        assert_eq!(mode("outside"), before);
        std::fs::remove_dir_all(d).unwrap();
    }
}
