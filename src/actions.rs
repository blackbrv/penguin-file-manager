//! What the menus and shortcuts do.
use crate::{
    archive, config, dialogs,
    file::{FileItem, copy_name, exists, split_ext},
    ops::{self, Kind, Op},
    places, properties, starred,
    view::Tab,
    window::{Where, Win},
};
use adw::prelude::*;
use gtk::{gdk, gio, glib, subclass::prelude::ObjectSubclassIsExt};
use std::{cell::RefCell, collections::HashSet, os::unix::process::CommandExt, path::PathBuf, process::Command, rc::Rc};

/// (section, title, action, accelerators). Drives shortcuts, menu hints and the shortcuts window.
pub const SHORTCUTS: &[(&str, &str, &str, &[&str])] = &[
    // Plain Return activates through the view itself.
    ("Actions", "Open", "open", &["<Ctrl>o", "<Alt>Down"]),
    ("Actions", "Open in New Tab", "open-tab", &["<Ctrl>Return"]),
    ("Actions", "Open in New Window", "open-window", &["<Shift>Return"]),
    ("Actions", "Open Item Location (Search and Recent Only)", "open-item-location", &["<Ctrl><Alt>o"]),
    ("Actions", "Open Current Folder in Terminal", "terminal", &["<Ctrl>period"]),
    ("Actions", "Open Current Folder Menu", "folder-menu", &["F10"]),
    ("Actions", "Open Context Menu", "context-menu", &["<Shift>F10", "Menu"]),
    ("Actions", "Create Folder", "new-folder", &["<Ctrl><Shift>n"]),
    ("Actions", "Cut", "cut", &["<Ctrl>x"]),
    ("Actions", "Copy", "copy", &["<Ctrl>c"]),
    ("Actions", "Paste", "paste", &["<Ctrl>v"]),
    ("Actions", "Rename", "rename", &["F2"]),
    ("Actions", "Undo", "undo", &["<Ctrl>z"]),
    ("Actions", "Redo", "redo", &["<Ctrl><Shift>z"]),
    ("Actions", "Move to Trash", "trash", &["Delete", "KP_Delete"]),
    ("Actions", "Delete Permanently", "delete", &["<Shift>Delete", "<Shift>KP_Delete"]),
    ("Actions", "Create Link to Copied Item", "paste-link", &["<Ctrl>m"]),
    ("Actions", "Create Link to Selected Item", "link", &["<Ctrl><Shift>m"]),
    ("Actions", "Show Item Properties", "properties", &["<Ctrl>i", "<Alt>Return"]),
    ("Actions", "Bookmark Current Location", "bookmark", &["<Ctrl>d"]),
    ("View", "Zoom In", "zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "<Ctrl>KP_Add"]),
    ("View", "Zoom Out", "zoom-out", &["<Ctrl>minus", "<Ctrl>KP_Subtract"]),
    ("View", "Reset Zoom", "zoom-reset", &["<Ctrl>0"]),
    ("View", "List View", "view-list", &["<Ctrl>1"]),
    ("View", "Grid View", "view-grid", &["<Ctrl>2"]),
    ("View", "Refresh View", "reload", &["F5", "<Ctrl>r"]),
    ("View", "Show/Hide Hidden Files", "show-hidden", &["<Ctrl>h"]),
    ("View", "Show/Hide Sidebar", "toggle-sidebar", &["F9"]),
    ("Select", "Select All", "select-all", &["<Ctrl>a"]),
    ("Select", "Invert Selection", "invert-selection", &["<Ctrl><Shift>i"]),
    ("Select", "Select Items Matching", "select-matching", &["<Ctrl>s"]),
    ("Navigation", "Go Back", "back", &["<Alt>Left"]),
    ("Navigation", "Go Forward", "forward", &["<Alt>Right"]),
    ("Navigation", "Go Up", "up", &["<Alt>Up"]),
    ("Navigation", "Go to Home Folder", "home", &["<Alt>Home"]),
    ("Navigation", "Enter Location", "location", &["<Ctrl>l"]),
    ("Search", "Search Everywhere", "search-everywhere", &["<Ctrl><Shift>f"]),
    ("Search", "Search Current Folder", "search", &["<Ctrl>f"]),
    ("Windows & Tabs", "New Window", "new-window", &["<Ctrl>n"]),
    ("Windows & Tabs", "New Tab", "new-tab", &["<Ctrl>t"]),
    ("Windows & Tabs", "Close Window or Tab", "close-tab", &["<Ctrl>w"]),
    ("Windows & Tabs", "Show All Tabs", "tab-overview", &["<Ctrl><Shift>o"]),
    ("Windows & Tabs", "Restore Closed Tab", "restore-tab", &["<Ctrl><Shift>t"]),
    ("Windows & Tabs", "Go to Previous Tab", "previous-tab", &["<Ctrl>Page_Up"]),
    ("Windows & Tabs", "Go to Next Tab", "next-tab", &["<Ctrl>Page_Down"]),
    ("Windows & Tabs", "Move Tab Left", "tab-left", &["<Ctrl><Shift>Page_Up"]),
    ("Windows & Tabs", "Move Tab Right", "tab-right", &["<Ctrl><Shift>Page_Down"]),
    ("App", "Show Preferences", "preferences", &["<Ctrl>comma"]),
    ("App", "Shortcuts", "shortcuts", &["<Ctrl>question"]),
    ("App", "Help", "help", &["F1"]),
    ("App", "Quit", "quit", &["<Ctrl>q"]),
];

// ---------------------------------------------------------------- menus

pub fn add(menu: &gio::Menu, label: &str, action: &str) {
    let item = gio::MenuItem::new(Some(label), Some(&format!("win.{action}")));
    if let Some((.., accels)) = SHORTCUTS.iter().find(|s| s.2 == action) {
        item.set_attribute_value("accel", Some(&accels[0].to_variant()));
    }
    menu.append_item(&item);
}

fn section(menu: &gio::Menu, items: &[(bool, &str, &str)]) {
    let s = gio::Menu::new();
    for (show, label, action) in items {
        if *show {
            add(&s, label, action);
        }
    }
    menu.append_section(None, &s);
}

pub fn popup(tab: &Rc<Tab>, menu: &gio::Menu, on: &gtk::Widget, x: f64, y: f64) {
    let at = on.compute_point(&tab.widget, &gtk::graphene::Point::new(x as f32, y as f32));
    let at = at.unwrap_or_else(gtk::graphene::Point::zero);
    popup_at(tab.widget.upcast_ref(), menu, at.x() as i32, at.y() as i32);
}

pub fn popup_at(parent: &gtk::Widget, menu: &gio::Menu, x: i32, y: i32) {
    let p = gtk::PopoverMenu::from_model_full(menu, gtk::PopoverMenuFlags::NESTED);
    p.set_parent(parent);
    p.set_has_arrow(false);
    p.set_halign(gtk::Align::Start);
    p.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
    let before = p.root().and_then(|r| r.focus());
    p.connect_closed(move |p| {
        // Give focus back now, before the action opens a dialog that wants it.
        if let Some(w) = &before {
            w.grab_focus();
        }
        // Later: the chosen action still needs the popover's place in the tree.
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    p.popup();
}

pub fn background_menu(tab: &Tab) -> gio::Menu {
    let menu = gio::Menu::new();
    let here = tab.location.borrow().clone();
    let trash = here.has_uri_scheme("trash");
    let writable = tab.writable.get() && !is_virtual(&here);
    let s = gio::Menu::new();
    if writable {
        add(&s, "New _Folder…", "new-folder");
        if let Some(t) = templates_menu() {
            s.append_submenu(Some("New _Document"), &t);
        }
    }
    if !is_virtual(&here) {
        add(&s, "Open _With…", "open-folder-with");
    }
    if here.is_native() {
        add(&s, "Open in T_erminal", "terminal");
    }
    menu.append_section(None, &s);
    let paste = writable && can_paste();
    section(&menu, &[
        (writable, "_Paste", "paste"),
        (paste && config::flag("show-create-link"), "Paste as _Link", "paste-link"),
        (true, "Select _All", "select-all"),
    ]);
    section(&menu, &[(trash, "Empty _Trash…", "empty-trash")]);
    section(&menu, &[(!is_virtual(&here), "P_roperties", "folder-properties")]);
    menu
}

/// The menu behind the path bar's ⋮ button.
pub fn folder_menu(tab: &Tab) -> gio::Menu {
    let here = tab.location.borrow().clone();
    let real = !is_virtual(&here);
    let menu = background_menu(tab);
    let s = gio::Menu::new();
    add(&s, "R_eload", "reload");
    if tab.loading.get() {
        add(&s, "St_op", "stop");
    }
    if real {
        if places::is_bookmarked(&here) {
            add(&s, "Remove From _Bookmarks", "unbookmark");
        } else {
            add(&s, "Add to _Bookmarks", "bookmark");
        }
        let starred = starred::contains(&here.uri());
        add(&s, if starred { "_Unstar Folder" } else { "_Star Folder" }, "star-folder");
    }
    add(&s, "_Copy Location", "copy-location");
    menu.insert_section(1, None, &s);
    menu
}

pub fn selection_menu(tab: &Tab) -> gio::Menu {
    let items = tab.selected();
    let menu = gio::Menu::new();
    if items.is_empty() {
        return background_menu(tab);
    }
    let here = tab.location.borrow().clone();
    let one = (items.len() == 1).then(|| items[0].clone());
    let trash = items.iter().any(|i| i.in_trash());
    let dirs = items.iter().all(|i| i.is_dir());
    let files = items.iter().all(|i| !i.is_dir());
    let native = items.iter().all(|i| i.target().is_native());
    let recent = here.has_uri_scheme("recent");
    let elsewhere = recent || here.has_uri_scheme("starred") || tab.query.borrow().is_some();
    // In a flat folder one flag covers everything; elsewhere each file is on its own.
    let writable = if elsewhere { true } else { tab.writable.get() };
    if trash {
        section(&menu, &[(true, "_Restore From Trash", "restore"), (true, "_Delete From Trash…", "delete")]);
        section(&menu, &[(true, "P_roperties", "properties")]);
        return menu;
    }

    let s = gio::Menu::new();
    if items.len() > 1 && !elsewhere && writable {
        add(&s, &format!("New Folder _With Selection ({} Items)…", items.len()), "new-folder-with-selection");
    }
    menu.append_section(None, &s);

    let s = gio::Menu::new();
    items.iter().filter(|_| files).take(20).for_each(FileItem::sniff);
    if files {
        let archives = native && items.iter().all(|i| archive::is_archive(&i.content_type()));
        if archives {
            if writable && !elsewhere {
                add(&s, "_Extract", "extract");
            }
            add(&s, "E_xtract to…", "extract-to");
        }
        if let Some(app) = common_app(&items) {
            add(&s, &format!("Open With {}", app.name()).replace('_', "__"), "open");
        }
        add(&s, "Open _With…", "open-with");
        if one.as_ref().is_some_and(is_program) {
            add(&s, "_Run as a Program", "run");
        }
    } else {
        let o = gio::Menu::new();
        section(&o, &[(true, "_Open", "open"), (true, "Open in New _Tab", "open-tab"), (true, "Open in New _Window", "open-window")]);
        section(&o, &[(dirs, "Open _With…", "open-with"), (dirs && one.is_some() && native, "Open in T_erminal", "terminal-selected")]);
        s.append_submenu(Some("_Open"), &o);
    }
    if elsewhere && one.is_some() {
        add(&s, "_Open Item Location", "open-item-location");
    }
    if let Some(scripts) = scripts_menu(&scripts_dir(), 0).filter(|_| native) {
        let folder = gio::Menu::new();
        add(&folder, "_Open Scripts Folder", "scripts-folder");
        scripts.append_section(None, &folder);
        s.append_submenu(Some("_Scripts"), &scripts);
    }
    menu.append_section(None, &s);

    section(&menu, &[
        (writable, "Cu_t", "cut"),
        (true, "_Copy", "copy"),
        (writable, "Move to…", "move-to"),
        (true, "Copy to…", "copy-to"),
    ]);
    let into = one.as_ref().is_some_and(|i| i.is_dir() && i.can("write")) && can_paste();
    let starred = items.iter().all(|i| i.starred());
    let image = one.as_ref().is_some_and(|i| i.content_type().starts_with("image/"));
    let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| ["GNOME", "Unity", "Budgie"].iter().any(|g| d.contains(g)));
    section(&menu, &[
        (writable, "Rena_me…", "rename"),
        (into, "_Paste Into Folder", "paste-into"),
        (config::flag("show-create-link") && writable && native && !elsewhere, "Create _Link", "link"),
        (native, "C_ompress…", "compress"),
        (image && native && gnome, "Set as Background…", "wallpaper"),
        (files && native && glib::find_program_in_path("xdg-email").is_some(), "Email…", "email"),
        (recent, "Remo_ve From Recent", "remove-recent"),
        (true, if starred { "Unsta_r" } else { "Sta_r" }, "star"),
        (writable, "Mo_ve to Trash", "trash"),
        (writable && config::flag("show-delete-permanently"), "_Delete Permanently…", "delete"),
    ]);
    section(&menu, &[(true, "P_roperties", "properties")]);
    menu
}

fn templates_menu() -> Option<gio::Menu> {
    let dir = glib::user_special_dir(glib::UserDirectory::Templates).filter(|d| *d != glib::home_dir())?;
    let mut names: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().filter(|e| {
        e.file_type().is_ok_and(|t| t.is_file()) && !e.file_name().as_encoded_bytes().starts_with(b".")
    }).map(|e| e.path()).collect();
    names.sort();
    let menu = gio::Menu::new();
    for p in &names {
        let name = p.file_name()?.to_string_lossy();
        let item = gio::MenuItem::new(Some(&split_ext(&name).0.replace('_', "__")), None);
        item.set_action_and_target_value(Some("win.new-document"), Some(&gio::File::for_path(p).uri().to_variant()));
        menu.append_item(&item);
    }
    (!names.is_empty()).then_some(menu)
}

/// Nautilus's own folder, so existing scripts keep working.
pub fn scripts_dir() -> PathBuf {
    glib::user_data_dir().join("nautilus/scripts")
}

fn scripts_menu(dir: &std::path::Path, depth: u32) -> Option<gio::Menu> {
    use std::os::unix::fs::PermissionsExt;
    let mut paths: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
    paths.sort();
    let menu = gio::Menu::new();
    for p in paths {
        let name = p.file_name()?.to_string_lossy().replace('_', "__");
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            if let Some(sub) = scripts_menu(&p, depth + 1).filter(|_| depth < 4) {
                menu.append_submenu(Some(&name), &sub);
            }
        } else if p.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(Some("win.script"), Some(&gio::File::for_path(&p).uri().to_variant()));
            menu.append_item(&item);
        }
    }
    (menu.n_items() > 0).then_some(menu)
}

