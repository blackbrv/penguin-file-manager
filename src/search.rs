//! Recursive search by name, contents, type and date.
use crate::file::{FileItem, attrs};
use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use std::{
    collections::VecDeque,
    io::Read,
    path::PathBuf,
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    time::Duration,
};

/// (label, icon, content types as understood by `content_type_is_a`)
pub const TYPES: &[(&str, &str, &[&str])] = &[
    ("Audio", "audio-x-generic-symbolic", &["audio/*"]),
    ("Documents", "x-office-document-symbolic", &[
        "application/pdf", "application/postscript", "application/msword", "application/rtf", "application/epub+zip",
        "application/vnd.oasis.opendocument.text", "application/x-abiword", "image/vnd.djvu", "text/markdown",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ]),
    ("Folders", "folder-symbolic", &["inode/directory"]),
    ("Images", "image-x-generic-symbolic", &["image/*"]),
    ("PDF", "x-office-document-symbolic", &["application/pdf"]),
    ("Spreadsheets", "x-office-spreadsheet-symbolic", &[
        "application/vnd.oasis.opendocument.spreadsheet", "application/vnd.ms-excel", "text/csv", "application/x-gnumeric",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ]),
    ("Text", "text-x-generic-symbolic", &["text/*", "application/json", "application/xml", "application/x-shellscript"]),
    ("Videos", "video-x-generic-symbolic", &["video/*"]),
];

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Query {
    pub text: String,
    pub types: Vec<String>,
    /// Unix time range, with the attribute it applies to.
    pub dates: Option<(i64, i64)>,
    pub time_attr: Option<&'static str>,
    pub names: bool,
    pub contents: bool,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && !self.has_filters()
    }
    pub fn has_filters(&self) -> bool {
        !self.types.is_empty() || self.dates.is_some()
    }

    fn accepts(&self, info: &gio::FileInfo) -> bool {
        if let Some((from, to)) = self.dates {
            let t = info.attribute_uint64(self.time_attr.unwrap_or("time::modified")) as i64;
            if t < from || t >= to {
                return false;
            }
        }
        self.types.is_empty() || {
            let t = content_type(info);
            self.types.iter().any(|w| type_matches(&t, w))
        }
    }
}

fn type_matches(t: &str, want: &str) -> bool {
    match want.strip_suffix('*') {
        Some(prefix) => t.starts_with(prefix),
        None => gio::content_type_is_a(t, want),
    }
}

fn content_type(info: &gio::FileInfo) -> String {
    if info.file_type() == gio::FileType::Directory {
        return "inode/directory".into();
    }
    info.attribute_string("standard::fast-content-type").unwrap_or_default().into()
}

/// How well a name matches: 0 is not at all.
fn score(name: &str, tokens: &[String], phrase: &str) -> u32 {
    let name = name.to_lowercase();
    if !tokens.iter().all(|t| name.contains(t)) {
        0
    } else if name == phrase {
        5
    } else if name.starts_with(phrase) {
        4
    } else if name.contains(phrase) {
        3
    } else {
        2
    }
}

/// The text around the first case-insensitive hit.
fn snippet(text: &str, phrase: &str) -> Option<String> {
    text.lines().find(|l| l.to_lowercase().contains(phrase)).map(|l| l.trim().chars().take(300).collect())
}

struct Hit {
    file: gio::File,
    info: gio::FileInfo,
    relevance: u32,
    snippet: Option<String>,
}
// SAFETY: a hit is built on the search thread and moved out whole; nothing keeps a
// second reference to `info`, and GObject reference counts are atomic.
unsafe impl Send for Hit {}

