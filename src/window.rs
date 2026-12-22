//! The window: header bar, path bar, search, tabs, and progress.
use crate::{
    actions, config, dialogs,
    file::{exists, parse_location, pretty},
    ops,
    places::{self, Places},
    search::{Query, TYPES},
    view::{self, Tab},
};
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::Rc, time::Duration};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Where {
    Here,
    Tab,
    Window,
}

thread_local! {
    static WINDOWS: RefCell<Vec<Rc<Win>>> = const { RefCell::new(Vec::new()) };
    static TABS: RefCell<Vec<Rc<Tab>>> = const { RefCell::new(Vec::new()) };
}

struct ClosedTab {
    back: Vec<gio::File>,
    forward: Vec<gio::File>,
    location: gio::File,
}

pub struct Win {
    pub window: adw::ApplicationWindow,
    pub places: Rc<Places>,
    split: adw::OverlaySplitView,
    tabs: adw::TabView,
    overview: adw::TabOverview,
    toasts: adw::ToastOverlay,
    switcher: gtk::Stack,
    path_box: gtk::Box,
    path_scroll: gtk::ScrolledWindow,
    path_shown: RefCell<String>,
    /// Whose search the entry is showing.
    search_shown: RefCell<glib::WeakRef<gtk::Overlay>>,
    folder_button: gtk::MenuButton,
    location_entry: gtk::Entry,
    search_entry: gtk::SearchEntry,
    search_button: gtk::ToggleButton,
    everywhere: gtk::ToggleButton,
    filter_button: gtk::MenuButton,
    filters: RefCell<Query>,
    view_buttons: [adw::SplitButton; 2],
    progress: gtk::MenuButton,
    progress_bar: gtk::ProgressBar,
    progress_list: gtk::Box,
    progress_rows: RefCell<HashMap<u64, (gtk::Box, gtk::Label, gtk::ProgressBar, gtk::Button)>>,
    network_bar: gtk::Box,
    closed: RefCell<Vec<ClosedTab>>,
    menu_page: RefCell<Option<adw::TabPage>>,
    /// Set while widgets are being updated from state, to ignore the echo.
    syncing: Cell<bool>,
}