/// Folders that only list files living elsewhere.
pub fn is_virtual(f: &gio::File) -> bool {
    ["trash", "recent", "starred", "network", "computer"].iter().any(|s| f.has_uri_scheme(s))
}

// ---------------------------------------------------------------- opening

pub fn open(tab: &Rc<Tab>, items: Vec<FileItem>, mut place: Where) {
    let Some(win) = tab.win() else { return };
    if items.len() > 10 {
        let n = items.len();
        let tab = tab.clone();
        dialogs::confirm(&win.window, &format!("Open {n} Items?"), "This will open each of them separately.", "_Open", false, move || {
            items.chunks(10).for_each(|c| open(&tab, c.to_vec(), Where::Tab));
        });
        return;
    }
    let mut groups: Vec<(gio::AppInfo, Vec<gio::File>)> = Vec::new();
    let folders = items.iter().filter(|i| i.is_dir()).count();
    if folders > 1 && place == Where::Here {
        place = Where::Tab;
    }
    for item in items {
        if item.is_dir() {
            open_folder(&win, &item, place);
            continue;
        }
        if item.in_trash() {
            let (name, tab) = (item.name(), tab.clone());
            dialogs::confirm(&win.window, &format!("“{name}” Is in the Trash"), "To open it, restore it first.", "_Restore", false, move || {
                let _ = tab;
                ops::run(Op::on(Kind::Restore, [item.file().clone()]), |_| {});
            });
            continue;
        }
        item.sniff();
        let mime = item.content_type();
        let app = default_app(&item);
        // Same rule as Nautilus: archives extract unless another app claims them.
        let ours = app.as_ref().and_then(|a| a.id()).is_none_or(|id| id.contains(crate::APP_ID) || id == "org.gnome.Nautilus.desktop");
        if archive::is_archive(&mime) && ours && item.target().is_native() {
            extract(tab, &[item], None);
            continue;
        }
        match app {
            Some(app) => match groups.iter_mut().find(|g| g.0.equal(&app)) {
                Some(g) => g.1.push(item.target()),
                None => groups.push((app, vec![item.target()])),
            },
            None => dialogs::open_with(&win.window, vec![item]),
        }
    }
    for (app, files) in groups {
        launch(&win.window, &app, &files);
    }
}

