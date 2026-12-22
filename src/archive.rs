//! Compress and extract through gnome-autoar, the library Nautilus uses.
use crate::{dialogs, file::{exists, split_ext}, ops};
use gtk::{gio, glib, glib::translate::*, prelude::*};
use std::{ffi::{c_char, c_int}, sync::{Arc, Mutex}, time::{Duration, Instant}};

mod ffi {
    use super::*;
    use gio::ffi::{GCancellable, GFile};
    use glib::{ffi::GList, gobject_ffi::GObject};
    #[link(name = "gnome-autoar-0")]
    unsafe extern "C" {
        pub fn autoar_compressor_new(files: *mut GList, output: *mut GFile, format: c_int, filter: c_int, top: c_int) -> *mut GObject;
        pub fn autoar_compressor_set_output_is_dest(c: *mut GObject, v: c_int);
        pub fn autoar_compressor_set_passphrase(c: *mut GObject, p: *const c_char);
        pub fn autoar_compressor_get_size(c: *mut GObject) -> u64;
        pub fn autoar_compressor_start(c: *mut GObject, cancel: *mut GCancellable);
        pub fn autoar_extractor_new(file: *mut GFile, output: *mut GFile) -> *mut GObject;
        pub fn autoar_extractor_get_total_size(e: *mut GObject) -> u64;
        pub fn autoar_extractor_start(e: *mut GObject, cancel: *mut GCancellable);
    }
}

/// (label, extension, AutoarFormat, AutoarFilter, can encrypt)
pub const FORMATS: &[(&str, &str, i32, i32, bool)] = &[
    ("ZIP (.zip)", ".zip", 1, 1, true),
    ("TAR.XZ (.tar.xz)", ".tar.xz", 2, 5, false),
    ("TAR.GZ (.tar.gz)", ".tar.gz", 2, 3, false),
    ("7Z (.7z)", ".7z", 4, 1, false),
];

pub fn is_archive(content_type: &str) -> bool {
    const TYPES: &[&str] = &[
        "application/zip", "application/x-7z-compressed", "application/x-tar", "application/gzip", "application/x-gzip",
        "application/x-xz", "application/x-bzip", "application/x-bzip2", "application/bzip2", "application/zstd",
        "application/x-zstd", "application/x-cpio", "application/vnd.rar", "application/x-rar", "application/x-lzma",
        "application/x-lzip", "application/x-lha", "application/x-xar", "application/x-compress",
        "application/x-cd-image", "application/vnd.efi.iso",
    ];
    TYPES.contains(&content_type) || content_type.ends_with("compressed-tar")
}

/// Reports progress of `o` to the job list and records how it ended.
fn watch(o: &glib::Object, id: u64, total: unsafe extern "C" fn(*mut glib::gobject_ffi::GObject) -> u64) -> Arc<Mutex<Option<String>>> {
    let last = Mutex::new(Instant::now());
    o.connect("progress", false, move |v| {
        let mut last = last.lock().unwrap();
        if last.elapsed() < Duration::from_millis(100) {
            return None;
        }
        *last = Instant::now();
        let obj = v[0].get::<glib::Object>().ok()?;
        let done = v[1].get::<u64>().ok()?;
        let total = unsafe { total(obj.as_ptr()) };
        let fraction = (total > 0).then(|| (done as f64 / total as f64).min(1.0));
        let text = format!("{} / {}", glib::format_size(done), glib::format_size(total));
        glib::MainContext::default().invoke(move || ops::update_job(id, text, fraction));
        None
    });
    let error = Arc::new(Mutex::new(None));
    let e = error.clone();
    o.connect("error", false, move |v| {
        *e.lock().unwrap() = Some(v[1].get::<glib::Error>().map_or("Unknown error".into(), |e| e.message().to_string()));
        None
    });
    error
}

