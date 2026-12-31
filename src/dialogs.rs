//! Dialogs that ask one thing and report back.
use crate::{
    APP_ID, actions, archive, config,
    file::{FileItem, exists, format_time, name_error, split_ext},
    ops::{self, Conflict, Kind, Op, Problem},
    thumb::FileImage,
    view::{CAPTIONS, COLUMNS, Tab},
};
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use std::{cell::{Cell, RefCell}, collections::HashSet, rc::Rc, sync::mpsc::Sender};

const CANCEL: &str = "cancel";

fn alert(title: &str, body: &str, responses: &[(&str, &str, adw::ResponseAppearance)]) -> adw::AlertDialog {
    let d = adw::AlertDialog::new(Some(title), Some(body));
    for (id, label, look) in responses {
        d.add_response(id, label);
        d.set_response_appearance(id, *look);
    }
    d.set_close_response(CANCEL);
    d
}

const PLAIN: adw::ResponseAppearance = adw::ResponseAppearance::Default;
const GO: adw::ResponseAppearance = adw::ResponseAppearance::Suggested;
const DANGER: adw::ResponseAppearance = adw::ResponseAppearance::Destructive;

pub fn confirm(w: &impl IsA<gtk::Widget>, title: &str, body: &str, accept: &str, danger: bool, f: impl FnOnce() + 'static) {
    let d = alert(title, body, &[(CANCEL, "_Cancel", PLAIN), ("ok", accept, if danger { DANGER } else { GO })]);
    d.set_default_response(Some(if danger { CANCEL } else { "ok" }));
    let f = RefCell::new(Some(f));
    d.connect_response(Some("ok"), move |_, _| {
        if let Some(f) = f.take() {
            f();
        }
    });
    d.present(Some(w));
}

pub fn error(title: &str, body: &str) {
    let d = alert(title, body, &[(CANCEL, "_Close", PLAIN)]);
    d.present(ops::parent().as_ref());
}

pub fn problem(w: &gtk::Window, title: &str, body: &str, tx: Sender<Problem>) {
    let d = alert(title, body, &[
        (CANCEL, "_Cancel", PLAIN), ("skip", "_Skip", PLAIN), ("skip-all", "S_kip All", PLAIN), ("retry", "_Retry", GO),
    ]);
    d.connect_response(None, move |_, r| {
        let _ = tx.send(match r {
            "skip" => Problem::Skip,
            "skip-all" => Problem::SkipAll,
            "retry" => Problem::Retry,
            _ => Problem::Cancel,
        });
    });
    d.present(Some(w));
}

pub fn delete_instead(w: &gtk::Window, count: usize, reason: &str, tx: Sender<bool>) {
    let what = if count == 1 { "This item".into() } else { format!("{count} items") };
    let d = alert("Delete Permanently?", &format!("{what} can't be moved to the trash. {reason}"), &[
        (CANCEL, "_Cancel", PLAIN), ("delete", "_Delete", DANGER),
    ]);
    d.connect_response(None, move |_, r| drop(tx.send(r == "delete")));
    d.present(Some(w));
}

pub fn conflict(w: &gtk::Window, src: gio::File, dst: gio::File, merge: bool, tx: Sender<(Conflict, bool)>) {
    let name = dst.basename().unwrap_or_default().to_string_lossy().into_owned();
    let folder = dst.parent().and_then(|p| p.basename()).unwrap_or_default().to_string_lossy().into_owned();
    let (title, body, replace) = if merge {
        (format!("Merge Folder “{name}”?"), format!("A folder with this name already exists in “{folder}”. Merging asks before replacing files."), "_Merge")
    } else {
        (format!("Replace “{name}”?"), format!("An item with this name already exists in “{folder}”. Replacing it overwrites its content."), "_Replace")
    };
    let d = alert(&title, &body, &[
        (CANCEL, "_Cancel", PLAIN), ("skip", "_Skip", PLAIN), ("rename", "Re_name", GO), ("replace", replace, if merge { GO } else { DANGER }),
    ]);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    let mut is_dir = false;
    for (label, f) in [("Existing", &dst), ("New", &src)] {
        let Ok(item) = FileItem::query(f) else { continue };
        is_dir |= item.is_dir();
        let row = adw::ActionRow::builder().title(label).build();
        let size = if item.is_dir() { String::new() } else { format!("{}, ", item.field("size")) };
        row.set_subtitle(&format!("{size}modified {}", format_time(item.modified())));
        let image = FileImage::new(32);
        image.show(&item);
        row.add_prefix(&image);
        list.append(&row);
    }
    let entry = adw::EntryRow::builder().title("New name").build();
    entry.set_text(&(1..).map(|n| {
        let (a, b) = if is_dir { (name.as_str(), "") } else { split_ext(&name) };
        format!("{a} ({}){b}", n + 1)
    }).find(|n| dst.parent().is_none_or(|p| !exists(&p.child(n)))).unwrap());
    list.append(&entry);
    let all = gtk::CheckButton::with_mnemonic("_Apply this action to all files and folders");
    let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
    extra.append(&list);
    extra.append(&all);
    d.set_extra_child(Some(&extra));
    // A rename needs a free name, and can't cover several files.
    let check = {
        let (d, e, a, dir) = (d.clone(), entry.clone(), all.clone(), dst.parent());
        Rc::new(move || d.set_response_enabled("rename", !a.is_active() && name_error(&e.text(), dir.as_ref(), None).is_none()))
    };
    let c = check.clone();
    entry.connect_changed(move |_| c());
    let c = check.clone();
    all.connect_toggled(move |_| c());
    d.connect_response(None, move |_, r| {
        let answer = match r {
            "skip" => Conflict::Skip,
            "replace" => Conflict::Replace,
            "rename" => Conflict::Rename(entry.text().into()),
            _ => Conflict::Cancel,
        };
        let _ = tx.send((answer, all.is_active()));
    });
    d.present(Some(w));
}

pub fn passphrase(w: &gtk::Window, name: &str, tx: Sender<Option<String>>) {
    let d = alert(&format!("“{name}” Is Password-Protected"), "Enter the password to extract it.", &[(CANCEL, "_Cancel", PLAIN), ("ok", "_Extract", GO)]);
    let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
    d.set_extra_child(Some(&entry));
    d.set_default_response(Some("ok"));
    d.set_focus(Some(&entry));
    d.connect_response(None, move |_, r| drop(tx.send((r == "ok").then(|| entry.text().into()))));
    d.present(Some(w));
}

