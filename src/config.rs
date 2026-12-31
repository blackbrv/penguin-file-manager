//! Preferences (one key file) and theming.
use crate::APP_DIR;
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{cell::RefCell, path::PathBuf};

const GROUP: &str = "Preferences";

/// Every key and its default. Reading a key that isn't here is a bug.
const DEFAULTS: &[(&str, &str)] = &[
    // Appearance
    ("color-scheme", "system"),
    ("palette", "Default"),
    ("accent", "system"),
    ("density", "normal"),
    ("button-style", "default"),
    ("button-side", "system"),
    // File names in `buttons_dir()`, empty for the style's own look
    ("button-minimize", ""),
    ("button-maximize", ""),
    ("button-close", ""),
    ("sidebar-side", "left"),
    ("show-recent", "true"),
    ("show-starred", "true"),
    ("show-desktop", "true"),
    ("show-network", "true"),
    // Behaviour
    ("folders-first", "false"),
    ("tree-view", "false"),
    ("click-policy", "double"),
    ("show-create-link", "false"),
    ("show-delete-permanently", "false"),
    ("search-recursive", "local"),
    ("search-contents", "false"),
    ("thumbnails", "local"),
    ("counts", "local"),
    ("date-format", "simple"),
    // View state
    ("view", "grid"),
    ("grid-zoom", "2"),
    ("list-zoom", "0"),
    ("sort-by", "name"),
    ("sort-reverse", "false"),
    ("show-hidden", "false"),
    ("columns", "size,modified,star"),
    ("captions", "none,none,none"),
    ("servers", ""),
    ("width", "890"),
    ("height", "550"),
    ("maximized", "false"),
];

type Listener = Box<dyn Fn(&str)>;

thread_local! {
    static KEYS: RefCell<glib::KeyFile> = RefCell::new({
        let k = glib::KeyFile::new();
        let _ = k.load_from_file(dir().join("settings.ini"), glib::KeyFileFlags::NONE);
        k
    });
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static CSS: gtk::CssProvider = gtk::CssProvider::new();
    static USER_CSS: (gtk::CssProvider, RefCell<Option<gio::FileMonitor>>) = (gtk::CssProvider::new(), RefCell::new(None));
}

pub fn dir() -> PathBuf {
    glib::user_config_dir().join(APP_DIR)
}

pub fn get(key: &str) -> String {
    KEYS.with_borrow(|k| k.string(GROUP, key).map(|s| s.to_string())).unwrap_or_else(|_| {
        DEFAULTS.iter().find(|(k, _)| *k == key).unwrap_or_else(|| panic!("unknown setting {key}")).1.to_string()
    })
}

pub fn flag(key: &str) -> bool {
    get(key) == "true"
}

pub fn int(key: &str) -> i32 {
    get(key).parse().unwrap_or(0)
}

pub fn list(key: &str) -> Vec<String> {
    get(key).split(',').filter(|s| !s.is_empty()).map(String::from).collect()
}

pub fn set(key: &str, value: impl ToString) {
    let value = value.to_string();
    if get(key) == value {
        return;
    }
    KEYS.with_borrow(|k| {
        k.set_string(GROUP, key, &value);
        let _ = std::fs::create_dir_all(dir());
        if let Err(e) = k.save_to_file(dir().join("settings.ini")) {
            glib::g_warning!("penguin", "Could not save preferences: {e}");
        }
    });
    LISTENERS.with_borrow(|l| l.iter().for_each(|f| f(key)));
}

/// Listeners live as long as the process. They must not register more listeners.
pub fn on_change(f: impl Fn(&str) + 'static) {
    LISTENERS.with_borrow_mut(|l| l.push(Box::new(f)));
}

/// Applies a "never / local / always" setting to a file.
pub fn allows(key: &str, file: &gio::File) -> bool {
    match get(key).as_str() {
        "always" => true,
        "never" => false,
        _ => file.is_native(),
    }
}

// ---------------------------------------------------------------- theming

