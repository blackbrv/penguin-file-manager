// `drop(..)` marks results that are ignored on purpose, whatever their type.
#![allow(dropping_copy_types)]

mod actions;
mod archive;
mod config;
mod dialogs;
mod file;
mod ops;
mod places;
mod properties;
mod search;
mod starred;
mod thumb;
mod view;
mod window;

use adw::prelude::*;
use gtk::{gio, glib};
use window::Win;

pub const APP_ID: &str = "org.penguin.FileManager";
pub const APP_NAME: &str = "Penguin File Manager";
/// Folder name under ~/.config and ~/.local/share
pub const APP_DIR: &str = "penguin-file-manager";

fn main() -> glib::ExitCode {
    gio::resources_register_include!("app.gresource").expect("bundled resources");
    glib::set_application_name(APP_NAME);
    // libadwaita loads style.css and icons/ from the path matching the application ID.
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE).build();
    let flag = |name: &str, short: u8, text: &str| {
        app.add_main_option(name, glib::Char::from(short), glib::OptionFlags::NONE, glib::OptionArg::None, text, None);
    };
    flag("new-window", b'w', "Always open a new window");
    flag("select", b's', "Select the given files in their folder");
    flag("quit", b'q', "Close all windows");
    flag("version", b'v', "Show the version");
    app.add_main_option(glib::OPTION_REMAINING, glib::Char::from(0), glib::OptionFlags::NONE, glib::OptionArg::FilenameArray, "", Some("[FILE…]"));
    app.connect_handle_local_options(|_, o| {
        if o.contains("version") {
            println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
            return std::ops::ControlFlow::Break(glib::ExitCode::SUCCESS);
        }
        std::ops::ControlFlow::Continue(())
    });
    app.connect_startup(|app| {
        // With nobody watching the trash, gvfs lists it wrong after an undo and redo, so watch it for good.
        // On a thread, as the first call may have to start gvfs.
        gio::spawn_blocking(|| {
            let trash = gio::File::for_uri("trash:///");
            std::mem::forget(trash.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE));
        });
        gtk::Window::set_default_icon_name(APP_ID);
        config::init_theme(&gtk::gdk::Display::default().expect("a display"));
        window::watch_settings();
        file_manager_service(app);
    });
    app.connect_command_line(|app, line| {
        let o = line.options_dict();
        if o.contains("quit") {
            app.windows().iter().for_each(|w| w.close());
            return glib::ExitCode::SUCCESS;
        }
        let args = o.lookup_value(glib::OPTION_REMAINING, None).and_then(|v| v.get::<Vec<Vec<u8>>>()).unwrap_or_default();
        let files: Vec<gio::File> = args.into_iter().map(|mut a| {
            use std::os::unix::ffi::OsStringExt;
            while a.last() == Some(&0) {
                a.pop();
            }
            line.create_file_for_arg(std::ffi::OsString::from_vec(a))
        }).collect();
        if o.contains("select") {
            show_items(app, files);
        } else {
            open(app, files, o.contains("new-window"));
        }
        glib::ExitCode::SUCCESS
    });
    config::desktop_css::watch();
    app.run()
}

/// The window most recently used, if any.
fn current(app: &adw::Application) -> Option<std::rc::Rc<Win>> {
    app.active_window().and_then(|w| Win::of(&w))
}

fn open(app: &adw::Application, files: Vec<gio::File>, new_window: bool) {
    let mut files = files.into_iter();
    let mut win = if new_window { None } else { current(app) };
    if win.is_none() {
        let first = files.next().unwrap_or_else(|| gio::File::for_path(glib::home_dir()));
        win = Some(Win::new(app, first));
    }
    let win = win.unwrap();
    for f in files {
        win.add_tab(f, true);
    }
    win.window.present();
}

fn show_items(app: &adw::Application, files: Vec<gio::File>) {
    // One tab per folder.
    let mut dirs: Vec<(gio::File, Vec<gio::File>)> = Vec::new();
    for f in files {
        let Some(p) = f.parent() else { continue };
        match dirs.iter_mut().find(|d| d.0.equal(&p)) {
            Some(d) => d.1.push(f),
            None => dirs.push((p, vec![f])),
        }
    }
    for (dir, files) in dirs {
        let tab = match current(app) {
            Some(w) => {
                w.window.present();
                w.add_tab(dir, true)
            }
            None => Win::new(app, dir).tab(),
        };
        tab.select_files(&files);
    }
}

/// org.freedesktop.FileManager1: "Show in folder" from browsers and other apps.
fn file_manager_service(app: &adw::Application) {
    const XML: &str = "<node><interface name='org.freedesktop.FileManager1'>\
        <method name='ShowFolders'><arg type='as' direction='in'/><arg type='s' direction='in'/></method>\
        <method name='ShowItems'><arg type='as' direction='in'/><arg type='s' direction='in'/></method>\
        <method name='ShowItemProperties'><arg type='as' direction='in'/><arg type='s' direction='in'/></method>\
        </interface></node>";
    let Some(bus) = app.dbus_connection() else { return };
    let info = gio::DBusNodeInfo::for_xml(XML).expect("valid XML");
    let interface = info.lookup_interface("org.freedesktop.FileManager1").unwrap();
    let app = app.downgrade();
    let r = bus.register_object("/org/freedesktop/FileManager1", &interface).method_call(move |_, _, _, _, method, args, call| {
        if let (Some(app), Some((uris, _))) = (app.upgrade(), args.get::<(Vec<String>, String)>()) {
            let files: Vec<_> = uris.iter().map(|u| gio::File::for_uri(u)).collect();
            match method {
                "ShowFolders" => open(&app, files, false),
                "ShowItems" => show_items(&app, files),
                _ => {
                    if current(&app).is_none() {
                        open(&app, Vec::new(), true);
                    }
                    let items: Vec<_> = files.iter().filter_map(|f| file::FileItem::query(f).ok()).collect();
                    if let (Some(w), false) = (current(&app), items.is_empty()) {
                        properties::show(&w.window, items);
                    }
                }
            }
        }
        call.return_value(None);
    }).build();
    if r.is_ok() {
        // Doesn't replace a running file manager; takes over when it exits.
// Asked for directly: the bindings' own_name panics if the bus ever disconnects.
        const QUEUE_IF_TAKEN: u32 = 0;
        let args = ("org.freedesktop.FileManager1", QUEUE_IF_TAKEN).to_variant();
        bus.call(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", Some(&args),
            None, gio::DBusCallFlags::NONE, -1, gio::Cancellable::NONE, |_| {});
    }
}