fn open_folder(win: &Rc<Win>, item: &FileItem, place: Where) {
    if item.info().file_type() != gio::FileType::Mountable {
        win.open(item.target(), place);
        return;
    }
    let (win, file) = (win.clone(), item.target());
    let op = gtk::MountOperation::new(Some(&win.window));
    glib::spawn_future_local(async move {
        match file.mount_mountable_future(gio::MountMountFlags::NONE, Some(&op)).await {
            Ok(f) => win.open(f, place),
            Err(_) => win.open(file, place),
        }
    });
}

pub fn default_app(item: &FileItem) -> Option<gio::AppInfo> {
    gio::AppInfo::default_for_type(&item.content_type(), !item.target().is_native())
}

fn common_app(items: &[FileItem]) -> Option<gio::AppInfo> {
    let first = default_app(&items[0])?;
    items[1..].iter().all(|i| default_app(i).is_some_and(|a| a.equal(&first))).then_some(first)
}

pub fn launch(win: &impl IsA<gtk::Widget>, app: &gio::AppInfo, files: &[gio::File]) {
    let ctx = win.display().app_launch_context();
    let uris: Vec<_> = files.iter().map(|f| f.uri()).collect();
    let uris: Vec<&str> = uris.iter().map(|u| u.as_str()).collect();
    let result = if app.supports_uris() || files.iter().any(|f| !f.is_native()) {
        app.launch_uris(&uris, Some(&ctx))
    } else {
        app.launch(files, Some(&ctx))
    };
    match result {
        Ok(()) => {
            let recent = gtk::RecentManager::default();
            uris.iter().for_each(|u| drop(recent.add_item(u)));
        }
        Err(e) => dialogs::error(&format!("Could Not Open With {}", app.name()), e.message()),
    }
}