/// A dialog with Cancel and one action in its header, like Nautilus's small forms.
fn form(title: &str, accept: &str, child: &impl IsA<gtk::Widget>) -> (adw::Dialog, gtk::Button) {
    let bar = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    let cancel = gtk::Button::with_mnemonic("_Cancel");
    let ok = gtk::Button::with_mnemonic(accept);
    ok.add_css_class("suggested-action");
    bar.pack_start(&cancel);
    bar.pack_end(&ok);
    let view = adw::ToolbarView::builder().content(child).build();
    view.add_top_bar(&bar);
    let d = adw::Dialog::builder().title(title).content_width(420).child(&view).default_widget(&ok).build();
    let dd = d.clone();
    cancel.connect_clicked(move |_| drop(dd.close()));
    (d, ok)
}

fn page(groups: &[&adw::PreferencesGroup]) -> adw::PreferencesPage {
    let p = adw::PreferencesPage::new();
    groups.iter().for_each(|g| p.add(*g));
    p
}

/// Keeps `ok` in step with whether the row holds a usable file name.
fn validate(row: &adw::EntryRow, group: &adw::PreferencesGroup, ok: &gtk::Button, dir: gio::File, suffix: impl Fn() -> String + 'static) -> Rc<dyn Fn()> {
    let (r, g, b) = (row.clone(), group.clone(), ok.clone());
    let check: Rc<dyn Fn()> = Rc::new(move || {
        let text = r.text();
        let full = if text.is_empty() { String::new() } else { format!("{text}{}", suffix()) };
        let e = name_error(&full, Some(&dir), None);
        b.set_sensitive(e.is_none());
        let hidden = e.is_none() && text.starts_with('.');
        g.set_description(e.filter(|s| !s.is_empty()).or(hidden.then_some("Names starting with “.” are hidden.")));
        if e.is_some_and(|e| !e.is_empty()) { r.add_css_class("error") } else { r.remove_css_class("error") }
    });
    let c = check.clone();
    row.connect_changed(move |_| c());
    check();
    check
}

pub fn new_folder(w: &impl IsA<gtk::Widget>, dir: gio::File, f: impl FnOnce(&str) + 'static) {
    let row = adw::EntryRow::builder().title("Folder Name").activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    let (d, ok) = form("New Folder", "C_reate", &page(&[&group]));
    validate(&row, &group, &ok, dir, String::new);
    let (f, dd, r) = (RefCell::new(Some(f)), d.clone(), row.clone());
    ok.connect_clicked(move |_| {
        if let Some(f) = f.take() {
            f(&r.text());
        }
        dd.close();
    });
    d.set_focus(Some(&row));
    d.present(Some(w));
}

pub fn select_matching(w: &impl IsA<gtk::Widget>, f: impl Fn(&str) + 'static) {
    let row = adw::EntryRow::builder().title("Pattern").activates_default(true).build();
    let group = adw::PreferencesGroup::builder().description("Examples: *.png, file??.txt, pict*.*").build();
    group.add(&row);
    let (d, ok) = form("Select Items Matching", "_Select", &page(&[&group]));
    let (dd, r) = (d.clone(), row.clone());
    ok.connect_clicked(move |_| {
        f(&r.text());
        dd.close();
    });
    d.set_focus(Some(&row));
    d.present(Some(w));
}

pub fn rename(tab: &Rc<Tab>, item: &FileItem) {
    let file = item.target();
    let Some(dir) = file.parent() else { return };
    let old = item.edit_name();
    let entry = gtk::Entry::builder().text(&old).activates_default(true).width_chars(28).build();
    let ok = gtk::Button::with_mnemonic("_Rename");
    ok.add_css_class("suggested-action");
    let title = gtk::Label::new(Some(if item.is_dir() { "Rename Folder" } else { "Rename File" }));
    title.add_css_class("title-4");
    let warn = gtk::Label::builder().visible(false).wrap(true).xalign(0.0).max_width_chars(34).build();
    warn.add_css_class("caption");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.append(&entry);
    row.append(&ok);
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(6).margin_bottom(6).margin_start(6).margin_end(6).build();
    content.append(&title);
    content.append(&row);
    content.append(&warn);
    let pop = gtk::Popover::builder().child(&content).default_widget(&ok).build();
    pop.set_parent(&tab.widget);
    if let Some(r) = tab.cell(item).and_then(|c| c.compute_bounds(&tab.widget)) {
        pop.set_pointing_to(Some(&gdk::Rectangle::new(r.x() as i32, r.y() as i32, r.width() as i32, r.height() as i32)));
    }
    let (o, b, current) = (ok.clone(), warn.clone(), old.clone());
    let folder = dir.clone();
    entry.connect_changed(move |e| {
        let error = name_error(&e.text(), Some(&folder), Some(&current));
        o.set_sensitive(error.is_none());
        b.set_visible(error.is_some_and(|e| !e.is_empty()));
        b.set_text(error.unwrap_or_default());
    });
    let (p, e, t) = (pop.clone(), entry.clone(), tab.clone());
    ok.connect_clicked(move |_| {
        p.popdown();
        let new = e.text();
        if new != old {
            let tab = t.clone();
            ops::run(Op::pairs(Kind::Move, [(file.clone(), dir.child(new.as_str()))]), move |f| {
                tab.select_files(&f);
                actions::refresh_virtual();
            });
        }
    });
    let t = tab.clone();
    pop.connect_closed(move |p| {
        let (p, t) = (p.clone(), t.clone());
        glib::idle_add_local_once(move || {
            p.unparent();
            t.focus_view();
        });
    });
    pop.popup();
    entry.grab_focus();
    // Select the name but not the extension.
    let stem = if item.is_dir() { -1 } else { split_ext(&item.edit_name()).0.chars().count() as i32 };
    entry.select_region(0, stem);
}

// ---------------------------------------------------------------- batch rename

const NAME_TAG: &str = "[Original file name]";
const DATE_TAG: &str = "[Modified date]";
const NUMBER_TAGS: &[(&str, &str, usize)] =
    &[("1, 2, 3, 4", "[1, 2, 3]", 1), ("01, 02, 03, 04", "[01, 02, 03]", 2), ("001, 002, 003, 004", "[001, 002, 003]", 3)];

struct Source {
    name: String,
    is_dir: bool,
    modified: i64,
}