pub const ACCENTS: &[(&str, &str)] = &[
    ("Blue", "#3584e4"),
    ("Teal", "#2190a4"),
    ("Green", "#3a944a"),
    ("Yellow", "#c88800"),
    ("Orange", "#ed5b00"),
    ("Red", "#e62d42"),
    ("Pink", "#d56199"),
    ("Purple", "#9141ac"),
    ("Slate", "#6f8396"),
];

/// window, view, sidebar, foreground, accent
pub type Colors = [&'static str; 5];
/// Name, light colours, dark colours. The first is libadwaita's own look, so its colours are only for the preview.
pub const PALETTES: &[(&str, Colors, Colors)] = &[
    ("Default", ["#fafafb", "#ffffff", "#ebebed", "#333338", "#3584e4"], ["#222226", "#1d1d20", "#2e2e32", "#ffffff", "#3584e4"]),
    ("Nord", ["#eceff4", "#f8f9fb", "#e5e9f0", "#2e3440", "#5e81ac"], ["#2e3440", "#2b303b", "#3b4252", "#eceff4", "#5e81ac"]),
    ("Catppuccin", ["#eff1f5", "#f7f8fa", "#e6e9ef", "#4c4f69", "#8839ef"], ["#1e1e2e", "#181825", "#28283d", "#cdd6f4", "#8a5fd0"]),
    ("Dracula", ["#f5f3fb", "#ffffff", "#e9e5f5", "#282a36", "#7c4dcc"], ["#282a36", "#21222c", "#343746", "#f8f8f2", "#8b62d0"]),
    ("Gruvbox", ["#fbf1c7", "#fdf6d8", "#ebdbb2", "#3c3836", "#af3a03"], ["#282828", "#1d2021", "#32302f", "#ebdbb2", "#b8570f"]),
    ("Tokyo Night", ["#e6e7ed", "#f2f3f7", "#d9dbe5", "#343b58", "#2e63c7"], ["#1a1b26", "#16161e", "#24283b", "#c0caf5", "#4a6fd0"]),
    ("Rosé Pine", ["#faf4ed", "#fffaf3", "#f2e9e1", "#4a4566", "#a0527a"], ["#191724", "#1f1d2e", "#26233a", "#e0def4", "#b4577a"]),
    ("Everforest", ["#f3ead3", "#fdf6e3", "#e9e1c8", "#4b565c", "#5a7d1a"], ["#2d353b", "#272e33", "#374145", "#d3c6aa", "#5f8558"]),
    ("Solarized", ["#eee8d5", "#fdf6e3", "#e6dfc9", "#40565e", "#2075b0"], ["#002b36", "#00242e", "#073642", "#c5cfcf", "#2176b0"]),
    ("One", ["#f0f0f1", "#fafafa", "#e5e5e6", "#383a42", "#3a68d8"], ["#282c34", "#21252b", "#2f343e", "#d0d5de", "#3f7fc4"]),
    ("Monokai", ["#f8f5ee", "#fffdf7", "#ede8dc", "#2d2a2e", "#c4265e"], ["#2d2a2e", "#221f22", "#3a373b", "#fcfcfa", "#c94570"]),
    ("Kanagawa", ["#f2ecbc", "#f7f2d0", "#e7dba0", "#43436c", "#4d699b"], ["#1f1f28", "#181820", "#2a2a37", "#dcd7ba", "#5570a8"]),
    ("GitHub", ["#f6f8fa", "#ffffff", "#eaeef2", "#1f2328", "#0969da"], ["#161b22", "#0d1117", "#21262d", "#e6edf3", "#2f6fd6"]),
    ("Ayu", ["#f3f4f5", "#fcfcfc", "#e8eaed", "#4a5059", "#b85c00"], ["#1f2430", "#1a1f29", "#272d38", "#d6d2c4", "#b06a1c"]),
    ("Material", ["#eceff1", "#fafafa", "#e0e6e9", "#263238", "#00796b"], ["#263238", "#1f292e", "#2f3d44", "#eeffff", "#00897b"]),
    ("Synthwave", ["#f7effa", "#fffaff", "#ecdff2", "#34294f", "#c2268f"], ["#262335", "#1e1a2b", "#34294f", "#f4eefc", "#c72e98"]),
    ("Ocean", ["#e8f1f8", "#f7fbfe", "#d9e7f2", "#16324a", "#0b74b5"], ["#0f1c2e", "#0b1624", "#172a42", "#d6e6f5", "#1c78c0"]),
    ("Forest", ["#edf3ea", "#f9fcf7", "#dfe9da", "#22371f", "#3a7d34"], ["#16211a", "#111a14", "#1f2e24", "#dbe8dc", "#3c8246"]),
    ("Coffee", ["#f3ebe2", "#fcf8f3", "#e8dbcd", "#3e2c20", "#8f5526"], ["#241c17", "#1c1612", "#32271f", "#eadfd3", "#9c6233"]),
    ("Rose", ["#fceef1", "#fff9fa", "#f6dfe5", "#4a2430", "#c2345f"], ["#271a1f", "#1f1418", "#35242b", "#f5e1e7", "#c4486d"]),
    ("Black", ["#ffffff", "#ffffff", "#f2f2f2", "#000000", "#3584e4"], ["#000000", "#000000", "#0f0f0f", "#ffffff", "#3584e4"]),
];

fn theme_css(palette: &str, accent: &str, dark: bool) -> String {
    let mut vars: Vec<(&str, String)> = Vec::new();
    let colors = PALETTES.iter().find(|p| p.0 == palette).filter(|p| p.0 != "Default").map(|p| if dark { p.2 } else { p.1 });
    if let Some([window, view, sidebar, fg, _]) = colors {
        for (names, value) in [
            (&["window_bg_color", "dialog_bg_color", "overview_bg_color"][..], window),
            (&["view_bg_color", "headerbar_bg_color"][..], view),
            (&["sidebar_bg_color", "popover_bg_color", "sidebar_backdrop_color", "secondary_sidebar_bg_color"][..], sidebar),
            (&["window_fg_color", "view_fg_color", "headerbar_fg_color", "sidebar_fg_color", "popover_fg_color", "dialog_fg_color"][..], fg),
        ] {
            vars.extend(names.iter().map(|n| (*n, value.to_string())));
        }
    }
    let accent = if gdk::RGBA::parse(accent).is_ok() {
        Some(accent)
    } else {
        colors.map(|c| c[4])
    };
    if let Some(a) = accent {
        vars.push(("accent_bg_color", a.to_string()));
        vars.push(("accent_fg_color", "#ffffff".into()));
        // GTK < 4.16 has no color-mix(), so shade the standalone colour here.
        let c = gdk::RGBA::parse(a).unwrap();
        let (target, mix) = if dark { (1.0, 0.35) } else { (0.0, 0.2) };
        let f = |v: f32| v + (target - v) * mix;
        vars.push(("accent_color", gdk::RGBA::new(f(c.red()), f(c.green()), f(c.blue()), 1.0).to_string()));
    }
    let mut css = String::new();
    for (n, v) in &vars {
        css += &format!("@define-color {n} {v};\n");
    }
    if gtk::minor_version() >= 16 && !vars.is_empty() {
        css += ":root {\n";
        for (n, v) in &vars {
            css += &format!("  --{}: {v};\n", n.replace('_', "-"));
        }
        css += "}\n";
    }
    if accent.is_some() {
        // Selections are neutral in the default look; a chosen colour should show.
        css += "\
.files-grid > child:selected, .files-list > listview > row:selected, .navigation-sidebar > row:selected { background-color: alpha(@accent_bg_color, .3); }
.files-grid > child:selected:hover, .files-list > listview > row:selected:hover, .navigation-sidebar > row:selected:hover { background-color: alpha(@accent_bg_color, .4); }
";
    }
    css
}

/// Themes installed as ~/.config/gtk-4.0/gtk.css outrank everything an app sets, which would leave
/// our own themes without effect. GTK has no switch for that file and doesn't hand out its provider,
/// so note every provider made while GTK starts, then drop the one holding that file.
pub mod desktop_css {
    use super::*;
    use glib::{gobject_ffi, translate::*};
    use std::sync::OnceLock;

    static ORIGINAL: OnceLock<Option<unsafe extern "C" fn(*mut gobject_ffi::GObject)>> = OnceLock::new();
    thread_local!(static SEEN: RefCell<Vec<gtk::CssProvider>> = const { RefCell::new(Vec::new()) });

    unsafe extern "C" fn constructed(o: *mut gobject_ffi::GObject) {
        unsafe {
            if let Some(Some(f)) = ORIGINAL.get() {
                f(o);
            }
            SEEN.with_borrow_mut(|s| s.push(from_glib_none(o as *mut gtk::ffi::GtkCssProvider)));
        }
    }

    fn class() -> *mut gobject_ffi::GObjectClass {
        // Never unreferenced: the class has to outlive the hook.
        unsafe { gobject_ffi::g_type_class_ref(gtk::ffi::gtk_css_provider_get_type()) as *mut _ }
    }

    fn path() -> PathBuf {
        glib::user_config_dir().join("gtk-4.0/gtk.css")
    }

    /// Call before GTK starts.
    pub fn watch() {
        if path().is_file() {
            unsafe {
                let c = class();
                let _ = ORIGINAL.set((*c).constructed);
                (*c).constructed = Some(constructed);
            }
        }
    }

    /// Call once GTK has started.
    pub fn remove(display: &gdk::Display) {
        let Some(original) = ORIGINAL.get() else { return };
        unsafe { (*class()).constructed = *original };
        let file = gtk::CssProvider::new();
        file.load_from_path(path());
        let css = file.to_str();
        for p in SEEN.take().iter().filter(|p| p.to_str() == css) {
            gtk::style_context_remove_provider_for_display(display, p);
        }
    }
}

pub fn apply_theme() {
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match get("color-scheme").as_str() {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    });
    let mut css = theme_css(&get("palette"), &get("accent"), sm.is_dark());
    css += button_style(&get("button-style"));
    for name in BUTTONS {
        // A missing picture must not leave an invisible button.
        if let Some(file) = button_picture(name).filter(|f| f.is_file()) {
            css += &picture_css(name, &gio::File::for_path(file).uri());
        }
    }
    CSS.with(|p| p.load_from_string(&css));
    if let Some(s) = gtk::Settings::default() {
        match get("button-side").as_str() {
            "left" => s.set_gtk_decoration_layout(Some("close,minimize,maximize:")),
            "right" => s.set_gtk_decoration_layout(Some(":minimize,maximize,close")),
            _ => s.reset_property("gtk-decoration-layout"),
        }
    }
}