fn is_program(item: &FileItem) -> bool {
    item.target().is_native() && item.mode() & 0o111 != 0 && gio::content_type_can_be_executable(&item.content_type())
}

fn spawn(cmd: &mut Command) -> std::io::Result<()> {
    use std::process::Stdio;
    // Its own process group, so it outlives us.
    let mut child = cmd.process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Opens a terminal in `dir`, optionally running a program in it.
pub fn terminal(dir: PathBuf, program: Option<PathBuf>) {
    const KNOWN: &[(&str, &str)] = &[
        ("xdg-terminal-exec", ""), ("ptyxis", "--"), ("kgx", "--"), ("gnome-terminal", "--"), ("konsole", "-e"),
        ("ghostty", "-e"), ("kitty", ""), ("alacritty", "-e"), ("foot", ""), ("wezterm", "start"), ("xfce4-terminal", "-x"),
        ("tilix", "-e"), ("terminator", "-x"), ("urxvt", "-e"), ("st", "-e"), ("xterm", "-e"),
    ];
    let env = std::env::var("TERMINAL").ok();
    let flag = |t: &str| KNOWN.iter().find(|k| t.ends_with(k.0)).map_or("-e", |k| k.1).to_string();
    let found = env.into_iter().chain(KNOWN.iter().map(|k| k.0.to_string())).find(|t| glib::find_program_in_path(t).is_some());
    let Some(term) = found else {
        return dialogs::error("No Terminal Found", "Install a terminal emulator, or set the TERMINAL environment variable.");
    };
    let mut cmd = Command::new(&term);
    cmd.current_dir(&dir);
    match (term.as_str(), &program) {
        // These hand over to a running instance, which has its own directory.
        ("gnome-terminal" | "kgx" | "xfce4-terminal", _) => drop(cmd.arg(format!("--working-directory={}", dir.display()))),
        ("ptyxis", None) => drop(cmd.arg("--new-window").arg("-d").arg(&dir)),
        _ => {}
    }
    if let Some(p) = program {
        let f = flag(&term);
        if !f.is_empty() {
            cmd.arg(f);
        }
        cmd.arg(p);
    }
    if let Err(e) = spawn(&mut cmd) {
        dialogs::error("Could Not Open Terminal", &e.to_string());
    }
}

pub fn preview(tab: &Rc<Tab>) {
    let Some(item) = tab.selected().into_iter().next() else { return };
    let win = tab.win();
    glib::spawn_future_local(async move {
        let args = (item.target().uri().as_str(), "", true).to_variant();
        let call = async {
            let bus = gio::bus_get_future(gio::BusType::Session).await?;
            bus.call_future(
                Some("org.gnome.NautilusPreviewer"), "/org/gnome/NautilusPreviewer", "org.gnome.NautilusPreviewer2",
                "ShowFile", Some(&args), None, gio::DBusCallFlags::NONE, 5000,
            ).await
        };
        if let (Err(_), Some(w)) = (call.await, win) {
            w.toast("Install “sushi” to preview files with the space bar", false);
        }
    });
}

// ---------------------------------------------------------------- clipboard

const COPIED: &str = "x-special/gnome-copied-files";

thread_local! {
    static CUT: RefCell<HashSet<String>> = RefCell::default();
}

pub fn is_cut(f: &gio::File) -> bool {
    CUT.with_borrow(|c| !c.is_empty() && c.contains(f.uri().as_str()))
}

pub fn mark_cut(uris: HashSet<String>) {
    CUT.replace(uris);
    for tab in Win::all_tabs() {
        for i in tab.items() {
            let cut = is_cut(i.file());
            if i.imp().cut.replace(cut) != cut {
                i.changed();
            }
        }
    }
}

pub fn copy(tab: &Tab, cut: bool) {
    let files = tab.selected_files();
    if files.is_empty() {
        return;
    }
    let uris: Vec<String> = files.iter().map(|f| f.uri().into()).collect();
    let text = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    let mut providers = vec![
        gdk::ContentProvider::for_bytes(COPIED, &glib::Bytes::from_owned(text.into_bytes())),
        gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()),
    ];
    if cut {
        providers.push(gdk::ContentProvider::for_bytes("application/x-kde-cutselection", &glib::Bytes::from_static(b"1")));
    }
    let _ = tab.widget.clipboard().set_content(Some(&gdk::ContentProvider::new_union(&providers)));
    mark_cut(if cut { uris.into_iter().collect() } else { HashSet::new() });
}