/// Cancels its search when dropped.
pub struct Search(Arc<AtomicBool>);
impl Drop for Search {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub fn start(query: Query, root: gio::File, recursive: bool, hidden: bool, store: gio::ListStore, on_done: impl Fn() + 'static) -> Search {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Hit>();
    let s = stop.clone();
    std::thread::spawn(move || walk(&query, root, recursive, hidden, &s, &tx));
    let s = stop.clone();
    // Draining on a timer groups results, so views update a few times a second.
    glib::timeout_add_local(Duration::from_millis(60), move || {
        if s.load(Ordering::Relaxed) {
            return glib::ControlFlow::Break;
        }
        let mut new = Vec::new();
        let ended = loop {
            match rx.try_recv() {
                Ok(h) => {
                    let item = FileItem::new(h.file, h.info);
                    item.imp().relevance.set(h.relevance);
                    item.imp().snippet.replace(h.snippet);
                    new.push(item);
                }
                Err(e) => break e == mpsc::TryRecvError::Disconnected,
            }
        };
        store.extend_from_slice(&new);
        if ended {
            on_done();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    Search(stop)
}

struct Entry {
    file: gio::File,
    path: Option<PathBuf>,
    name: String,
    is_dir: bool,
}

fn entries(dir: &gio::File) -> Vec<Entry> {
    if let Some(path) = dir.path().filter(|_| dir.is_native()) {
        // Much faster than GIO: no stat per file.
        return std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| {
            let path = e.path();
            Entry {
                file: gio::File::for_path(&path),
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: e.file_type().is_ok_and(|t| t.is_dir()),
                path: Some(path),
            }
        }).collect();
    }
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    let Ok(list) = dir.enumerate_children("standard::name,standard::display-name,standard::type", flags, gio::Cancellable::NONE) else {
        return Vec::new();
    };
    list.flatten().map(|i| Entry {
        file: dir.child(i.name()),
        path: None,
        name: i.display_name().into(),
        is_dir: i.file_type() == gio::FileType::Directory,
    }).collect()
}

// ponytail: single-threaded walk, no index. Use localsearch (Tracker) over D-Bus if huge homes feel slow.
fn walk(q: &Query, root: gio::File, recursive: bool, hidden: bool, stop: &AtomicBool, tx: &mpsc::Sender<Hit>) {
    const VIRTUAL: &[&str] = &["/proc", "/sys", "/dev", "/run"];
    const MAX_CONTENT: i64 = 10 << 20;
    let phrase = q.text.trim().to_lowercase();
    let tokens: Vec<String> = phrase.split_whitespace().map(String::from).collect();
    // Breadth first, so close matches show up early.
    let mut queue = VecDeque::from([root]);
    while let Some(dir) = queue.pop_front() {
        for e in entries(&dir) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if !hidden && e.name.starts_with('.') {
                continue;
            }
            let virt = e.path.as_ref().is_some_and(|p| VIRTUAL.iter().any(|v| p.as_os_str() == *v));
            if recursive && e.is_dir && !virt {
                queue.push_back(e.file.clone());
            }
            let mut relevance = if q.names || phrase.is_empty() { score(&e.name, &tokens, &phrase) } else { 0 };
            let look_inside = q.contents && !phrase.is_empty() && !e.is_dir && relevance == 0;
            if relevance == 0 && !look_inside {
                continue;
            }
            let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
            let Ok(info) = e.file.query_info(&attrs(&e.file), flags, gio::Cancellable::NONE) else { continue };
            if !q.accepts(&info) {
                continue;
            }
            let mut found = None;
            if look_inside {
                let regular = info.file_type() == gio::FileType::Regular;
                let t = content_type(&info);
                let texty = TYPES[6].2.iter().any(|w| type_matches(&t, w)) || gio::content_type_is_a(&t, "text/plain");
                let Some(path) = e.path.filter(|_| regular && texty && info.size() <= MAX_CONTENT) else { continue };
                let mut text = Vec::new();
                if std::fs::File::open(path).and_then(|mut f| f.read_to_end(&mut text)).is_err() {
                    continue;
                }
                found = snippet(&String::from_utf8_lossy(&text), &phrase);
                if found.is_none() {
                    continue;
                }
                relevance = 1;
            }
            if tx.send(Hit { file: e.file, info, relevance, snippet: found }).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoring() {
        let s = |n: &str, q: &str| score(n, &q.split_whitespace().map(String::from).collect::<Vec<_>>(), q);
        assert_eq!(s("Report 2024.pdf", "tax"), 0);
        assert!(s("report", "report") > s("Report.pdf", "report"));
        assert!(s("Report.pdf", "report") > s("my report.pdf", "report"));
        assert!(s("2024 big report", "report 2024") > 0);
    }

    #[test]
    fn walks_names_contents_and_types() {
        let d = std::env::temp_dir().join(format!("penguin-search-{}", std::process::id()));
        std::fs::create_dir_all(d.join("deep/er")).unwrap();
        std::fs::write(d.join("deep/er/needle.txt"), "x").unwrap();
        std::fs::write(d.join("deep/other.txt"), "hay\nhas a Needle here\n").unwrap();
        std::fs::write(d.join(".needle"), "x").unwrap();
        let run = |q: Query, recursive| {
            let (tx, rx) = mpsc::channel();
            walk(&q, gio::File::for_path(&d), recursive, false, &AtomicBool::new(false), &tx);
            drop(tx);
            rx.iter().count()
        };
        let q = Query { text: "needle".into(), names: true, ..Default::default() };
        assert_eq!(run(q.clone(), true), 1);
        assert_eq!(run(q.clone(), false), 0);
        assert_eq!(run(Query { contents: true, ..q.clone() }, true), 2);
        assert_eq!(run(Query { types: vec!["image/*".into()], ..q }, true), 0);
        assert_eq!(run(Query { types: vec!["inode/directory".into()], ..Default::default() }, true), 2);
        std::fs::remove_dir_all(d).unwrap();
    }
}