// ---------------------------------------------------------------- window buttons

pub const BUTTONS: [&str; 3] = ["minimize", "maximize", "close"];
/// Twice the size it's shown at: sharp on 2x screens, and halves cleanly on others.
const PICTURE_SIZE: i32 = 48;

fn button_style(style: &str) -> &'static str {
    match style {
        "lights" => "\
windowcontrols > button { min-width: 20px; padding-left: 2px; padding-right: 2px; }
windowcontrols > button > image { -gtk-icon-size: 10px; padding: 2px; color: transparent; box-shadow: none; }
windowcontrols:hover > button > image { color: rgba(0,0,0,.65); }
windowcontrols > button.close > image { background: #ff5f57; }
windowcontrols > button.minimize > image { background: #febc2e; }
windowcontrols > button.maximize > image { background: #28c840; }
",
        "square" => "windowcontrols > button > image { border-radius: 5px; }\n",
        "flat" => "\
windowcontrols > button:not(:hover) > image { background: none; box-shadow: none; }
windowcontrols > button.close:hover > image { background: #e01b24; color: white; }
",
        "accent" => "\
windowcontrols > button > image { background: @accent_bg_color; color: @accent_fg_color; }
windowcontrols > button:hover > image { filter: brightness(1.15); }
",
        _ => "",
    }
}

fn picture_css(name: &str, uri: &str) -> String {
    let b = format!("windowcontrols > button.{name}");
    format!("\
{b} > image, {b}:hover > image, windowcontrols:hover > button.{name} > image {{
  background: url(\"{uri}\") center / contain no-repeat; color: transparent; box-shadow: none; border-radius: 0; -gtk-icon-size: 16px; padding: 4px;
}}
{b}:hover > image {{ filter: brightness(1.15); }}
{b}:active > image {{ filter: brightness(.85); }}
")
}

pub fn button_picture(name: &str) -> Option<PathBuf> {
    let file = get(&format!("button-{name}"));
    (!file.is_empty()).then(|| dir().join("buttons").join(file))
}

/// Uses any picture for a window button, or with `None` goes back to the style's own.
/// It's stored as a small PNG: GTK reads those without a loader, and they keep transparency.
pub fn set_button_picture(name: &str, source: Option<&std::path::Path>) -> Result<(), glib::Error> {
    let old = button_picture(name);
    let mut file = String::new();
    if let Some(source) = source {
        let picture = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(source, PICTURE_SIZE, PICTURE_SIZE, true)?;
        // A new name each time, so the change is noticed.
        file = format!("{name}-{}.png", glib::real_time());
        let folder = dir().join("buttons");
        std::fs::create_dir_all(&folder).map_err(|e| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string()))?;
        picture.savev(folder.join(&file), "png", &[("compression", "9")])?;
    }
    set(&format!("button-{name}"), file);
    if let Some(old) = old {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

pub fn user_css_path() -> PathBuf {
    dir().join("style.css")
}

pub fn init_theme(display: &gdk::Display) {
    desktop_css::remove(display);
    CSS.with(|p| gtk::style_context_add_provider_for_display(display, p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1));
    apply_theme();
    adw::StyleManager::default().connect_dark_notify(|_| apply_theme());
    on_change(|key| {
        if matches!(key, "color-scheme" | "palette" | "accent") || key.starts_with("button-") {
            apply_theme();
        }
    });
    USER_CSS.with(|(p, monitor)| {
        gtk::style_context_add_provider_for_display(display, p, gtk::STYLE_PROVIDER_PRIORITY_USER);
        let file = gio::File::for_path(user_css_path());
        if file.query_exists(gio::Cancellable::NONE) {
            p.load_from_path(user_css_path());
        }
        if let Ok(m) = file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
            m.connect_changed(|_, _, _, event| {
                use gio::FileMonitorEvent::*;
                if matches!(event, ChangesDoneHint | Created | Deleted) {
                    USER_CSS.with(|(p, _)| match event {
                        Deleted => p.load_from_string(""),
                        _ => p.load_from_path(user_css_path()),
                    });
                }
            });
            monitor.replace(Some(m));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_css_values() {
        assert_eq!(theme_css("Default", "system", true), "");
        let css = theme_css("Nord", "system", true);
        assert!(css.contains("@define-color window_bg_color #2e3440;"));
        assert!(css.contains("@define-color accent_bg_color #5e81ac;"));
        // An explicit accent wins over the palette's.
        assert!(theme_css("Nord", "#ff0000", false).contains("accent_bg_color #ff0000"));
    }

    #[test]
    fn button_pictures_shrink() {
        let source = std::env::temp_dir().join(format!("penguin-button-{}.svg", std::process::id()));
        std::fs::write(&source, r#"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="400"><rect width="800" height="400"/></svg>"#).unwrap();
        let p = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(&source, PICTURE_SIZE, PICTURE_SIZE, true);
        std::fs::remove_file(&source).unwrap();
        let p = p.unwrap();
        assert_eq!((p.width(), p.height()), (48, 24));
    }

    #[test]
    fn palettes_are_readable() {
        let light = |c: &str| {
            let c = gdk::RGBA::parse(c).unwrap();
            let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * f(c.red()) + 0.7152 * f(c.green()) + 0.0722 * f(c.blue()) + 0.05
        };
        let contrast = |a, b| (light(a) / light(b)).max(light(b) / light(a));
        for (name, l, d) in PALETTES {
            for [window, view, sidebar, fg, accent] in [l, d] {
                for bg in [window, view, sidebar] {
                    assert!(contrast(fg, bg) >= 4.5, "{name}: {fg} on {bg}");
                }
                assert!(contrast("#ffffff", accent) >= 3.5, "{name}: white on {accent}");
            }
        }
    }
}