/// Runs autoar on a thread of its own: only then does it use what signal handlers return.
fn in_thread<T: Send + 'static>(id: u64, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (wake, woken) = ops::async_oneshot();
    std::thread::spawn(move || {
        let _ = tx.send(work());
        wake();
    });
    glib::spawn_future_local(async move {
        woken.await;
        ops::finish_job(id);
        if let Ok(r) = rx.recv() {
            done(r);
        }
    });
}

pub fn compress(files: &[gio::File], output: gio::File, format: usize, passphrase: &str, done: impl FnOnce(gio::File) + 'static) {
    let (_, _, fmt, filter, _) = FORMATS[format];
    let name = output.basename().unwrap_or_default().display().to_string();
    let (id, cancel) = ops::start_job(&format!("Compressing into “{name}”"));
    let (files, pass, out) = (files.to_vec(), passphrase.to_string(), output.clone());
    let work = move || unsafe {
        let list: glib::List<gio::File> = files.into_iter().collect();
        let o: glib::Object = from_glib_full(ffi::autoar_compressor_new(list.as_ptr() as *mut _, out.to_glib_none().0, fmt, filter, 0));
        ffi::autoar_compressor_set_output_is_dest(o.as_ptr(), 1);
        if !pass.is_empty() {
            ffi::autoar_compressor_set_passphrase(o.as_ptr(), pass.to_glib_none().0);
        }
        let error = watch(&o, id, ffi::autoar_compressor_get_size);
        ffi::autoar_compressor_start(o.as_ptr(), cancel.to_glib_none().0);
        let error = error.lock().unwrap().take();
        if error.is_some() || cancel.is_cancelled() {
            // The name was free when we started, so this is our own unfinished file.
            let _ = out.delete(gio::Cancellable::NONE);
        }
        (error, cancel.is_cancelled())
    };
    in_thread(id, work, move |(error, cancelled)| match error {
        _ if cancelled => {}
        Some(e) => dialogs::error("Could Not Compress Files", &e),
        None => done(output),
    });
}

pub fn extract(archive: gio::File, dir: gio::File, done: impl FnOnce(Vec<gio::File>) + 'static) {
    let name = archive.basename().unwrap_or_default().display().to_string();
    let (id, cancel) = ops::start_job(&format!("Extracting “{name}”"));
    let label = name.clone();
    let work = move || unsafe {
        let o: glib::Object = from_glib_full(ffi::autoar_extractor_new(archive.to_glib_none().0, dir.to_glib_none().0));
        let output = Arc::new(Mutex::new(None::<gio::File>));
        let out = output.clone();
        // Extract under a free name instead of over existing files.
        o.connect("decide-destination", false, move |v| {
            let mut target = v[1].get::<gio::File>().ok()?;
            if let (Some(parent), Some(name)) = (target.parent(), target.basename()) {
                let name = name.to_string_lossy();
                let (stem, ext) = split_ext(&name);
                let mut n = 1;
                while exists(&target) {
                    n += 1;
                    target = parent.child(format!("{stem} ({n}){ext}"));
                }
            }
            *out.lock().unwrap() = Some(target.clone());
            Some(target.upcast::<glib::Object>().to_value())
        });
        let c = cancel.clone();
        o.connect("request-passphrase", false, move |_| {
            let name = name.clone();
            let answer = ops::ask(None, move |w, tx| dialogs::passphrase(&w, &name, tx));
            if answer.is_none() {
                c.cancel();
            }
            Some(answer.to_value())
        });
        let error = watch(&o, id, ffi::autoar_extractor_get_total_size);
        ffi::autoar_extractor_start(o.as_ptr(), cancel.to_glib_none().0);
        let error = error.lock().unwrap().take();
        let output = output.lock().unwrap().take();
        (error, output, cancel.is_cancelled())
    };
    in_thread(id, work, move |(error, output, cancelled)| match error {
        _ if cancelled => {}
        Some(e) => dialogs::error(&format!("Could Not Extract “{label}”"), &e),
        None => done(output.into_iter().collect()),
    });
}
