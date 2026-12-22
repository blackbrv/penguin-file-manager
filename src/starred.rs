//! Starred files: one URI per line in the data directory.
use crate::APP_DIR;
use gtk::glib;
use std::{cell::RefCell, collections::BTreeSet, path::PathBuf};

thread_local! {
    static SET: RefCell<BTreeSet<String>> = RefCell::new(
        std::fs::read_to_string(path()).unwrap_or_default().lines().map(String::from).collect());
}

fn path() -> PathBuf {
    glib::user_data_dir().join(APP_DIR).join("starred")
}

pub fn contains(uri: &str) -> bool {
    SET.with_borrow(|s| s.contains(uri))
}

pub fn all() -> Vec<String> {
    SET.with_borrow(|s| s.iter().cloned().collect())
}

pub fn set(uris: &[String], starred: bool) {
    edit(|s| {
        for u in uris {
            if starred {
                s.insert(u.clone());
            } else {
                s.remove(u);
            }
        }
    });
}

/// Keeps stars on files (and anything inside them) that were moved or renamed.
pub fn moved(from: &str, to: &str) {
    edit(|s| {
        let inside = format!("{from}/");
        let hits: Vec<_> = s.iter().filter(|u| *u == from || u.starts_with(&inside)).cloned().collect();
        for u in hits {
            s.remove(&u);
            s.insert(format!("{to}{}", &u[from.len()..]));
        }
    });
}

fn edit(f: impl FnOnce(&mut BTreeSet<String>)) {
    SET.with_borrow_mut(|s| {
        let before = s.clone();
        f(s);
        if *s == before {
            return;
        }
        let _ = std::fs::create_dir_all(path().parent().unwrap());
        let text: String = s.iter().map(|u| format!("{u}\n")).collect();
        if let Err(e) = std::fs::write(path(), text) {
            glib::g_warning!("penguin", "Could not save starred files: {e}");
        }
    });
}