fn can_paste() -> bool {
    let Some(d) = gdk::Display::default() else { return false };
    let f = d.clipboard().formats();
    f.contains_type(gdk::FileList::static_type()) || f.contain_mime_type(COPIED) || f.contain_mime_type("text/uri-list")
        || f.contains_type(gdk::Texture::static_type()) || f.contain_mime_type("image/png")
}

async fn read_bytes(clip: &gdk::Clipboard, mime: &str) -> Option<String> {
    let (stream, _) = clip.read_future(&[mime], glib::Priority::DEFAULT).await.ok()?;
    let out = gio::MemoryOutputStream::new_resizable();
    let flags = gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
    out.splice_future(&stream, flags, glib::Priority::DEFAULT).await.ok()?;
    String::from_utf8(out.steal_as_bytes().to_vec()).ok()
}

pub fn paste(tab: &Rc<Tab>, dest: gio::File, link: bool) {
    if is_virtual(&dest) || !tab.writable.get() && dest.equal(&*tab.location.borrow()) {
        if let Some(w) = tab.win() {
            w.toast("Files can't be pasted here", false);
        }
        return;
    }
    let clip = tab.widget.clipboard();
    let tab = tab.clone();
    glib::spawn_future_local(async move {
        let formats = clip.formats();
        let (mut cut, mut files) = (false, Vec::new());
        if formats.contain_mime_type(COPIED)
            && let Some(text) = read_bytes(&clip, COPIED).await
        {
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            cut = lines.next() == Some("cut");
            files = lines.map(gio::File::for_uri).collect();
        }
        if files.is_empty()
            && let Ok(v) = clip.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT).await
            && let Ok(list) = v.get::<gdk::FileList>()
        {
            files = list.files();
            cut = formats.contain_mime_type("application/x-kde-cutselection")
                && read_bytes(&clip, "application/x-kde-cutselection").await.is_some_and(|s| s.starts_with('1'));
        }
        if files.is_empty() {
            if let Ok(Some(t)) = clip.read_texture_future().await {
                paste_image(&tab, &t, &dest);
            }
            return;
        }
        let kind = if link { Kind::Link } else if cut { Kind::Move } else { Kind::Copy };
        if kind == Kind::Move {
            // A cut can only be pasted once.
            let _ = clip.set_content(None::<&gdk::ContentProvider>);
            mark_cut(HashSet::new());
        }
        ops::run(Op::into_dir(kind, &files, &dest), move |new| tab.select_files(&new));
    });
}