fn button(icon: &str, tip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).action_name(action).valign(gtk::Align::Center).build()
}

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;

    /// Lays out one child, asking for unlimited width.
    #[derive(Default)]
    pub struct Greedy;

    #[glib::object_subclass]
    impl ObjectSubclass for Greedy {
        const NAME: &'static str = "PenguinGreedyLayout";
        type Type = super::Greedy;
        type ParentType = gtk::LayoutManager;
    }
    impl ObjectImpl for Greedy {}
    impl LayoutManagerImpl for Greedy {
        fn measure(&self, w: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (min, nat, ..) = w.first_child().map_or((0, 0, -1, -1), |c| c.measure(orientation, for_size));
            (min, if orientation == gtk::Orientation::Horizontal { nat.max(10_000) } else { nat }, -1, -1)
        }
        fn allocate(&self, w: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(c) = w.first_child() {
                c.allocate(width, height, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct Greedy(ObjectSubclass<imp::Greedy>) @extends gtk::LayoutManager;
}

impl Win {
    // ------------------------------------------------------------ lookup

    pub fn all() -> Vec<Rc<Win>> {
        WINDOWS.with_borrow(|w| w.clone())
    }
    pub fn all_tabs() -> Vec<Rc<Tab>> {
        TABS.with_borrow(|t| t.clone())
    }
    pub fn of(w: &impl IsA<gtk::Widget>) -> Option<Rc<Win>> {
        let root = w.root()?;
        WINDOWS.with_borrow(|all| all.iter().find(|w| w.window.upcast_ref::<gtk::Root>() == &root).cloned())
    }
    fn tab_of(page: &adw::TabPage) -> Option<Rc<Tab>> {
        let child = page.child();
        TABS.with_borrow(|t| t.iter().find(|t| *t.widget.upcast_ref::<gtk::Widget>() == child).cloned())
    }
    /// The current tab. Windows never outlive their last one.
    pub fn tab(&self) -> Rc<Tab> {
        self.try_tab().expect("window without tabs")
    }
    fn try_tab(&self) -> Option<Rc<Tab>> {
        self.tabs.selected_page().and_then(|p| Self::tab_of(&p))
    }

    // ------------------------------------------------------------ construction

    pub fn new(app: &adw::Application, location: gio::File) -> Rc<Self> {
        let w = Self::empty(app);
        w.add_tab(location, true);
        w.window.present();
        w
    }

    fn empty(app: &adw::Application) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder().application(app).title(crate::APP_NAME)
            .default_width(config::int("width")).default_height(config::int("height")).maximized(config::flag("maximized"))
            .width_request(360).height_request(294).build();
        let tabs = adw::TabView::new();
        let places = Places::new();

        // Sidebar
        let everywhere = gtk::ToggleButton::builder().icon_name("edit-find-symbolic").tooltip_text("Search Everywhere").build();
        let main_menu = gtk::MenuButton::builder().icon_name("open-menu-symbolic").tooltip_text("Main Menu").primary(false).menu_model(&main_menu()).build();
        let side_bar = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Files", "")).build();
        side_bar.pack_start(&everywhere);
        side_bar.pack_end(&main_menu);
        let side = adw::ToolbarView::builder().content(&places.widget).build();
        side.add_top_bar(&side_bar);
        let progress_bar = gtk::ProgressBar::builder().hexpand(true).valign(gtk::Align::Center).build();
        let progress_label = gtk::Box::new(gtk::Orientation::Vertical, 6);
        progress_label.append(&gtk::Label::builder().label("File Operations").xalign(0.0).build());
        progress_label.append(&progress_bar);
        let progress_list = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(6).margin_bottom(6).margin_start(6).margin_end(6).build();
        let progress = gtk::MenuButton::builder().child(&progress_label).direction(gtk::ArrowType::Up).visible(false)
            .tooltip_text("Show File Operations").popover(&gtk::Popover::builder().child(&progress_list).build()).build();
        progress.add_css_class("flat");
        progress.add_css_class("progress-button");
        side.add_bottom_bar(&progress);

        // Path bar
        let path_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let path_scroll = gtk::ScrolledWindow::builder().child(&path_box).hexpand(true)
            .vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).build();
        let folder_button = gtk::MenuButton::builder().icon_name("view-more-symbolic").tooltip_text("Current Folder Menu").build();
        folder_button.add_css_class("flat");
        folder_button.add_css_class("path-button");
        let pathbar = gtk::Box::builder().valign(gtk::Align::Center).hexpand(true).build();
        pathbar.add_css_class("pathbar");
        pathbar.append(&path_scroll);
        pathbar.append(&folder_button);

        let location_entry = gtk::Entry::builder().hexpand(true).primary_icon_name("folder-symbolic").secondary_icon_name("window-close-symbolic")
            .secondary_icon_tooltip_text("Cancel").build();

        let search_entry = gtk::SearchEntry::builder().hexpand(true).placeholder_text("Search current folder").build();
        let filter_button = gtk::MenuButton::builder().icon_name("funnel-outline-symbolic").tooltip_text("Filter Search Results").build();
        let search_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        search_box.add_css_class("linked");
        search_box.append(&search_entry);
        search_box.append(&filter_button);

        let switcher = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).valign(gtk::Align::Center).hexpand(true).build();
        switcher.add_named(&pathbar, Some("path"));
        switcher.add_named(&location_entry, Some("location"));
        switcher.add_named(&search_box, Some("search"));
        let search_button = gtk::ToggleButton::builder().icon_name("folder-search-symbolic").tooltip_text("Search Current Folder").valign(gtk::Align::Center).build();
        let title = gtk::Box::builder().spacing(6).hexpand(true).build();
        title.append(&switcher);
        title.append(&search_button);
        // Asks for all the room there is, so the header bar doesn't centre it.
        let wide = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        wide.append(&title);
        wide.set_hexpand(false);
        wide.set_layout_manager(Some(glib::Object::new::<Greedy>()));

        // Header and content
        let history = || {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            b.append(&button("go-previous-symbolic", "Back", "win.back"));
            b.append(&button("go-next-symbolic", "Forward", "win.forward"));
            b
        };
        let view_button = || adw::SplitButton::builder().dropdown_tooltip("View Options").action_name("win.toggle-view").valign(gtk::Align::Center).build();
        let (top_history, bottom_history) = (history(), history());
        let view_buttons = [view_button(), view_button()];
        let show_side = gtk::ToggleButton::builder().icon_name("sidebar-show-symbolic").tooltip_text("Show Sidebar").visible(false).build();
        let header = adw::HeaderBar::builder().title_widget(&wide).centering_policy(adw::CenteringPolicy::Loose).build();
        header.pack_start(&show_side);
        header.pack_start(&top_history);
        header.pack_end(&view_buttons[0]);
        let tab_bar = adw::TabBar::builder().view(&tabs).build();
        let bottom = gtk::ActionBar::builder().revealed(false).build();
        bottom.pack_start(&bottom_history);
        bottom.pack_end(&view_buttons[1]);
        bottom.pack_end(&adw::TabButton::builder().view(&tabs).action_name("win.tab-overview").build());
        let network_bar = gtk::Box::builder().spacing(6).margin_top(6).margin_bottom(6).margin_start(12).margin_end(12).visible(false).build();
        let content = adw::ToolbarView::builder().content(&tabs).build();
        content.add_top_bar(&header);
        content.add_top_bar(&tab_bar);
        content.add_bottom_bar(&network_bar);
        content.add_bottom_bar(&bottom);
        content.add_css_class("view");

        let split = adw::OverlaySplitView::builder().sidebar(&side).content(&content).sidebar_width_fraction(0.2)
            .enable_show_gesture(false).enable_hide_gesture(false).build();
        let overview = adw::TabOverview::builder().view(&tabs).child(&split).enable_new_tab(true).build();
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&overview));
        window.set_content(Some(&toasts));
        split.bind_property("show-sidebar", &show_side, "active").bidirectional().sync_create().build();

        // Narrow windows: overlay sidebar, controls at the bottom.
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 682sp").unwrap());
        for (o, p, v) in [
            (split.upcast_ref::<glib::Object>(), "collapsed", true), (split.upcast_ref(), "enable-show-gesture", true),
            (split.upcast_ref(), "enable-hide-gesture", true), (show_side.upcast_ref(), "visible", true),
            (top_history.upcast_ref(), "visible", false), (view_buttons[0].upcast_ref(), "visible", false),
            (bottom.upcast_ref(), "revealed", true), (tab_bar.upcast_ref(), "visible", false),
        ] {
            narrow.add_setter(o, p, Some(&v.to_value()));
        }
        window.add_breakpoint(narrow);

        let win = Rc::new(Self {
            window, places, split, tabs, overview, toasts, switcher, path_box, path_scroll, folder_button, location_entry, search_entry,
            search_button, everywhere, filter_button, view_buttons, progress, progress_bar, progress_list, network_bar,
            path_shown: Default::default(), search_shown: Default::default(),
            filters: RefCell::new(Query { names: true, contents: config::flag("search-contents"), ..Default::default() }),
            progress_rows: Default::default(), closed: Default::default(), menu_page: Default::default(), syncing: Cell::new(false),
        });
        WINDOWS.with_borrow_mut(|w| w.push(win.clone()));
        win.places.attach(&win);
        win.add_actions();
        win.add_shortcuts();
        win.connect_tabs(&tab_bar);
        win.connect_toolbar(&[&top_history, &bottom_history]);
        win.build_network_bar();
        win.apply_layout();
        win.sync_view_buttons();

        let weak = Rc::downgrade(&win);
        ops::on_jobs_changed(move || {
            let Some(w) = weak.upgrade() else { return false };
            w.update_progress();
            true
        });
        win.update_progress();
        let weak = Rc::downgrade(&win);
        win.window.connect_close_request(move |window| {
            config::set("maximized", window.is_maximized());
            if !window.is_maximized() {
                config::set("width", window.default_width());
                config::set("height", window.default_height());
            }
            if let Some(w) = weak.upgrade() {
                let pages = w.tabs.pages();
                let mine: Vec<_> = (0..pages.n_items()).filter_map(|i| Self::tab_of(&pages.item(i).and_downcast()?)).collect();
                TABS.with_borrow_mut(|t| t.retain(|t| !mine.iter().any(|m| Rc::ptr_eq(m, t))));
                WINDOWS.with_borrow_mut(|all| all.retain(|x| !Rc::ptr_eq(x, &w)));
            }
            glib::Propagation::Proceed
        });
        win
    }

    // ------------------------------------------------------------ tabs

    pub fn add_tab(self: &Rc<Self>, location: gio::File, select: bool) -> Rc<Tab> {
        let tab = Tab::new(location);
        TABS.with_borrow_mut(|t| t.push(tab.clone()));
        let at = self.tabs.selected_page().map_or(0, |p| self.tabs.page_position(&p) + 1);
        let page = self.tabs.insert(&tab.widget, at);
        if select {
            self.tabs.set_selected_page(&page);
        }
        self.refresh();
        tab
    }

    pub fn open(self: &Rc<Self>, file: gio::File, place: Where) {
        match place {
            Where::Here => {
                self.tab().go(file);
                if self.split.is_collapsed() {
                    self.split.set_show_sidebar(false);
                }
            }
            Where::Tab => drop(self.add_tab(file, false)),
            Where::Window => drop(Self::new(&self.app(), file)),
        }
    }

    pub fn show_items(self: &Rc<Self>, dir: gio::File, files: &[gio::File]) {
        let tab = self.tab();
        tab.go(dir);
        tab.select_files(files);
    }

    fn app(&self) -> adw::Application {
        self.window.application().and_downcast().unwrap()
    }

    /// The tab a menu was opened on, or the current one.
    fn target_page(&self) -> Option<adw::TabPage> {
        self.menu_page.borrow().clone().or_else(|| self.tabs.selected_page())
    }

    fn connect_tabs(self: &Rc<Self>, bar: &adw::TabBar) {
        let menu = gio::Menu::new();
        for group in [
            &[("_New Tab", "new-tab"), ("Re_store Closed Tab", "restore-tab")][..],
            &[("Move Tab to New _Window", "tab-to-window"), ("Move Tab _Left", "tab-left"), ("Move Tab _Right", "tab-right")],
            &[("_Close Tab", "close-tab"), ("Close _Other Tabs", "close-other-tabs")],
        ] {
            let s = gio::Menu::new();
            group.iter().for_each(|(l, a)| actions::add(&s, l, a));
            menu.append_section(None, &s);
        }
        self.tabs.set_menu_model(Some(&menu));
        let weak = Rc::downgrade(self);
        self.tabs.connect_setup_menu(move |_, page| {
            if let Some(w) = weak.upgrade() {
                match page {
                    Some(p) => drop(w.menu_page.replace(Some(p.clone()))),
                    // The menu closes before its action runs.
                    None => drop(glib::idle_add_local_once(move || drop(w.menu_page.take()))),
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.tabs.connect_selected_page_notify(move |_| {
            if let Some(w) = weak.upgrade() {
                w.switcher.set_visible_child_name("path");
                w.refresh();
            }
        });
        let weak = Rc::downgrade(self);
        self.tabs.connect_close_page(move |view, page| {
            if let (Some(w), Some(t)) = (weak.upgrade(), Self::tab_of(page)) {
                w.closed.borrow_mut().push(ClosedTab {
                    back: t.back.take(), forward: t.forward.take(), location: t.location.borrow().clone(),
                });
                TABS.with_borrow_mut(|all| all.retain(|x| !Rc::ptr_eq(x, &t)));
            }
            view.close_page_finish(page, true);
            glib::Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        self.tabs.connect_page_detached(move |view, _, _| {
            if let Some(w) = weak.upgrade().filter(|_| view.n_pages() == 0) {
                glib::idle_add_local_once(move || w.window.close());
            }
        });
        let weak = Rc::downgrade(self);
        self.tabs.connect_page_attached(move |_, _, _| {
            if let Some(w) = weak.upgrade() {
                glib::idle_add_local_once(move || w.refresh());
            }
        });
        let weak = Rc::downgrade(self);
        self.tabs.connect_create_window(move |_| {
            let new = Self::empty(&weak.upgrade()?.app());
            new.window.present();
            Some(new.tabs.clone())
        });
        let weak = Rc::downgrade(self);
        self.overview.connect_create_tab(move |_| {
            let w = weak.upgrade().unwrap();
            w.add_tab(gio::File::for_path(glib::home_dir()), true);
            w.tabs.selected_page().unwrap()
        });
        bar.setup_extra_drop_target(gdk::DragAction::COPY | gdk::DragAction::MOVE, &[gdk::FileList::static_type()]);
        bar.connect_extra_drag_drop(|_, page, value| {
            let (Some(tab), Ok(list)) = (Self::tab_of(page), value.get::<gdk::FileList>()) else { return false };
            let (files, dest) = (list.files(), tab.location.borrow().clone());
            let action = view::choose_action(gdk::DragAction::COPY | gdk::DragAction::MOVE, &files, &dest);
            view::receive(&files, &dest, action);
            true
        });
    }

    // ------------------------------------------------------------ actions and shortcuts

    fn add_actions(self: &Rc<Self>) {
        let extra = ["toggle-view", "tab-to-window", "close-other-tabs", "about", "columns", "captions", "folder-properties", "open-with",
            "open-folder-with", "run", "terminal-selected", "scripts-folder", "new-folder-with-selection", "paste-into", "move-to", "copy-to",
            "compress", "extract", "extract-to", "restore", "empty-trash", "remove-recent", "star", "star-folder", "email", "wallpaper",
            "copy-location", "unbookmark", "stop"];
        for name in actions::SHORTCUTS.iter().map(|s| s.2).chain(extra).filter(|n| *n != "show-hidden") {
            let a = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            a.connect_activate(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.run(name);
                }
            });
            self.window.add_action(&a);
        }
        for (name, f) in [
            ("script", (|t, s| actions::run_script(t, s)) as fn(&Rc<Tab>, &str)),
            ("new-document", actions::new_document),
        ] {
            let a = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = Rc::downgrade(self);
            a.connect_activate(move |_, v| {
                if let (Some(w), Some(s)) = (weak.upgrade(), v.and_then(|v| v.str())) {
                    f(&w.tab(), s);
                }
            });
            self.window.add_action(&a);
        }
        let sort = gio::SimpleAction::new_stateful("sort", Some(glib::VariantTy::STRING), &"name,false".to_variant());
        let weak = Rc::downgrade(self);
        sort.connect_activate(move |_, v| {
            if let (Some(w), Some((by, rev))) = (weak.upgrade(), v.and_then(|v| v.str()).and_then(|s| s.split_once(','))) {
                w.tab().set_sort(by, rev == "true");
            }
        });
        self.window.add_action(&sort);
        let hidden = gio::SimpleAction::new_stateful("show-hidden", None, &config::flag("show-hidden").to_variant());
        hidden.connect_activate(|_, _| config::set("show-hidden", !config::flag("show-hidden")));
        self.window.add_action(&hidden);
    }

    fn enable(&self, name: &str, on: bool) {
        if let Some(a) = self.window.lookup_action(name).and_downcast::<gio::SimpleAction>() {
            a.set_enabled(on);
        }
    }

    fn add_shortcuts(self: &Rc<Self>) {
        /// Keys that mean something else while typing.
        const NOT_IN_TEXT: &[&str] = &["cut", "copy", "paste", "undo", "redo", "trash", "delete", "select-all", "rename", "properties"];
        let c = gtk::ShortcutController::new();
        for (_, _, name, accels) in actions::SHORTCUTS {
            for a in *accels {
                let weak = Rc::downgrade(self);
                let run = gtk::CallbackAction::new(move |_, _| {
                    let Some(w) = weak.upgrade() else { return glib::Propagation::Proceed };
                    let typing = gtk::prelude::GtkWindowExt::focus(&w.window).is_some_and(|f| f.is::<gtk::Text>());
                    // Dialogs live inside the window; their keys aren't for the files behind.
                    if w.window.visible_dialog().is_some() || typing && NOT_IN_TEXT.contains(name) {
                        return glib::Propagation::Proceed;
                    }
                    gio::prelude::ActionGroupExt::activate_action(&w.window, name, None);
                    glib::Propagation::Stop
                });
                c.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string(a), Some(run)));
            }
        }
        self.window.add_controller(c);
        // Back and forward buttons on mice
        let mouse = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(self);
        mouse.connect_pressed(move |g, _, _, _| {
            let steps = match g.current_button() {
                8 => -1,
                9 => 1,
                _ => return drop(g.set_state(gtk::EventSequenceState::Denied)),
            };
            g.set_state(gtk::EventSequenceState::Claimed);
            if let Some(w) = weak.upgrade() {
                w.tab().travel(steps);
            }
        });
        self.window.add_controller(mouse);
    }

    fn run(self: &Rc<Self>, name: &str) {
        let tab = self.tab();
        let page = self.target_page();
        match name {
            "toggle-view" => config::set("view", if config::get("view") == "list" { "grid" } else { "list" }),
            "view-list" => config::set("view", "list"),
            "view-grid" => config::set("view", "grid"),
            "zoom-in" => view::zoom(1),
            "zoom-out" => view::zoom(-1),
            "zoom-reset" => view::zoom(0),
            "columns" => dialogs::columns(&self.window),
            "captions" => dialogs::captions(&self.window),
            "toggle-sidebar" => self.split.set_show_sidebar(!self.split.shows_sidebar()),
            "folder-menu" => self.folder_button.popup(),
            "location" => self.start_location(None),
            "search" => if self.searching() { self.leave_search() } else { self.start_search(None) },
            "search-everywhere" => self.everywhere.set_active(!self.everywhere.is_active()),
            "new-window" => drop(Self::new(&self.app(), tab.location.borrow().clone())),
            "new-tab" => drop(self.add_tab(gio::File::for_path(glib::home_dir()), true)),
            "close-tab" => page.iter().for_each(|p| self.tabs.close_page(p)),
            "close-other-tabs" => page.iter().for_each(|p| self.tabs.close_other_pages(p)),
            "tab-left" => page.iter().for_each(|p| drop(self.tabs.reorder_backward(p))),
            "tab-right" => page.iter().for_each(|p| drop(self.tabs.reorder_forward(p))),
            "previous-tab" => drop(self.tabs.select_previous_page()),
            "next-tab" => drop(self.tabs.select_next_page()),
            "tab-overview" => self.overview.set_open(!self.overview.is_open()),
            "tab-to-window" => {
                if let Some(p) = page.filter(|_| self.tabs.n_pages() > 1) {
                    let new = Self::empty(&self.app());
                    self.tabs.transfer_page(&p, &new.tabs, 0);
                    new.window.present();
                }
            }
            "restore-tab" => {
                let last = self.closed.borrow_mut().pop();
                if let Some(c) = last {
                    let t = self.add_tab(c.location, true);
                    t.back.replace(c.back);
                    t.forward.replace(c.forward);
                    self.refresh();
                }
            }
            "undo" => ops::undo(move |f| tab.select_files(&f)),
            "redo" => ops::redo(move |f| tab.select_files(&f)),
            "preferences" => dialogs::preferences(&self.window),
            "shortcuts" => dialogs::shortcuts(&self.window),
            "about" => dialogs::about(&self.window),
            "help" => {
                let l = gtk::UriLauncher::new("https://help.gnome.org/users/gnome-help/stable/files.html");
                l.launch(Some(&self.window), gio::Cancellable::NONE, |_| {});
            }
            "quit" => Self::all().iter().for_each(|w| w.window.close()),
            _ => actions::command(&tab, self, name),
        }
    }

    // ------------------------------------------------------------ toolbar

    fn connect_toolbar(self: &Rc<Self>, histories: &[&gtk::Box]) {
        let weak = Rc::downgrade(self);
        self.folder_button.set_create_popup_func(move |b| {
            if let Some(w) = weak.upgrade() {
                b.set_popover(Some(&gtk::PopoverMenu::from_model(Some(&actions::folder_menu(&w.tab())))));
            }
        });
        // Clicking the empty part of the path bar edits the location.
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |g, _, x, y| {
            let on_button = g.widget().and_then(|w| w.pick(x, y, gtk::PickFlags::DEFAULT)).is_some_and(|w| w.ancestor(gtk::Button::static_type()).is_some());
            if let Some(w) = weak.upgrade().filter(|_| !on_button) {
                w.start_location(None);
            }
        });
        self.path_scroll.add_controller(click);
        // Keep the current folder in view when the path is too long.
        let adj = self.path_scroll.hadjustment();
        adj.connect_changed(|a| {
            let a = a.clone();
            glib::idle_add_local_once(move || a.set_value(a.upper()));
        });

        for b in histories {
            for (n, child) in [b.first_child(), b.last_child()].into_iter().flatten().enumerate() {
                let weak = Rc::downgrade(self);
                let show = Rc::new(move |on: gtk::Widget| {
                    if let Some(w) = weak.upgrade() {
                        w.history_menu(&on, n == 1);
                    }
                });
                let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
                let s = show.clone();
                right.connect_pressed(move |g, _, _, _| g.widget().into_iter().for_each(|w| s(w)));
                child.add_controller(right);
                let long = gtk::GestureLongPress::new();
                long.connect_pressed(move |g, _, _| {
                    g.set_state(gtk::EventSequenceState::Claimed);
                    g.widget().into_iter().for_each(|w| show(w));
                });
                child.add_controller(long);
            }
        }

        // Location entry
        let weak = Rc::downgrade(self);
        self.location_entry.connect_activate(move |e| {
            if let Some(w) = weak.upgrade() {
                let tab = w.tab();
                let file = parse_location(&e.text(), &tab.location.borrow());
                w.leave_location();
                tab.go(file);
            }
        });
        let weak = Rc::downgrade(self);
        self.location_entry.connect_icon_release(move |_, _| weak.upgrade().iter().for_each(|w| w.leave_location()));
        let weak = Rc::downgrade(self);
        let old = Cell::new(0);
        self.location_entry.connect_changed(move |e| {
            let len = e.text_length();
            // Complete only while typing forward, at the end.
            if len > old.replace(len)
                && let Some(w) = weak.upgrade().filter(|w| !w.syncing.get())
            {
                let e = e.clone();
                glib::idle_add_local_once(move || w.complete(&e));
            }
        });
        for (entry, search) in [(self.location_entry.upcast_ref::<gtk::Widget>(), false), (self.search_entry.upcast_ref(), true)] {
            let keys = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, state| {
                let Some(w) = weak.upgrade() else { return glib::Propagation::Proceed };
                match key {
                    gdk::Key::Escape if search => w.leave_search(),
                    gdk::Key::Escape => w.leave_location(),
                    // Accept the suggested ending.
                    gdk::Key::Tab if !search && state.is_empty() => w.location_entry.set_position(-1),
                    gdk::Key::Down if search => w.tab().focus_results(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            });
            entry.add_controller(keys);
        }

        // Search
        let weak = Rc::downgrade(self);
        self.search_entry.connect_search_changed(move |_| {
            if let Some(w) = weak.upgrade().filter(|w| !w.syncing.get() && w.searching()) {
                w.push_query();
            }
        });
        let weak = Rc::downgrade(self);
        self.search_entry.connect_activate(move |_| {
            if let Some(w) = weak.upgrade() {
                w.push_query();
                w.tab().focus_results();
            }
        });
        let weak = Rc::downgrade(self);
        self.search_button.connect_clicked(move |b| {
            if let Some(w) = weak.upgrade() {
                if b.is_active() { w.start_search(None) } else { w.leave_search() }
            }
        });
        let weak = Rc::downgrade(self);
        self.everywhere.connect_toggled(move |b| {
            let Some(w) = weak.upgrade().filter(|w| !w.syncing.get()) else { return };
            if b.is_active() {
                w.leave_search();
                w.tab().go(gio::File::for_path(glib::home_dir()));
                w.syncing.set(true);
                b.set_active(true);
                w.syncing.set(false);
                w.start_search(None);
            } else {
                w.leave_search();
            }
        });
        self.build_filters();
    }

    fn complete(&self, e: &gtk::Entry) {
        let text = e.text();
        if e.position() != text.chars().count() as i32 || text.is_empty() || text.ends_with('/') {
            return;
        }
        let (dir, start) = match text.rfind('/') {
            Some(i) => (&text[..=i], &text[i + 1..]),
            None => ("", text.as_str()),
        };
        let base = self.tab().location.borrow().clone();
        let folder = if dir.is_empty() { base } else { parse_location(dir, &base) };
        let Some(path) = folder.path().filter(|_| !start.is_empty() && folder.is_native()) else { return };
        let mut names: Vec<String> = std::fs::read_dir(path).into_iter().flatten().flatten()
            .filter(|f| f.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink() && f.path().is_dir()))
            .filter_map(|f| f.file_name().into_string().ok()).filter(|n| n.starts_with(start) && n != start).collect();
        names.sort();
        if let Some(n) = names.first() {
            let end = text.chars().count() as i32;
            self.syncing.set(true);
            e.set_text(&format!("{text}{}/", &n[start.len()..]));
            e.select_region(end, -1);
            self.syncing.set(false);
        }
    }

    fn history_menu(self: &Rc<Self>, on: &gtk::Widget, forward: bool) {
        let tab = self.tab();
        let list = if forward { tab.forward.borrow() } else { tab.back.borrow() };
        if list.is_empty() {
            return;
        }
        let menu = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();
        let go = gio::SimpleAction::new("go", Some(glib::VariantTy::INT32));
        let t = tab.clone();
        go.connect_activate(move |_, v| t.travel(v.and_then(|v| v.get()).unwrap_or(0)));
        group.add_action(&go);
        for (n, f) in list.iter().rev().take(15).enumerate() {
            let steps = (n as i32 + 1) * if forward { 1 } else { -1 };
            let item = gio::MenuItem::new(Some(&places::title(f).replace('_', "__")), None);
            item.set_action_and_target_value(Some("history.go"), Some(&steps.to_variant()));
            menu.append_item(&item);
        }
        self.window.insert_action_group("history", Some(&group));
        actions::popup_at(on, &menu, 0, on.height());
    }

    pub fn start_location(self: &Rc<Self>, text: Option<&str>) {
        if self.searching() {
            self.leave_search();
        }
        let here = self.tab().location.borrow().clone();
        self.syncing.set(true);
        self.location_entry.set_text(&text.map_or_else(|| here.path().map_or(here.uri().to_string(), |p| p.display().to_string()), String::from));
        self.syncing.set(false);
        self.switcher.set_visible_child_name("location");
        self.location_entry.grab_focus();
        if text.is_some() {
            self.location_entry.set_position(-1);
        }
    }

    fn leave_location(&self) {
        self.switcher.set_visible_child_name("path");
        self.tab().focus_results();
    }

    // ------------------------------------------------------------ search

    fn searching(&self) -> bool {
        self.switcher.visible_child_name().as_deref() == Some("search")
    }

    pub fn start_search(self: &Rc<Self>, text: Option<&str>) {
        self.switcher.set_visible_child_name("search");
        self.search_button.set_active(true);
        self.search_entry.grab_focus();
        if let Some(t) = text {
            self.search_entry.set_text(t);
            self.search_entry.set_position(-1);
        }
        self.push_query();
    }

    fn leave_search(self: &Rc<Self>) {
        self.syncing.set(true);
        self.switcher.set_visible_child_name("path");
        self.search_entry.set_text("");
        self.search_button.set_active(false);
        self.everywhere.set_active(false);
        self.syncing.set(false);
        let clean = Query { names: true, contents: config::flag("search-contents"), ..Default::default() };
        if self.filters.replace(clean).has_filters() {
            self.build_filters();
        }
        let tab = self.tab();
        tab.set_query(None);
        tab.focus_results();
    }

    fn push_query(&self) {
        let q = Query { text: self.search_entry.text().into(), ..self.filters.borrow().clone() };
        if q.has_filters() { self.filter_button.add_css_class("accent") } else { self.filter_button.remove_css_class("accent") }
        self.tab().set_query(Some(q));
    }

    fn set_filter(self: &Rc<Self>, f: impl FnOnce(&mut Query)) {
        f(&mut self.filters.borrow_mut());
        self.push_query();
    }

    fn build_filters(self: &Rc<Self>) {
        let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).margin_top(6).margin_bottom(6).margin_start(6).margin_end(6).build();
        content.add_css_class("filter-popover");
        let heading = |t: &str| {
            let l = gtk::Label::builder().label(t).xalign(0.0).margin_top(6).build();
            l.add_css_class("heading");
            l
        };
        let flow = |per_line| gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).max_children_per_line(per_line)
            .min_children_per_line(per_line).row_spacing(6).column_spacing(6).homogeneous(true).build();
        let popdown = |b: &gtk::Widget| if let Some(p) = b.ancestor(gtk::Popover::static_type()).and_downcast::<gtk::Popover>() { p.popdown() };

        content.append(&heading("File Types"));
        let types = flow(3);
        for (name, icon, mimes) in TYPES {
            let b = gtk::ToggleButton::builder().child(&adw::ButtonContent::builder().icon_name(*icon).label(*name).build()).build();
            let weak = Rc::downgrade(self);
            b.connect_toggled(move |b| {
                if let Some(w) = weak.upgrade() {
                    w.set_filter(|q| {
                        q.types.retain(|t| !mimes.contains(&t.as_str()));
                        if b.is_active() {
                            q.types.extend(mimes.iter().map(|m| m.to_string()));
                        }
                    });
                }
            });
            types.append(&b);
        }
        let other = gtk::Button::builder().label("Other…").tooltip_text("Specific Type").build();
        let weak = Rc::downgrade(self);
        other.connect_clicked(move |b| {
            popdown(b.upcast_ref());
            if let Some(w) = weak.upgrade() {
                let me = w.clone();
                dialogs::choose_type(&w.window, move |t| me.set_filter(|q| q.types = vec![t]));
            }
        });
        types.append(&other);
        content.append(&types);

        let when = gtk::DropDown::from_strings(&["Modified", "Created", "Used"]);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let date = heading("Date");
        date.set_hexpand(true);
        line.append(&date);
        line.append(&when);
        content.append(&line);
        let weak = Rc::downgrade(self);
        when.connect_selected_notify(move |d| {
            let attr = ["time::modified", "time::created", "time::access"][d.selected() as usize];
            if let Some(w) = weak.upgrade() {
                w.set_filter(|q| q.time_attr = Some(attr));
            }
        });
        let dates = flow(3);
        let group = gtk::ToggleButton::new();
        for (name, days) in [("Any Time", None), ("Today", Some((0, -1))), ("Yesterday", Some((1, 0))), ("Past Week", Some((7, -1))), ("Past Month", Some((30, -1))), ("Past Year", Some((365, -1)))] {
            let b = gtk::ToggleButton::builder().label(name).group(&group).active(days.is_none()).build();
            let weak = Rc::downgrade(self);
            b.connect_toggled(move |b| {
                let Some(w) = weak.upgrade().filter(|_| b.is_active()) else { return };
                let midnight = glib::DateTime::now_local().and_then(|n| glib::DateTime::from_local(n.year(), n.month(), n.day_of_month(), 0, 0, 0.0));
                let at = |ago: i32| midnight.as_ref().ok().and_then(|m| m.add_days(-ago).ok()).map_or(0, |d| d.to_unix());
                w.set_filter(|q| q.dates = days.map(|(from, to)| (at(from), at(to))));
            });
            dates.append(&b);
        }
        content.append(&dates);
        let range = gtk::Button::with_label("Custom Date Range…");
        let weak = Rc::downgrade(self);
        range.connect_clicked(move |b| {
            popdown(b.upcast_ref());
            if let Some(w) = weak.upgrade() {
                let me = w.clone();
                dialogs::choose_dates(&w.window, move |a, b| me.set_filter(|q| q.dates = Some((a, b))));
            }
        });
        content.append(&range);

        content.append(&heading("Text Matching"));
        let matching = gtk::Box::builder().homogeneous(true).build();
        matching.add_css_class("linked");
        let group = gtk::ToggleButton::new();
        let now = self.filters.borrow().clone();
        for (name, tip, names, contents) in [
            ("Filename", "Don't Search Inside Files", true, false), ("Both", "Search Inside Files", true, true), ("Contents", "Only Search Inside Files", false, true),
        ] {
            let b = gtk::ToggleButton::builder().label(name).tooltip_text(tip).group(&group).active(now.names == names && now.contents == contents).build();
            let weak = Rc::downgrade(self);
            b.connect_toggled(move |b| {
                if let Some(w) = weak.upgrade().filter(|_| b.is_active()) {
                    if names {
                        config::set("search-contents", contents);
                    }
                    w.set_filter(|q| (q.names, q.contents) = (names, contents));
                }
            });
            matching.append(&b);
        }
        content.append(&matching);
        self.filter_button.set_popover(Some(&gtk::Popover::builder().child(&content).build()));
    }

    // ------------------------------------------------------------ showing state

    /// Brings everything around the view in line with the current tab.
    pub fn refresh(self: &Rc<Self>) {
        let pages = self.tabs.pages();
        for page in (0..pages.n_items()).filter_map(|i| pages.item(i).and_downcast::<adw::TabPage>()) {
            if let Some(t) = Self::tab_of(&page) {
                page.set_title(&places::title(&t.location.borrow()));
                page.set_tooltip(&pretty(&t.location.borrow()));
                page.set_loading(t.loading.get());
            }
        }
        let Some(tab) = self.try_tab() else { return };
        let here = tab.location.borrow().clone();
        self.window.set_title(Some(&places::title(&here)));
        self.update_path(&here);
        self.places.select(&here);
        self.enable("back", !tab.back.borrow().is_empty());
        self.enable("forward", !tab.forward.borrow().is_empty());
        self.enable("up", here.parent().is_some());
        self.enable("restore-tab", !self.closed.borrow().is_empty());
        self.enable("tab-to-window", self.tabs.n_pages() > 1);
        self.network_bar.set_visible(here.has_uri_scheme("network"));

        let query = tab.query.borrow().clone();
        self.syncing.set(true);
        match &query {
            Some(q) => {
                self.switcher.set_visible_child_name("search");
                self.search_button.set_active(true);
                // Only when switching tabs: while typing, the entry is ahead of the query.
                if self.search_shown.borrow().upgrade().as_ref() != Some(&tab.widget) {
                    self.search_entry.set_text(&q.text);
                }
            }
            None if self.searching() => {
                self.switcher.set_visible_child_name("path");
                self.search_button.set_active(false);
                self.everywhere.set_active(false);
            }
            None => self.search_button.set_active(false),
        }
        self.search_shown.borrow().set(Some(&tab.widget));
        self.syncing.set(false);
        self.search_entry.set_placeholder_text(Some(if self.everywhere.is_active() { "Search everywhere" } else { "Search current folder" }));
        if let Some(a) = self.window.lookup_action("sort").and_downcast::<gio::SimpleAction>() {
            let (by, reverse) = tab.sort.borrow().clone();
            a.set_state(&format!("{by},{reverse}").to_variant());
        }
        self.sync_view_buttons();
    }

    fn update_path(self: &Rc<Self>, here: &gio::File) {
        if self.path_shown.replace(here.uri().into()) == here.uri() {
            return;
        }
        while let Some(c) = self.path_box.first_child() {
            self.path_box.remove(&c);
        }
        // Start at home, a drive, or the top of the tree.
        let home = gio::File::for_path(glib::home_dir());
        let roots: Vec<_> = places::mounts().iter().map(|m| m.root()).collect();
        let mut parts = vec![here.clone()];
        while let Some(p) = parts.last().filter(|f| !f.equal(&home) && !roots.iter().any(|r| r.equal(*f))).and_then(|f| f.parent()) {
            parts.push(p);
        }
        for (n, f) in parts.iter().rev().enumerate() {
            let last = n + 1 == parts.len();
            if n > 0 {
                let l = gtk::Label::new(Some("/"));
                l.add_css_class("path-separator");
                self.path_box.append(&l);
            }
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            if n == 0 {
                let virt = [("trash", "user-trash-symbolic"), ("recent", "document-open-recent-symbolic"), ("starred", "starred-symbolic"), ("network", "network-computer-symbolic")];
                let icon = if f.equal(&home) {
                    Some("user-home-symbolic")
                } else if roots.iter().any(|r| r.equal(f)) {
                    Some(if f.is_native() { "drive-removable-media-symbolic" } else { "folder-remote-symbolic" })
                } else if f.path().is_some_and(|p| p.as_os_str() == "/") {
                    Some("drive-harddisk-symbolic")
                } else {
                    virt.iter().find(|v| f.has_uri_scheme(v.0)).map(|v| v.1)
                };
                if let Some(i) = icon {
                    content.append(&gtk::Image::from_icon_name(i));
                }
            }
            let label = gtk::Label::new(Some(&places::title(f)));
            if label.text().chars().count() > 28 {
                label.set_ellipsize(pango::EllipsizeMode::Middle);
                label.set_width_chars(28);
            }
            content.append(&label);
            let b = gtk::Button::builder().child(&content).build();
            b.add_css_class("flat");
            b.add_css_class("path-button");
            if last {
                b.add_css_class("current-dir");
            }
            let (weak, file) = (Rc::downgrade(self), f.clone());
            b.connect_clicked(move |_| {
                let Some(w) = weak.upgrade() else { return };
                if last {
                    w.folder_button.popup();
                } else {
                    let ctrl = w.window.surface().and_then(|s| s.display().default_seat()).and_then(|s| s.keyboard())
                        .is_some_and(|k| k.modifier_state().contains(gdk::ModifierType::CONTROL_MASK));
                    w.open(file.clone(), if ctrl { Where::Tab } else { Where::Here });
                }
            });
            let click = gtk::GestureClick::builder().button(0).build();
            let (weak, file, on) = (Rc::downgrade(self), f.clone(), b.downgrade());
            click.connect_pressed(move |g, _, _, _| {
                let (Some(w), Some(b)) = (weak.upgrade(), on.upgrade()) else { return };
                match g.current_button() {
                    gdk::BUTTON_MIDDLE => w.open(file.clone(), Where::Tab),
                    gdk::BUTTON_SECONDARY => w.path_menu(&b, &file),
                    _ => return,
                }
                g.set_state(gtk::EventSequenceState::Claimed);
            });
            b.add_controller(click);
            if !actions::is_virtual(f) || f.has_uri_scheme("trash") {
                let f = f.clone();
                b.add_controller(view::drop_target(move || Some(f.clone())));
            }
            self.path_box.append(&b);
        }
    }

    fn path_menu(self: &Rc<Self>, on: &gtk::Button, file: &gio::File) {
        let group = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        for (id, label) in [("window", "Open in New _Window"), ("tab", "Open in New _Tab"), ("properties", "_Properties")] {
            let a = gio::SimpleAction::new(id, None);
            let (w, f) = (self.clone(), file.clone());
            a.connect_activate(move |_, _| match id {
                "window" => w.open(f.clone(), Where::Window),
                "tab" => w.open(f.clone(), Where::Tab),
                _ => {
                    if let Ok(i) = crate::file::FileItem::query(&f) {
                        crate::properties::show(&w.window, vec![i]);
                    }
                }
            });
            group.add_action(&a);
            menu.append(Some(label), Some(&format!("path.{id}")));
        }
        self.path_scroll.insert_action_group("path", Some(&group));
        actions::popup_at(on.upcast_ref(), &menu, 0, on.height());
    }

    fn sync_view_buttons(&self) {
        let list = config::get("view") == "list";
        let here = self.try_tab().map(|t| (t.location.borrow().clone(), t.query.borrow().is_some()));
        let state = format!("{list}{:?}", here.as_ref().map(|(f, s)| (f.uri_scheme(), *s)));
        for b in &self.view_buttons {
            if b.widget_name() == state {
                continue;
            }
            b.set_widget_name(&state);
            // The icon shows what a click switches to.
            b.set_icon_name(if list { "view-grid-symbolic" } else { "view-list-symbolic" });
            b.set_tooltip_text(Some(if list { "Grid View" } else { "List View" }));
            let menu = gio::Menu::new();
            let size = gio::Menu::new();
            for id in ["zoom-out", "zoom-in"] {
                let i = gio::MenuItem::new(None, None);
                i.set_attribute_value("custom", Some(&id.to_variant()));
                size.append_item(&i);
            }
            let labelled = gio::MenuItem::new_section(Some("Icon Size"), &size);
            labelled.set_attribute_value("display-hint", Some(&"inline-buttons".to_variant()));
            menu.append_item(&labelled);
            let sort = gio::Menu::new();
            let mut options = vec![("_A-Z", "name,false"), ("_Z-A", "name,true"), ("Last _Modified", "modified,true"), ("_First Modified", "modified,false"), ("_Size", "size,true"), ("_Type", "type,false")];
            if let Some((f, searching)) = &here {
                if *searching {
                    options.push(("_Relevance", "relevance,true"));
                } else if f.has_uri_scheme("trash") {
                    options.push(("Last _Trashed", "trashed,true"));
                } else if f.has_uri_scheme("recent") {
                    options.push(("_Recency", "recency,true"));
                }
            }
            for (l, t) in options {
                let i = gio::MenuItem::new(Some(l), None);
                i.set_action_and_target_value(Some("win.sort"), Some(&t.to_variant()));
                sort.append_item(&i);
            }
            menu.append_section(Some("Sort"), &sort);
            let more = gio::Menu::new();
            actions::add(&more, "Show _Hidden Files", "show-hidden");
            menu.append_section(None, &more);
            let extra = gio::Menu::new();
            if list { actions::add(&extra, "_Visible Columns…", "columns") } else { actions::add(&extra, "Ca_ptions…", "captions") }
            menu.append_section(None, &extra);
            let pop = gtk::PopoverMenu::from_model(Some(&menu));
            for (id, icon, tip) in [("zoom-out", "zoom-out-symbolic", "Zoom Out"), ("zoom-in", "zoom-in-symbolic", "Zoom In")] {
                let z = button(icon, tip, &format!("win.{id}"));
                z.add_css_class("flat");
                pop.add_child(&z, id);
            }
            b.set_popover(Some(&pop));
        }
        let (now, max) = if list { (config::int("list-zoom"), view::LIST_SIZES.len()) } else { (config::int("grid-zoom"), view::GRID_SIZES.len()) };
        self.enable("zoom-out", now > 0);
        self.enable("zoom-in", now + 1 < max as i32);
    }

    fn apply_layout(&self) {
        let end = config::get("sidebar-side") == "right";
        self.split.set_sidebar_position(if end { gtk::PackType::End } else { gtk::PackType::Start });
        if config::get("density") == "compact" { self.window.add_css_class("density-compact") } else { self.window.remove_css_class("density-compact") }
    }

    fn setting_changed(self: &Rc<Self>, key: &str) {
        match key {
            "density" | "sidebar-side" => self.apply_layout(),
            _ if key.starts_with("show-") && self.window.lookup_action(key).is_none() => self.places.rebuild(),
            "show-hidden" => {
                if let Some(a) = self.window.lookup_action(key).and_downcast::<gio::SimpleAction>() {
                    a.set_state(&config::flag(key).to_variant());
                }
            }
            "view" | "grid-zoom" | "list-zoom" => self.sync_view_buttons(),
            _ => {}
        }
    }

    fn update_progress(&self) {
        self.enable("undo", ops::undo_label().is_some());
        self.enable("redo", ops::redo_label().is_some());
        ops::JOBS.with_borrow(|jobs| {
            let mut rows = self.progress_rows.borrow_mut();
            rows.retain(|id, r| {
                let keep = jobs.iter().any(|j| j.id == *id);
                if !keep {
                    self.progress_list.remove(&r.0);
                }
                keep
            });
            for j in jobs {
                let (_, detail, bar, cancel) = rows.entry(j.id).or_insert_with(|| {
                    let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
                    b.append(&gtk::Label::builder().label(&j.title).xalign(0.0).ellipsize(pango::EllipsizeMode::Middle).max_width_chars(44).build());
                    let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                    let bar = gtk::ProgressBar::builder().hexpand(true).valign(gtk::Align::Center).width_request(240).build();
                    let cancel = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text("Cancel").build();
                    cancel.add_css_class("circular");
                    let c = j.cancellable.clone();
                    cancel.connect_clicked(move |_| c.cancel());
                    line.append(&bar);
                    line.append(&cancel);
                    b.append(&line);
                    let detail = gtk::Label::builder().xalign(0.0).build();
                    detail.add_css_class("caption");
                    detail.add_css_class("dim-label");
                    b.append(&detail);
                    self.progress_list.append(&b);
                    (b, detail, bar, cancel)
                });
                detail.set_text(&j.detail);
                cancel.set_sensitive(!j.finished);
                match j.fraction {
                    Some(f) => bar.set_fraction(f),
                    None => bar.pulse(),
                }
            }
            let known: Vec<f64> = jobs.iter().filter_map(|j| j.fraction).collect();
            self.progress_bar.set_fraction(known.iter().sum::<f64>() / known.len().max(1) as f64);
            if jobs.is_empty() {
                self.progress.popdown();
                self.progress.set_visible(false);
            } else if !self.progress.is_visible() {
                // Quick operations shouldn't make the sidebar flicker.
                let p = self.progress.clone();
                glib::timeout_add_local_once(Duration::from_millis(500), move || {
                    p.set_visible(ops::JOBS.with_borrow(|j| j.iter().any(|j| !j.finished)));
                });
            }
        });
    }

    pub fn toast(self: &Rc<Self>, text: &str, undo: bool) {
        let t = adw::Toast::builder().title(glib::markup_escape_text(text)).timeout(4).build();
        if undo {
            t.set_button_label(Some("Undo"));
            t.set_action_name(Some("win.undo"));
        }
        self.toasts.add_toast(t);
    }

    // ------------------------------------------------------------ network

    fn build_network_bar(self: &Rc<Self>) {
        let entry = gtk::Entry::builder().hexpand(true).placeholder_text("Server address, such as smb://host/share").build();
        let help = gtk::Label::builder().use_markup(true).xalign(0.0).label(
            "<b>Server Addresses</b>\n\nA protocol prefix and an address:\n\nsmb://server/share\t\tWindows Share\nsftp://user@server/folder\tSSH\n\
             ftp://server\t\t\t\tFTP\ndavs://server/folder\t\tWebDAV\nnfs://server/folder\t\tNFS\nafp://server/volume\t\tAppleTalk").build();
        let info = gtk::MenuButton::builder().icon_name("help-about-symbolic").tooltip_text("Server Address Help").popover(&gtk::Popover::builder().child(&help).build()).build();
        let recent = gtk::MenuButton::builder().icon_name("document-open-recent-symbolic").tooltip_text("Previous Connections").build();
        let go = gtk::Button::with_mnemonic("Con_nect");
        go.add_css_class("suggested-action");
        [entry.upcast_ref::<gtk::Widget>(), recent.upcast_ref(), info.upcast_ref(), go.upcast_ref()].iter().for_each(|w| self.network_bar.append(*w));
        let fill = {
            let recent = recent.clone();
            Rc::new(move || {
                let menu = gio::Menu::new();
                for s in config::list("servers") {
                    let i = gio::MenuItem::new(Some(&s.replace('_', "__")), None);
                    i.set_action_and_target_value(Some("server.use"), Some(&s.to_variant()));
                    menu.append_item(&i);
                }
                recent.set_sensitive(menu.n_items() > 0);
                recent.set_menu_model(Some(&menu));
            })
        };
        fill();
        let group = gio::SimpleActionGroup::new();
        let a = gio::SimpleAction::new("use", Some(glib::VariantTy::STRING));
        let e = entry.clone();
        a.connect_activate(move |_, v| {
            e.set_text(v.and_then(|v| v.str()).unwrap_or(""));
            e.emit_activate();
        });
        group.add_action(&a);
        self.network_bar.insert_action_group("server", Some(&group));
        let weak = Rc::downgrade(self);
        entry.connect_activate(move |e| {
            let (Some(w), text) = (weak.upgrade(), e.text().trim().to_string()) else { return };
            if !text.contains("://") {
                return w.toast("Enter a full address, such as smb://host/share", false);
            }
            // The list is comma-separated, and passwords don't belong in it.
            if !text.contains(',') && !text.split('@').next().is_some_and(|u| u.matches(':').count() > 1 && text.contains('@')) {
                let mut all = config::list("servers");
                all.retain(|s| *s != text);
                all.insert(0, text.clone());
                all.truncate(10);
                config::set("servers", all.join(","));
                fill();
            }
            e.set_text("");
            w.tab().go(gio::File::for_uri(&text));
        });
        go.connect_clicked(move |_| entry.emit_activate());
    }
}