fn from_template(template: &str, sources: &[Source]) -> Vec<String> {
    sources.iter().enumerate().map(|(n, s)| {
        let (stem, ext) = if s.is_dir { (s.name.as_str(), "") } else { split_ext(&s.name) };
        // One left-to-right pass, so tags inside a file's own name stay as they are.
        let (mut out, mut rest) = (String::new(), template);
        'next: while let Some(c) = rest.chars().next() {
            for (_, tag, width) in NUMBER_TAGS {
                if let Some(r) = rest.strip_prefix(tag) {
                    out += &format!("{:0width$}", n + 1);
                    rest = r;
                    continue 'next;
                }
            }
            if let Some(r) = rest.strip_prefix(NAME_TAG) {
                out += stem;
                rest = r;
            } else if let Some(r) = rest.strip_prefix(DATE_TAG) {
                let date = glib::DateTime::from_unix_local(s.modified).and_then(|d| d.format("%Y-%m-%d"));
                out += &date.unwrap_or_default();
                rest = r;
            } else {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        out + ext
    }).collect()
}

/// Indices of new names that are invalid, repeated, or already taken by another file.
fn clashes(old: &[Source], new: &[String], taken: impl Fn(&str) -> bool) -> HashSet<usize> {
    let sources: HashSet<&str> = old.iter().map(|s| s.name.as_str()).collect();
    (0..new.len()).filter(|&i| {
        let n = new[i].as_str();
        name_error(n, None, None).is_some()
            || new.iter().filter(|o| *o == n).count() > 1
            || (n != old[i].name && !sources.contains(n) && taken(n))
    }).collect()
}

pub fn batch_rename(tab: &Rc<Tab>, items: Vec<FileItem>) {
    let Some(win) = tab.win() else { return };
    let items = Rc::new(RefCell::new(items));

    let template = gtk::Entry::builder().text(NAME_TAG).hexpand(true).build();
    let tags = gio::Menu::new();
    let numbers = gio::Menu::new();
    let tag = |m: &gio::Menu, label: &str, t: &str| {
        let i = gio::MenuItem::new(Some(label), None);
        i.set_action_and_target_value(Some("batch.add"), Some(&t.to_variant()));
        m.append_item(&i);
    };
    NUMBER_TAGS.iter().for_each(|(l, t, _)| tag(&numbers, l, t));
    tags.append_section(Some("Automatic Numbers"), &numbers);
    let meta = gio::Menu::new();
    tag(&meta, "Modified Date", DATE_TAG);
    tag(&meta, "Original File Name", NAME_TAG);
    tags.append_section(Some("Metadata"), &meta);
    let add = gtk::MenuButton::builder().menu_model(&tags).child(&adw::ButtonContent::builder().icon_name("list-add-symbolic").label("Add").build()).build();
    let order = gtk::DropDown::from_strings(&["Original Name (Ascending)", "Original Name (Descending)", "First Modified", "Last Modified"]);
    order.set_tooltip_text(Some("Automatic Numbering Order"));
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.append(&template);
    line.append(&add);
    let format_page = gtk::Box::new(gtk::Orientation::Vertical, 6);
    format_page.append(&line);
    format_page.append(&order);

    let find = gtk::Entry::builder().placeholder_text("Existing Text").hexpand(true).build();
    let with = gtk::Entry::builder().placeholder_text("Replace With").hexpand(true).build();
    let replace_page = gtk::Box::new(gtk::Orientation::Vertical, 6);
    replace_page.append(&find);
    replace_page.append(&with);

    let stack = gtk::Stack::new();
    stack.add_named(&format_page, Some("format"));
    stack.add_named(&replace_page, Some("replace"));
    let by_template = gtk::CheckButton::with_mnemonic("Rename _using a template");
    let by_text = gtk::CheckButton::with_mnemonic("Find and replace _text");
    by_text.set_group(Some(&by_template));
    by_template.set_active(true);
    let modes = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    modes.append(&by_template);
    modes.append(&by_text);

    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).min_content_height(220).build();
    scroll.add_css_class("card");
    let warning = gtk::Label::builder().xalign(0.0).build();
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(6).margin_bottom(18).margin_start(18).margin_end(18).build();
    [modes.upcast_ref::<gtk::Widget>(), stack.upcast_ref(), scroll.upcast_ref(), warning.upcast_ref()].iter().for_each(|w| content.append(*w));
    let (d, ok) = form(&format!("Rename {} Files", items.borrow().len()), "_Rename", &content);
    d.set_content_width(560);
    d.set_content_height(520);

    let group = gio::SimpleActionGroup::new();
    let a = gio::SimpleAction::new("add", Some(glib::VariantTy::STRING));
    let t = template.clone();
    a.connect_activate(move |_, v| {
        let mut at = t.position();
        t.insert_text(v.and_then(|v| v.str()).unwrap_or(""), &mut at);
        t.grab_focus_without_selecting();
        t.set_position(at);
    });
    group.add_action(&a);
    d.insert_action_group("batch", Some(&group));

    let names: Rc<RefCell<Vec<String>>> = Rc::default();
    let refresh = {
        let (items, names, stack, template, find, with, list, warning, ok) =
            (items.clone(), names.clone(), stack.clone(), template.clone(), find.clone(), with.clone(), list.clone(), warning.clone(), ok.clone());
        Rc::new(move || {
            let items = items.borrow();
            let sources: Vec<_> = items.iter().map(|i| Source { name: i.edit_name(), is_dir: i.is_dir(), modified: i.modified() }).collect();
            let new = if stack.visible_child_name().as_deref() == Some("format") {
                from_template(&template.text(), &sources)
            } else {
                let (f, w) = (find.text(), with.text());
                sources.iter().map(|s| if f.is_empty() { s.name.clone() } else { s.name.replace(f.as_str(), &w) }).collect()
            };
            let dirs: Vec<_> = items.iter().map(|i| i.target().parent()).collect();
            let bad = clashes(&sources, &new, |n| dirs.first().and_then(|d| d.as_ref()).is_some_and(|d| exists(&d.child(n))));
            list.remove_all();
            for (i, s) in sources.iter().enumerate() {
                let label = |t: &str| gtk::Label::builder().label(t).xalign(0.0).hexpand(true).ellipsize(pango::EllipsizeMode::Middle).width_chars(10).build();
                let row = gtk::Box::builder().spacing(6).margin_top(6).margin_bottom(6).margin_start(6).margin_end(6).homogeneous(false).build();
                row.append(&label(&s.name));
                row.append(&gtk::Image::from_icon_name("go-next-symbolic"));
                row.append(&label(&new[i]));
                let r = gtk::ListBoxRow::builder().child(&row).activatable(false).build();
                if bad.contains(&i) {
                    r.add_css_class("conflict-row");
                }
                list.append(&r);
            }
            warning.set_text(&if bad.is_empty() { String::new() } else { format!("{} names are not allowed or already in use", bad.len()) });
            ok.set_sensitive(bad.is_empty() && sources.iter().zip(&new).any(|(a, b)| a.name != *b));
            names.replace(new);
        })
    };
    for e in [&template, &find, &with] {
        e.set_activates_default(true);
        let r = refresh.clone();
        e.connect_changed(move |_| r());
    }
    let (s, r) = (stack.clone(), refresh.clone());
    by_template.connect_toggled(move |b| {
        s.set_visible_child_name(if b.is_active() { "format" } else { "replace" });
        r();
    });
    let (i, r) = (items.clone(), refresh.clone());
    let sort = Rc::new(move |by: u32| {
        i.borrow_mut().sort_by(|a, b| match by {
            0 => a.compare_names(b),
            1 => b.compare_names(a),
            2 => a.modified().cmp(&b.modified()),
            _ => b.modified().cmp(&a.modified()),
        });
        r();
    });
    let s = sort.clone();
    order.connect_selected_notify(move |o| s(o.selected()));
    sort(0);
    let (dd, t) = (d.clone(), tab.clone());
    ok.connect_clicked(move |_| {
        let pairs: Vec<_> = items.borrow().iter().zip(names.borrow().iter())
            .filter(|(i, n)| i.edit_name() != **n)
            .filter_map(|(i, n)| Some((i.target(), i.target().parent()?.child(n)))).collect();
        let tab = t.clone();
        ops::run(Op::pairs(Kind::Rename, pairs), move |f| tab.select_files(&f));
        dd.close();
    });
    d.set_focus(Some(&template));
    d.present(Some(&win.window));
}