fn paste_image(tab: &Rc<Tab>, texture: &gdk::Texture, dest: &gio::File) {
    let mut file = dest.child("Pasted image.png");
    let mut n = 0;
    while exists(&file) {
        n += 1;
        file = dest.child(copy_name("Pasted image.png", false, n));
    }
    let bytes = texture.save_to_png_bytes();
    let tab = tab.clone();
    glib::spawn_future_local(async move {
        let r = file.replace_contents_future(bytes, None, false, gio::FileCreateFlags::NONE).await;
        match r {
            Ok(_) => tab.select_files(&[file]),
            Err((_, e)) => dialogs::error("Could Not Paste Image", e.message()),
        }
    });
}

// ---------------------------------------------------------------- file commands

fn quoted(items: &[FileItem]) -> String {
    match items {
        [one] => format!("“{}”", one.name()),
        many => format!("{} items", many.len()),
    }
}

pub fn trash(tab: &Rc<Tab>) {
    let items = tab.selected();
    if items.is_empty() {
        return;
    }
    if items.iter().any(|i| i.in_trash()) {
        return delete(tab);
    }
    let text = format!("{} moved to trash", quoted(&items));
    let win = tab.win();
    ops::run(Op::on(Kind::Trash, items.iter().map(|i| i.target())), move |_| {
        if let Some(w) = win.filter(|_| ops::undo_label().as_deref() == Some("Move to Trash")) {
            w.toast(&text, true);
        }
        // Virtual folders aren't watched.
        refresh_virtual();
    });
}

pub fn delete(tab: &Rc<Tab>) {
    let (items, Some(win)) = (tab.selected(), tab.win()) else { return };
    if items.is_empty() {
        return;
    }
    let files: Vec<_> = items.iter().map(|i| if i.in_trash() { i.file().clone() } else { i.target() }).collect();
    let title = format!("Permanently Delete {}?", quoted(&items));
    dialogs::confirm(&win.window, &title, "Permanently deleted items can not be restored.", "_Delete", true, move || {
        ops::run(Op::on(Kind::Delete, files), |_| refresh_virtual());
    });
}

pub fn restore(tab: &Rc<Tab>) {
    let files: Vec<_> = tab.selected().iter().filter(|i| i.in_trash()).map(|i| i.file().clone()).collect();
    ops::run(Op::on(Kind::Restore, files), |_| {});
}

pub fn empty_trash(w: &impl IsA<gtk::Widget>) {
    dialogs::confirm(w, "Empty Trash?", "All items in the trash will be permanently deleted.", "Empty _Trash", true, || {
        glib::spawn_future_local(async {
            let trash = gio::File::for_uri("trash:///");
            let list = gio::spawn_blocking(move || {
                let list = trash.enumerate_children("standard::name", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE)?;
                Ok::<_, glib::Error>(list.flatten().map(|i| trash.child(i.name())).collect::<Vec<_>>())
            });
            match list.await {
                Ok(Ok(files)) => ops::run(Op::on(Kind::Delete, files), |_| {}),
                Ok(Err(e)) => dialogs::error("Could Not Empty Trash", e.message()),
                Err(_) => {}
            }
        });
    });
}

pub fn rename(tab: &Rc<Tab>) {
    match &tab.selected()[..] {
        [] => {}
        [one] => dialogs::rename(tab, one),
        many => dialogs::batch_rename(tab, many.to_vec()),
    }
}