fn main_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    for group in [
        &[("New _Window", "new-window"), ("New _Tab", "new-tab"), ("Show All Ta_bs", "tab-overview")][..],
        &[("_Undo", "undo"), ("_Redo", "redo")],
        &[("_Preferences", "preferences"), ("_Keyboard Shortcuts", "shortcuts"), ("_Help", "help"), ("_About", "about")],
    ] {
        let s = gio::Menu::new();
        group.iter().for_each(|(l, a)| actions::add(&s, l, a));
        menu.append_section(None, &s);
    }
    menu
}

/// Passes preference changes on to every window and tab. Called once.
pub fn watch_settings() {
    config::on_change(|key| {
        for w in Win::all() {
            w.setting_changed(key);
        }
        for t in Win::all_tabs() {
            match key {
                "show-hidden" => {
                    t.update_filter();
                    if t.query.borrow().is_some() {
                        t.reload();
                    }
                }
                "folders-first" => t.sort_changed(),
                "view" => {
                    t.apply_view();
                    // Only the list has expandable rows.
                    if config::flag("tree-view") {
                        t.reload();
                    }
                }
                "grid-zoom" | "list-zoom" | "captions" | "columns" | "click-policy" => t.apply_view(),
                "tree-view" | "thumbnails" | "counts" | "search-recursive" => t.reload(),
                "date-format" => t.items().for_each(|i| i.changed()),
                _ => {}
            }
        }
    });
    // A drive that's gone takes its tabs back to somewhere that exists.
    gio::VolumeMonitor::get().connect_mount_removed(|_, m| {
        let root = m.root();
        for t in Win::all_tabs() {
            let here = t.location.borrow().clone();
            if (here.equal(&root) || here.has_prefix(&root)) && !exists(&here) {
                t.go(places::surviving(here));
            }
        }
    });
}