// ---------------------------------------------------------------- compress, open with

pub fn compress(tab: &Rc<Tab>, items: Vec<FileItem>) {
    let (Some(win), Some(first)) = (tab.win(), items.first()) else { return };
    let here = tab.location.borrow().clone();
    // From a search or Recent, put the archive next to the first file.
    let Some(dir) = (if actions::is_virtual(&here) || tab.query.borrow().is_some() { first.target().parent() } else { Some(here) }) else { return };
    let name = first.edit_name();
    let stem = if items.len() > 1 { "Archive" } else if first.is_dir() { &name } else { split_ext(&name).0 };
    let row = adw::EntryRow::builder().title("Archive Name").text(stem).activates_default(true).build();
    let labels: Vec<&str> = archive::FORMATS.iter().map(|f| f.0).collect();
    let kind = adw::ComboRow::builder().title("Compression Method").model(&gtk::StringList::new(&labels)).build();
    let main = adw::PreferencesGroup::new();
    main.add(&row);
    main.add(&kind);
    let pass = adw::PasswordEntryRow::builder().title("Password (Optional)").activates_default(true).build();
    let again = adw::PasswordEntryRow::builder().title("Confirm Password").activates_default(true).build();
    let secret = adw::PreferencesGroup::builder().title("Encryption").build();
    secret.add(&pass);
    secret.add(&again);
    let (d, ok) = form("Compress Files and Folders", "C_ompress", &page(&[&main, &secret]));
    let k = kind.clone();
    let check = validate(&row, &main, &ok, dir.clone(), move || archive::FORMATS[k.selected() as usize].1.into());
    let update = {
        let (ok, pass, again, kind, secret) = (ok.clone(), pass.clone(), again.clone(), kind.clone(), secret.clone());
        Rc::new(move || {
            check();
            let can = archive::FORMATS[kind.selected() as usize].4;
            secret.set_visible(can);
            let mismatch = can && pass.text() != again.text();
            if mismatch {
                ok.set_sensitive(false);
            }
            if mismatch && !again.text().is_empty() { again.add_css_class("error") } else { again.remove_css_class("error") }
        })
    };
    let u = update.clone();
    kind.connect_selected_notify(move |_| u());
    for e in [row.upcast_ref::<gtk::Editable>(), pass.upcast_ref(), again.upcast_ref()] {
        let u = update.clone();
        e.connect_changed(move |_| u());
    }
    d.set_focus(Some(&row));
    let (dd, t) = (d.clone(), tab.clone());
    ok.connect_clicked(move |_| {
        let n = kind.selected() as usize;
        let (.., ext, _, _, can) = archive::FORMATS[n];
        let files: Vec<_> = items.iter().map(|i| i.target()).collect();
        let tab = t.clone();
        let secret = if can { pass.text().to_string() } else { String::new() };
        archive::compress(&files, dir.child(format!("{}{ext}", row.text())), n, &secret, move |f| tab.select_files(&[f]));
        dd.close();
    });
    d.present(Some(&win.window));
}

