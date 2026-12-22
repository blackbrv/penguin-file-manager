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
type Colors = [&'static str; 5];
pub const PALETTES: &[(&str, Option<(Colors, Colors)>)] = &[
    ("Default", None),
    ("Nord", Some((
        ["#eceff4", "#f8f9fb", "#e5e9f0", "#2e3440", "#5e81ac"],
        ["#2e3440", "#2b303b", "#3b4252", "#eceff4", "#5e81ac"],
    ))),
    ("Catppuccin", Some((
        ["#eff1f5", "#f7f8fa", "#e6e9ef", "#4c4f69", "#8839ef"],
        ["#1e1e2e", "#181825", "#28283d", "#cdd6f4", "#8a5fd0"],
    ))),
    ("Gruvbox", Some((
        ["#fbf1c7", "#fdf6d8", "#ebdbb2", "#3c3836", "#af3a03"],
        ["#282828", "#1d2021", "#32302f", "#ebdbb2", "#b8570f"],
    ))),
    ("Dracula", Some((
        ["#f5f3fb", "#ffffff", "#e9e5f5", "#282a36", "#7c4dcc"],
        ["#282a36", "#21222c", "#343746", "#f8f8f2", "#8b62d0"],
    ))),
    ("Black", Some((
        ["#ffffff", "#ffffff", "#f2f2f2", "#000000", "#3584e4"],
        ["#000000", "#000000", "#0f0f0f", "#ffffff", "#3584e4"],
    ))),
];

fn theme_css(palette: &str, accent: &str, dark: bool) -> String {
    let mut vars: Vec<(&str, String)> = Vec::new();
    let colors = PALETTES.iter().find(|p| p.0 == palette).and_then(|p| p.1);
    if let Some((light, dark_colors)) = colors {
        let [window, view, sidebar, fg, _] = if dark { dark_colors } else { light };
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
        colors.map(|(l, d)| if dark { d[4] } else { l[4] })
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
    css
}

pub fn apply_theme() {
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match get("color-scheme").as_str() {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    });
    CSS.with(|p| p.load_from_string(&theme_css(&get("palette"), &get("accent"), sm.is_dark())));
}

pub fn user_css_path() -> PathBuf {
    dir().join("style.css")
}

pub fn init_theme(display: &gdk::Display) {
    CSS.with(|p| gtk::style_context_add_provider_for_display(display, p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1));
    apply_theme();
    adw::StyleManager::default().connect_dark_notify(|_| apply_theme());
    on_change(|key| {
        if matches!(key, "color-scheme" | "palette" | "accent") {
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
    fn palettes_parse() {
        for (_, c) in PALETTES {
            for v in c.iter().flat_map(|(l, d)| l.iter().chain(d.iter())) {
                assert!(gdk::RGBA::parse(*v).is_ok(), "{v}");
            }
        }
    }
}