pub fn new_folder(tab: &Rc<Tab>, with_selection: bool) {
    if !tab.writable.get() || is_virtual(&tab.location.borrow()) {
        return;
    }
    let files = if with_selection { tab.selected_files() } else { Vec::new() };
    let (dir, tab) = (tab.location.borrow().clone(), tab.clone());
    let Some(win) = tab.win() else { return };
    dialogs::new_folder(&win.window, dir.clone(), move |name| {
        let folder = dir.child(name);
        ops::run(Op::on(Kind::NewFolder, [folder.clone()]), move |new| {
            if !new.is_empty() {
                ops::run(Op::into_dir(Kind::Move, &files, &folder), |_| {});
            }
            tab.select_files(&new);
        });
    });
}

pub fn new_document(tab: &Rc<Tab>, template: &str) {
    let template = gio::File::for_uri(template);
    let Some(name) = template.basename() else { return };
    let (stem, ext) = { let n = name.to_string_lossy().into_owned(); let (a, b) = split_ext(&n); (a.to_string(), b.to_string()) };
    let dir = tab.location.borrow().clone();
    let mut target = dir.child(&name);
    let mut n = 1;
    while exists(&target) {
        n += 1;
        target = dir.child(format!("{stem} {n}{ext}"));
    }
    let tab = tab.clone();
    ops::run(Op::pairs(Kind::Copy, [(template, target)]), move |new| tab.select_files(&new));
}

pub fn to_folder(tab: &Rc<Tab>, kind: Kind) {
    let files = tab.selected_files();
    let title = if kind == Kind::Move { "Select Move Destination" } else { "Select Copy Destination" };
    pick_folder(tab, title, move |dest| ops::run(Op::into_dir(kind, &files, &dest), |_| {}));
}

fn pick_folder(tab: &Tab, title: &str, f: impl FnOnce(gio::File) + 'static) {
    let d = gtk::FileDialog::builder().title(title).accept_label("_Select").modal(true).build();
    let here = tab.location.borrow().clone();
    if !is_virtual(&here) {
        d.set_initial_folder(Some(&here));
    }
    let win = tab.win().map(|w| w.window.clone());
    glib::spawn_future_local(async move {
        if let Ok(dest) = d.select_folder_future(win.as_ref()).await {
            f(dest);
        }
    });
}

pub fn extract(tab: &Rc<Tab>, items: &[FileItem], dest: Option<gio::File>) {
    for i in items {
        let file = i.target();
        let Some(dir) = dest.clone().or_else(|| file.parent()) else { continue };
        let tab = tab.clone();
        archive::extract(file, dir, move |new| tab.select_files(&new));
    }
}

pub fn extract_to(tab: &Rc<Tab>) {
    let (items, t) = (tab.selected(), tab.clone());
    pick_folder(tab, "Select Extract Destination", move |dest| extract(&t, &items, Some(dest)));
}

pub fn set_starred(tab: &Tab, items: &[FileItem], on: bool) {
    starred::set(&items.iter().map(|i| i.target().uri().into()).collect::<Vec<_>>(), on);
    items.iter().for_each(FileItem::changed);
    let _ = tab;
    refresh_virtual();
}

/// Starred has no file system behind it to report changes.
pub fn refresh_virtual() {
    for t in Win::all_tabs() {
        if t.location.borrow().has_uri_scheme("starred") {
            t.reload();
        }
    }
}

pub fn refresh_all() {
    for t in Win::all_tabs() {
        t.items().for_each(|i| i.changed());
    }
    refresh_virtual();
}

pub fn run_script(tab: &Tab, uri: &str) {
    let Some(script) = gio::File::for_uri(uri).path() else { return };
    let files = tab.selected_files();
    let here = tab.location.borrow().clone();
    let join = |f: &dyn Fn(&gio::File) -> Option<String>| files.iter().filter_map(f).map(|s| s + "\n").collect::<String>();
    let mut cmd = Command::new(script);
    cmd.args(files.iter().filter_map(|f| if here.is_native() { here.relative_path(f).or_else(|| f.path()) } else { f.path() }))
        .env("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS", join(&|f| f.path().map(|p| p.display().to_string())))
        .env("NAUTILUS_SCRIPT_SELECTED_URIS", join(&|f| Some(f.uri().into())))
        .env("NAUTILUS_SCRIPT_CURRENT_URI", here.uri().as_str());
    if let Some(p) = here.path() {
        cmd.current_dir(p);
    }
    if let Err(e) = spawn(&mut cmd) {
        dialogs::error("Could Not Run Script", &e.to_string());
    }
}