pub fn open_with(w: &impl IsA<gtk::Widget>, items: Vec<FileItem>) {
    items[0].sniff();
    let mime = items[0].content_type();
    let mut apps = gio::AppInfo::recommended_for_type(&mime);
    apps.retain(|a| a.id().is_none_or(|i| !i.contains(APP_ID)) || items[0].is_dir());
    let recommended = apps.len();
    let mut others: Vec<_> = gio::AppInfo::all().into_iter()
        .filter(|a| a.should_show() && (a.supports_files() || a.supports_uris()) && !apps.iter().any(|b| b.equal(a))).collect();
    others.sort_by_key(|a| a.name().to_lowercase());
    apps.extend(others);

    let search = gtk::SearchEntry::builder().placeholder_text("Search Apps").margin_start(12).margin_end(12).margin_bottom(6).build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Browse).valign(gtk::Align::Start).build();
    list.add_css_class("boxed-list");
    for (n, a) in apps.iter().enumerate() {
        let row = adw::ActionRow::builder().title(glib::markup_escape_text(&a.name())).activatable(true).build();
        if n < recommended {
            row.set_subtitle(if n == 0 { "Default" } else { "Recommended" });
        }
        let icon = a.icon().map_or_else(|| gtk::Image::from_icon_name("application-x-executable"), |i| gtk::Image::from_gicon(&i));
        icon.set_pixel_size(32);
        row.add_prefix(&icon);
        list.append(&row);
    }
    if apps.is_empty() {
        list.append(&adw::ActionRow::builder().title("No Apps Available").build());
    }
    list.select_row(list.row_at_index(0).as_ref());
    let scroll = gtk::ScrolledWindow::builder().vexpand(true).hscrollbar_policy(gtk::PolicyType::Never)
        .child(&adw::Clamp::builder().child(&list).margin_top(6).margin_bottom(12).margin_start(12).margin_end(12).build()).build();
    let always = adw::SwitchRow::builder().title("Always use for this file type").subtitle(gio::content_type_get_description(&mime)).build();
    let bottom = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).margin_start(12).margin_end(12).margin_bottom(12).margin_top(6).build();
    bottom.add_css_class("boxed-list");
    bottom.append(&always);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&search);
    content.append(&scroll);
    content.append(&bottom);
    let (d, ok) = form("Open With…", "_Open", &content);
    d.set_content_height(560);

    let names: Vec<String> = apps.iter().map(|a| a.name().to_lowercase()).collect();
    let s = search.clone();
    list.set_filter_func(move |r| names.get(r.index() as usize).is_none_or(|n| n.contains(&s.text().to_lowercase())));
    let l = list.clone();
    search.connect_search_changed(move |_| {
        l.invalidate_filter();
        let first = (0..).map_while(|i| l.row_at_index(i)).find(|r| r.is_child_visible());
        l.select_row(first.as_ref());
    });
    let (l, dd) = (list.clone(), d.clone());
    ok.set_sensitive(!apps.is_empty());
    ok.connect_clicked(move |b| {
        let Some(app) = l.selected_row().and_then(|r| apps.get(r.index() as usize).cloned()) else { return };
        if always.is_active()
            && let Err(e) = app.set_as_default_for_type(&mime)
        {
            error("Could Not Change the Default App", e.message());
        }
        let _ = app.set_as_last_used_for_type(&mime);
        actions::launch(b, &app, &items.iter().map(|i| i.target()).collect::<Vec<_>>());
        dd.close();
    });
    let o = ok.clone();
    list.connect_row_activated(move |_, _| o.emit_clicked());
    d.set_focus(Some(&search));
    d.present(Some(w));
}

/// Picks one content type; used by the search filters.
pub fn choose_type(w: &impl IsA<gtk::Widget>, f: impl Fn(String) + 'static) {
    let mut types: Vec<(String, String)> = gio::content_types_get_registered().into_iter()
        .map(|t| (gio::content_type_get_description(&t).to_string(), t.to_string())).collect();
    types.sort_by_key(|t| t.0.to_lowercase());
    let model = gtk::StringList::new(&types.iter().map(|t| t.0.as_str()).collect::<Vec<_>>());
    let expr = gtk::PropertyExpression::new(gtk::StringObject::static_type(), None::<gtk::Expression>, "string");
    let filter = gtk::StringFilter::builder().expression(&expr).ignore_case(true).match_mode(gtk::StringFilterMatchMode::Substring).build();
    let selection = gtk::SingleSelection::new(Some(gtk::FilterListModel::new(Some(model), Some(filter.clone()))));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, li| {
        let l = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
        li.downcast_ref::<gtk::ListItem>().unwrap().set_child(Some(&l));
    });
    factory.connect_bind(|_, li| {
        let li = li.downcast_ref::<gtk::ListItem>().unwrap();
        if let (Some(l), Some(s)) = (li.child().and_downcast::<gtk::Label>(), li.item().and_downcast::<gtk::StringObject>()) {
            l.set_text(&s.string());
        }
    });
    let view = gtk::ListView::new(Some(selection.clone()), Some(factory));
    view.add_css_class("navigation-sidebar");
    let search = gtk::SearchEntry::builder().margin_start(12).margin_end(12).margin_bottom(6).build();
    search.connect_search_changed(move |s| filter.set_search(Some(&s.text())));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&search);
    content.append(&gtk::ScrolledWindow::builder().child(&view).vexpand(true).build());
    let (d, ok) = form("File Types", "_Select", &content);
    d.set_content_height(480);
    let dd = d.clone();
    ok.connect_clicked(move |_| {
        if let Some(s) = selection.selected_item().and_downcast::<gtk::StringObject>()
            && let Some(t) = types.iter().find(|t| t.0 == s.string())
        {
            f(t.1.clone());
        }
        dd.close();
    });
    let o = ok.clone();
    view.connect_activate(move |_, _| o.emit_clicked());
    d.set_focus(Some(&search));
    d.present(Some(w));
}

/// Picks a first and last day; reports them as a half-open Unix time range.
pub fn choose_dates(w: &impl IsA<gtk::Widget>, f: impl Fn(i64, i64) + 'static) {
    let (from, to) = (gtk::Calendar::new(), gtk::Calendar::new());
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_start(18).margin_end(18).margin_bottom(18).build();
    for (t, c) in [("From", &from), ("To", &to)] {
        let l = gtk::Label::builder().label(t).xalign(0.0).build();
        l.add_css_class("heading");
        content.append(&l);
        content.append(c);
    }
    let (d, ok) = form("Date Range", "_Select", &content);
    let dd = d.clone();
    ok.connect_clicked(move |_| {
        let day = |c: &gtk::Calendar| {
            let d = c.date();
            glib::DateTime::from_local(d.year(), d.month(), d.day_of_month(), 0, 0, 0.0)
        };
        if let (Ok(a), Ok(b)) = (day(&from), day(&to)) {
            let (a, b) = if a <= b { (a, b) } else { (b, a) };
            f(a.to_unix(), b.add_days(1).map_or(b.to_unix(), |d| d.to_unix()));
        }
        dd.close();
    });
    d.present(Some(w));
}

// ---------------------------------------------------------------- preferences

fn switch(key: &'static str, title: &str, subtitle: &str) -> adw::SwitchRow {
    let r = adw::SwitchRow::builder().title(title).subtitle(subtitle).use_underline(true).active(config::flag(key)).build();
    r.connect_active_notify(move |r| config::set(key, r.is_active()));
    r
}

fn combo(key: &'static str, title: &str, options: &'static [(&'static str, &'static str)]) -> adw::ComboRow {
    let labels: Vec<&str> = options.iter().map(|o| o.1).collect();
    let r = adw::ComboRow::builder().title(title).use_underline(true).model(&gtk::StringList::new(&labels)).build();
    let now = config::get(key);
    r.set_selected(options.iter().position(|o| o.0 == now).unwrap_or(0) as u32);
    r.connect_selected_notify(move |r| {
        if let Some(o) = options.get(r.selected() as usize) {
            config::set(key, o.0);
        }
    });
    r
}

fn group(title: &str, description: &str, rows: &[&gtk::Widget]) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::builder().title(title).build();
    if !description.is_empty() {
        g.set_description(Some(description));
    }
    rows.iter().for_each(|r| g.add(*r));
    g
}

/// Paints a small file manager window in a theme's colours.
fn draw_theme(cr: &gtk::cairo::Context, w: f64, h: f64, [window, view, sidebar, fg, accent]: config::Colors) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let fill = |color: &str, alpha: f64| {
        let c = gdk::RGBA::parse(color).unwrap();
        cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), alpha);
        let _ = cr.fill();
    };
    let round = |x: f64, y: f64, w: f64, h: f64, r: f64| {
        cr.new_sub_path();
        cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
        cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
        cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
        cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
        cr.close_path();
    };
    round(0.0, 0.0, w, h, 8.0);
    cr.clip();
    let side = (w * 0.3).round();
    cr.rectangle(0.0, 0.0, w, h);
    fill(view, 1.0);
    cr.rectangle(0.0, 0.0, side, h);
    fill(sidebar, 1.0);
    // Sidebar: a selected place and four more
    round(5.0, 21.0, side - 10.0, 12.0, 4.0);
    fill(accent, 0.3);
    for i in 0..5 {
        round(10.0, 25.0 + 14.0 * f64::from(i), side - 20.0 - f64::from(i % 3) * 4.0, 4.0, 2.0);
        fill(fg, 0.75);
    }
    // Header: path bar and close button
    round(side + 8.0, 6.0, w - side - 32.0, 11.0, 4.0);
    fill(fg, 0.12);
    round(side + 13.0, 9.5, 30.0, 4.0, 2.0);
    fill(fg, 0.75);
    round(w - 18.0, 6.0, 11.0, 11.0, 5.5);
    fill(fg, 0.15);
    // Files, the first one selected
    let step = (w - side - 8.0) / 3.0;
    for i in 0..6 {
        let (x, y) = (side + 4.0 + step * f64::from(i % 3), 23.0 + 33.0 * f64::from(i / 3));
        if i == 0 {
            round(x + 1.0, y, step - 2.0, 31.0, 5.0);
            fill(accent, 0.3);
        }
        let left = x + step / 2.0 - 10.0;
        round(left, y + 4.0, 9.0, 6.0, 1.5);
        fill("#438de6", 1.0);
        round(left, y + 6.0, 20.0, 13.0, 2.0);
        fill("#62a0ea", 1.0);
        round(left + 1.0, y + 23.0, 18.0, 3.0, 1.5);
        fill(fg, 0.75);
    }
    // A button in the accent colour
    round(w - 40.0, h - 16.0, 34.0, 11.0, 4.0);
    fill(accent, 1.0);
    round(w - 32.0, h - 12.0, 18.0, 3.0, 1.5);
    fill("#ffffff", 1.0);
    round(0.5, 0.5, w - 1.0, h - 1.0, 8.0);
    let c = gdk::RGBA::parse(if view == window { fg } else { window }).unwrap();
    cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), 0.3);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

/// Chooses a picture of the user's own for one window button.
fn button_row(name: &'static str, title: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).build();
    let preview = gtk::Image::builder().pixel_size(24).build();
    let reset = gtk::Button::builder().icon_name("edit-undo-symbolic").tooltip_text("Remove Picture").valign(gtk::Align::Center).build();
    reset.add_css_class("flat");
    let choose = gtk::Button::builder().label("Choose…").valign(gtk::Align::Center).build();
    row.add_prefix(&preview);
    row.add_suffix(&reset);
    row.add_suffix(&choose);
    let show = {
        let (preview, reset) = (preview.clone(), reset.clone());
        move || {
            let texture = config::button_picture(name).and_then(|p| gdk::Texture::from_filename(p).ok());
            reset.set_visible(texture.is_some());
            match texture {
                Some(t) => preview.set_paintable(Some(&t)),
                None => preview.set_icon_name(Some(&format!("window-{name}-symbolic"))),
            }
        }
    };
    show();
    let s = show.clone();
    reset.connect_clicked(move |_| {
        let _ = config::set_button_picture(name, None);
        s();
    });
    choose.connect_clicked(move |b| {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Pictures"));
        filter.add_mime_type("image/*");
        let d = gtk::FileDialog::builder().title("Choose a Picture").default_filter(&filter).build();
        let (win, show) = (b.root().and_downcast::<gtk::Window>(), show.clone());
        glib::spawn_future_local(async move {
            let Ok(file) = d.open_future(win.as_ref()).await else { return };
            let result = match file.path() {
                Some(p) => config::set_button_picture(name, Some(&p)),
                None => Err(glib::Error::new(gio::IOErrorEnum::NotSupported, "The picture has to be on this device.")),
            };
            match result {
                Ok(()) => show(),
                Err(e) => error("Could Not Use This Picture", e.message()),
            }
        });
    });
    row
}

/// Themes as pictures; picking one applies it straight away.
fn choose_theme(w: &impl IsA<gtk::Widget>, picked: impl Fn(&str) + 'static) {
    let flow = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).homogeneous(true).min_children_per_line(2).max_children_per_line(4)
        .row_spacing(6).column_spacing(6).margin_start(12).margin_end(12).margin_top(6).margin_bottom(12).valign(gtk::Align::Start).build();
    let picked = Rc::new(picked);
    let style = adw::StyleManager::default();
    let now = config::get("palette");
    let mut first: Option<gtk::ToggleButton> = None;
    let mut current = None;
    for (name, light, dark) in config::PALETTES {
        let art = gtk::DrawingArea::builder().content_width(156).content_height(98).halign(gtk::Align::Center).build();
        let s = style.clone();
        art.set_draw_func(move |_, cr, w, h| draw_theme(cr, w.into(), h.into(), if s.is_dark() { *dark } else { *light }));
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.append(&art);
        card.append(&gtk::Label::new(Some(name)));
        let b = gtk::ToggleButton::builder().child(&card).active(*name == now).build();
        b.set_group(first.as_ref());
        b.add_css_class("flat");
        b.add_css_class("theme-card");
        let picked = picked.clone();
        b.connect_clicked(move |_| {
            config::set("palette", name);
            picked(name);
        });
        if *name == now {
            current = Some(b.clone());
        }
        first.get_or_insert_with(|| b.clone());
        flow.append(&b);
        // The button takes the focus, not the cell around it.
        if let Some(cell) = b.parent() {
            cell.set_focusable(false);
        }
    }
    let view = adw::ToolbarView::builder()
        .content(&gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&flow).build()).build();
    view.add_top_bar(&adw::HeaderBar::new());
    let d = adw::Dialog::builder().title("Themes").content_width(760).content_height(620).child(&view).build();
    d.set_focus(current.as_ref());
    // Repaint the pictures when the system turns light or dark.
    let f = flow.downgrade();
    let id = style.connect_dark_notify(move |_| {
        let mut cell = f.upgrade().and_then(|f| f.first_child());
        while let Some(c) = cell {
            if let Some(art) = c.first_child().and_then(|b| b.first_child()).and_then(|b| b.first_child()) {
                art.queue_draw();
            }
            cell = c.next_sibling();
        }
    });
    let id = std::cell::Cell::new(Some(id));
    d.connect_closed(move |_| id.take().into_iter().for_each(|id| style.disconnect(id)));
    d.present(Some(w));
}