/// Runs a selection command by name. False when it's not one of ours.
pub fn command(tab: &Rc<Tab>, win: &Rc<Win>, name: &str) {
    let items = tab.selected();
    let one = (items.len() == 1).then(|| items[0].clone());
    let here = tab.location.borrow().clone();
    match name {
        "open" => open(tab, items, Where::Here),
        "open-tab" => open(tab, items, Where::Tab),
        "open-window" => open(tab, items, Where::Window),
        "open-with" if !items.is_empty() => dialogs::open_with(&win.window, items),
        "open-folder-with" => {
            if let Ok(i) = FileItem::query(&here) {
                dialogs::open_with(&win.window, vec![i]);
            }
        }
        "open-item-location" => {
            if let Some(i) = one
                && let Some(p) = i.target().parent()
            {
                win.show_items(p, &[i.target()]);
            }
        }
        "run" => {
            if let Some(p) = one.and_then(|i| i.target().path()) {
                terminal(p.parent().map_or(PathBuf::from("/"), Into::into), Some(p));
            }
        }
        "terminal" => {
            if let Some(p) = here.path() {
                terminal(p, None);
            }
        }
        "terminal-selected" => {
            if let Some(p) = one.and_then(|i| i.target().path()) {
                terminal(p, None);
            }
        }
        "scripts-folder" => win.open(gio::File::for_path(scripts_dir()), Where::Here),
        "context-menu" => {
            let anchor = items.first().and_then(|i| tab.cell(i));
            let menu = selection_menu(tab);
            match anchor {
                Some(c) => popup(tab, &menu, &c, c.width() as f64 / 2.0, c.height() as f64 / 2.0),
                None => popup(tab, &menu, tab.widget.upcast_ref(), 24.0, 24.0),
            }
        }
        "new-folder" => new_folder(tab, false),
        "new-folder-with-selection" => new_folder(tab, true),
        "cut" if !is_virtual(&here) => copy(tab, true),
        "copy" => copy(tab, false),
        "paste" => paste(tab, here, false),
        "paste-link" => paste(tab, here, true),
        "paste-into" => {
            if let Some(i) = one.filter(|i| i.is_dir()) {
                paste(tab, i.target(), false);
            }
        }
        "move-to" => to_folder(tab, Kind::Move),
        "copy-to" => to_folder(tab, Kind::Copy),
        "rename" if !here.has_uri_scheme("trash") => rename(tab),
        "link" if !is_virtual(&here) => {
            let t = tab.clone();
            ops::run(Op::into_dir(Kind::Link, &tab.selected_files(), &here), move |new| t.select_files(&new));
        }
        "compress" => dialogs::compress(tab, items),
        "extract" => extract(tab, &items, None),
        "extract-to" => extract_to(tab),
        "trash" => trash(tab),
        "delete" => delete(tab),
        "restore" => restore(tab),
        "empty-trash" => empty_trash(&win.window),
        "remove-recent" => {
            let r = gtk::RecentManager::default();
            items.iter().for_each(|i| drop(r.remove_item(&i.target().uri())));
        }
        "star" => {
            let on = !items.iter().all(|i| i.starred());
            set_starred(tab, &items, on);
        }
        "star-folder" => starred::set(&[here.uri().into()], !starred::contains(&here.uri())),
        "properties" if !items.is_empty() => properties::show(&win.window, items),
        "properties" | "folder-properties" => {
            if let Some(i) = FileItem::query(&here).ok().filter(|_| !is_virtual(&here)) {
                properties::show(&win.window, vec![i]);
            }
        }
        "email" => {
            let mut c = Command::new("xdg-email");
            for p in tab.selected_files().iter().filter_map(|f| f.path()) {
                c.arg("--attach").arg(p);
            }
            if let Err(e) = spawn(&mut c) {
                dialogs::error("Could Not Compose Email", &e.to_string());
            }
        }
        "wallpaper" => {
            let schema = gio::SettingsSchemaSource::default().and_then(|s| s.lookup("org.gnome.desktop.background", true));
            if let (Some(i), Some(_)) = (one, schema) {
                let s = gio::Settings::new("org.gnome.desktop.background");
                let uri = i.target().uri();
                let _ = s.set_string("picture-uri", &uri).and_then(|_| s.set_string("picture-uri-dark", &uri));
                win.toast("Background changed", false);
            }
        }
        "select-all" => drop(tab.selection.select_all()),
        "invert-selection" => tab.invert_selection(),
        "select-matching" => {
            let t = tab.clone();
            dialogs::select_matching(&win.window, move |p| t.select_matching(p));
        }
        "copy-location" => {
            let text = here.path().map_or(here.uri().to_string(), |p| p.display().to_string());
            tab.widget.clipboard().set_text(&text);
        }
        "bookmark" if !is_virtual(&here) => places::add_bookmark(&here),
        "unbookmark" => places::remove_bookmark(&here),
        "reload" => tab.reload(),
        "stop" => tab.stop(),
        "back" => tab.travel(-1),
        "forward" => tab.travel(1),
        "up" => tab.up(),
        "home" => tab.go(gio::File::for_path(glib::home_dir())),
        _ => {}
    }
}