pub fn preferences(w: &impl IsA<gtk::Widget>) {
    const WHERE: &[(&str, &str)] = &[("local", "On This Device Only"), ("always", "All Locations"), ("never", "Never")];
    let general = page(&[
        &group("General", "", &[
            switch("folders-first", "Sort _Folders Before Files", "").upcast_ref(),
            switch("tree-view", "_Expandable Folders in List View", "").upcast_ref(),
            combo("click-policy", "_Action to Open Items", &[("double", "Double-Click"), ("single", "Single-Click")]).upcast_ref(),
        ]),
        &group("Optional Context Menu Actions", "Show more actions in the menus. Keyboard shortcuts can be used even if the actions are not shown.", &[
            switch("show-create-link", "Create _Link", "").upcast_ref(),
            switch("show-delete-permanently", "_Delete Permanently", "").upcast_ref(),
        ]),
        &group("Performance", "These features may cause slowdowns and excess network usage, especially when browsing files outside this device, such as on a remote server.", &[
            combo("search-recursive", "Search in Su_bfolders", WHERE).upcast_ref(),
            combo("thumbnails", "Show _Thumbnails", WHERE).upcast_ref(),
            combo("counts", "_Count Number of Files in Folders", WHERE).upcast_ref(),
        ]),
        &group("Date and Time Format", "Choose how dates and times are displayed in list and grid views.", &[
            combo("date-format", "Format", &[("simple", "Simple"), ("detailed", "Detailed")]).upcast_ref(),
        ]),
    ]);
    general.set_title("General");
    general.set_icon_name(Some("preferences-system-symbolic"));

    let accent = adw::ActionRow::builder().title("Accent Color").build();
    let swatches = gtk::Box::builder().spacing(8).valign(gtk::Align::Center).build();
    let auto = gtk::ToggleButton::builder().icon_name("object-select-symbolic").tooltip_text("Theme’s Own Color").valign(gtk::Align::Center).build();
    auto.add_css_class("swatch");
    auto.set_active(config::get("accent") == "system");
    auto.connect_clicked(|_| config::set("accent", "system"));
    swatches.append(&auto);
    for (name, color) in config::ACCENTS {
        let b = gtk::ToggleButton::builder().tooltip_text(*name).valign(gtk::Align::Center).group(&auto).build();
        b.add_css_class("swatch");
        b.add_css_class(&format!("accent-{}", name.to_lowercase()));
        b.set_active(config::get("accent") == *color);
        b.connect_clicked(move |_| config::set("accent", color));
        swatches.append(&b);
    }
    accent.add_suffix(&swatches);

    let theme = adw::ActionRow::builder().title("_Theme").use_underline(true).subtitle(config::get("palette")).activatable(true).build();
    theme.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    theme.connect_activated(move |row| {
        let (r, auto) = (row.clone(), auto.clone());
        choose_theme(row, move |name| {
            r.set_subtitle(name);
            // A theme comes with its own accent; another can be picked afterwards.
            auto.set_active(true);
            config::set("accent", "system");
        });
    });

    let css = adw::ActionRow::builder().title("Custom Stylesheet").subtitle("CSS that changes any part of the app. Applied as soon as it's saved.").build();
    let edit = gtk::Button::builder().label("Edit").valign(gtk::Align::Center).build();
    edit.connect_clicked(|b| {
        let path = config::user_css_path();
        if !path.exists() {
            let _ = std::fs::create_dir_all(config::dir());
            if let Err(e) = std::fs::write(&path, USER_CSS) {
                return error("Could Not Create the Stylesheet", &e.to_string());
            }
        }
        match gio::AppInfo::default_for_type("text/css", false).or_else(|| gio::AppInfo::default_for_type("text/plain", false)) {
            Some(app) => actions::launch(b, &app, &[gio::File::for_path(path)]),
            None => error("No Text Editor Found", &format!("Edit {} by hand.", path.display())),
        }
    });
    css.add_suffix(&edit);

    let look = page(&[
        &group("Theme", "", &[
            combo("color-scheme", "_Style", &[("system", "Follow System"), ("light", "Light"), ("dark", "Dark")]).upcast_ref(),
            theme.upcast_ref(),
            accent.upcast_ref(),
        ]),
        &group("Window Buttons", "Use your own picture for any button. Square ones fit best, in SVG, PNG or any other common format.", &[
            combo("button-style", "Button St_yle", &[
                ("default", "Default"), ("lights", "Traffic Lights"), ("square", "Rounded Squares"), ("flat", "Flat"), ("accent", "Accent Color"),
            ]).upcast_ref(),
            combo("button-side", "Button _Position", &[("system", "Follow System"), ("left", "Left"), ("right", "Right")]).upcast_ref(),
            button_row("minimize", "Minimize").upcast_ref(),
            button_row("maximize", "Maximize").upcast_ref(),
            button_row("close", "Close").upcast_ref(),
        ]),
        &group("Layout", "", &[
            combo("density", "_Density", &[("normal", "Normal"), ("compact", "Compact")]).upcast_ref(),
            combo("sidebar-side", "_Sidebar Position", &[("left", "Left"), ("right", "Right")]).upcast_ref(),
        ]),
        &group("Sidebar", "", &[
            switch("show-recent", "Recent", "").upcast_ref(),
            switch("show-starred", "Starred", "").upcast_ref(),
            switch("show-desktop", "Desktop", "").upcast_ref(),
            switch("show-network", "Network", "").upcast_ref(),
        ]),
        &group("Advanced", "", &[css.upcast_ref()]),
    ]);
    look.set_title("Appearance");
    look.set_icon_name(Some("applications-graphics-symbolic"));

    let d = adw::PreferencesDialog::new();
    d.add(&general);
    d.add(&look);
    d.present(Some(w));
}

const USER_CSS: &str = "/* Penguin File Manager: your own styles. Saved changes apply right away.
 *
 * Some places to start:
 *
 * .files-grid .file-cell { padding: 12px; }
 * .files-list > listview > row { border-radius: 0; }
 * .places > row { min-height: 30px; }
 * .pathbar { border-radius: 999px; }
 * window { font-size: 11pt; }
 */
";

pub fn columns(w: &impl IsA<gtk::Widget>) {
    let holder = adw::Bin::new();
    let d = adw::PreferencesDialog::builder().title("Visible Columns").search_enabled(false).build();
    fill_columns(&holder);
    let g = adw::PreferencesGroup::builder().description("Choose the order of information to appear in the list view.").build();
    g.add(&holder);
    d.add(&page(&[&g]));
    d.present(Some(w));
}

fn fill_columns(holder: &adw::Bin) {
    let shown = config::list("columns");
    let choices = COLUMNS.iter().filter(|c| !["name", "trashed", "original", "location", "recency"].contains(&c.0));
    let title = |id: &str| COLUMNS.iter().find(|c| c.0 == id).map_or("", |c| c.1);
    let hidden: Vec<String> = choices.map(|c| c.0.to_string()).filter(|c| !shown.contains(c)).collect();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    for (n, id) in shown.iter().chain(&hidden).enumerate() {
        let on = n < shown.len();
        let row = adw::SwitchRow::builder().title(title(id)).active(on).build();
        if on {
            for (icon, tip, to) in [("go-up-symbolic", "Move Up", n.checked_sub(1)), ("go-down-symbolic", "Move Down", Some(n + 1).filter(|t| *t < shown.len()))] {
                let b = gtk::Button::builder().icon_name(icon).tooltip_text(tip).valign(gtk::Align::Center).sensitive(to.is_some()).build();
                b.add_css_class("flat");
                let (mut order, h) = (shown.clone(), holder.downgrade());
                if let Some(to) = to {
                    order.swap(n, to);
                }
                b.connect_clicked(move |_| {
                    config::set("columns", order.join(","));
                    if let Some(h) = h.upgrade() {
                        fill_columns(&h);
                    }
                });
                row.add_suffix(&b);
            }
        }
        let (id, h) = (id.clone(), holder.downgrade());
        row.connect_active_notify(move |r| {
            let mut ids = config::list("columns");
            ids.retain(|i| *i != id);
            if r.is_active() {
                ids.push(id.clone());
            }
            config::set("columns", ids.join(","));
            // Rebuilt later: this runs inside one of the rows being replaced.
            let h = h.clone();
            glib::idle_add_local_once(move || {
                if let Some(h) = h.upgrade() {
                    fill_columns(&h);
                }
            });
        });
        list.append(&row);
    }
    holder.set_child(Some(&list));
}

pub fn captions(w: &impl IsA<gtk::Widget>) {
    let g = adw::PreferencesGroup::builder().description("Add information to be displayed beneath file and folder names in the grid view.").build();
    let title = |id: &str| if id == "none" { "None" } else { COLUMNS.iter().find(|c| c.0 == id).map_or("", |c| c.1) };
    let labels: Vec<&str> = CAPTIONS.iter().map(|c| title(c)).collect();
    for (n, name) in ["First", "Second", "Third"].iter().enumerate() {
        let r = adw::ComboRow::builder().title(*name).model(&gtk::StringList::new(&labels)).build();
        let now = config::list("captions").get(n).cloned().unwrap_or("none".into());
        r.set_selected(CAPTIONS.iter().position(|c| *c == now).unwrap_or(0) as u32);
        r.connect_selected_notify(move |r| {
            let mut all = config::list("captions");
            all.resize(3, "none".into());
            all[n] = CAPTIONS[r.selected() as usize].into();
            config::set("captions", all.join(","));
        });
        g.add(&r);
    }
    let d = adw::PreferencesDialog::builder().title("Grid View Captions").search_enabled(false).build();
    d.add(&page(&[&g]));
    d.present(Some(w));
}

pub fn shortcuts(w: &impl IsA<gtk::Widget>) {
    let p = adw::PreferencesPage::new();
    let last = Cell::new("");
    let mut g = adw::PreferencesGroup::new();
    let d = gdk::Display::default().unwrap();
    for (section, title, _, accels) in actions::SHORTCUTS {
        if last.replace(section) != *section {
            g = adw::PreferencesGroup::builder().title(glib::markup_escape_text(section)).build();
            p.add(&g);
        }
        let row = adw::ActionRow::builder().title(*title).build();
        let keys: Vec<String> = accels.iter().filter(|a| !a.contains("KP_")).filter_map(|a| gtk::accelerator_parse(*a))
            .map(|(k, m)| gtk::accelerator_get_label_with_keycode(Some(&d), k, 0, m).into()).collect();
        let l = gtk::Label::new(Some(&keys.join("  or  ")));
        l.add_css_class("dim-label");
        row.add_suffix(&l);
        g.add(&row);
    }
    let dialog = adw::PreferencesDialog::builder().title("Keyboard Shortcuts").search_enabled(true).content_width(560).build();
    dialog.add(&p);
    dialog.present(Some(w));
}

pub fn about(w: &impl IsA<gtk::Widget>) {
    let d = adw::AboutDialog::builder()
        .application_name(crate::APP_NAME).application_icon(APP_ID).version(env!("CARGO_PKG_VERSION"))
        .comments("Access and organize your files.\n\nThe design and some artwork come from GNOME Files (Nautilus).")
        .license_type(gtk::License::Gpl30).build();
    d.present(Some(w));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(names: &[&str]) -> Vec<Source> {
        names.iter().map(|n| Source { name: n.to_string(), is_dir: false, modified: 0 }).collect()
    }

    #[test]
    fn templates() {
        let s = src(&["a.txt", "[1, 2, 3].tar.gz"]);
        assert_eq!(from_template("é-[Original file name] [01, 02, 03]", &s), ["é-a 01.txt", "é-[1, 2, 3] 02.tar.gz"]);
    }

    #[test]
    fn conflicts() {
        let s = src(&["a", "b", "c"]);
        let new = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Swapping is fine; duplicates, bad names and other files are not.
        assert!(clashes(&s, &new(&["b", "a", "c"]), |_| true).is_empty());
        assert_eq!(clashes(&s, &new(&["x", "x", "c"]), |_| false).len(), 2);
        assert_eq!(clashes(&s, &new(&["a/b", "", "c"]), |_| false).len(), 2);
        assert_eq!(clashes(&s, &new(&["z", "b", "c"]), |n| n == "z").len(), 1);
    }
}
