//! Thumbnails (freedesktop.org cache) and the widget that draws file icons.
use crate::{config, file::FileItem};
use gtk::{gdk, gdk_pixbuf, gio, glib, graphene, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

const SIZE: i32 = 256;
const MAX_FILE: i64 = 50 << 20;
const MAX_JOBS: u32 = 4;

thread_local! {
    static QUEUE: RefCell<Vec<FileItem>> = const { RefCell::new(Vec::new()) };
    static RUNNING: Cell<u32> = const { Cell::new(0) };
}

/// Loads a thumbnail for an item on screen, creating it when needed.
pub fn request(item: &FileItem) {
    let imp = item.imp();
    let wanted = !item.is_dir()
        && !imp.thumb_tried.get()
        && item.info().file_type() == gio::FileType::Regular
        && config::allows("thumbnails", item.file());
    if wanted {
        // Last in, first out: what was just scrolled into view matters most.
        QUEUE.with_borrow_mut(|q| q.push(item.clone()));
        pump();
    }
}

fn pump() {
    while RUNNING.get() < MAX_JOBS {
        let Some(item) = QUEUE.with_borrow_mut(Vec::pop) else { return };
        // Skip what has scrolled away; it asks again when it's back.
        if item.imp().bound.get() == 0 || item.imp().thumb_tried.replace(true) {
            continue;
        }
        RUNNING.set(RUNNING.get() + 1);
        glib::spawn_future_local(async move {
            let (file, mime, mtime, size, sniff) =
                (item.target(), item.content_type(), item.modified(), item.size(), item.needs_sniff());
            let result = gio::spawn_blocking(move || {
                let mut mime = mime;
                if sniff
                    && let Some(t) = file
                        .query_info("standard::content-type", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
                        .ok()
                        .and_then(|i| i.content_type())
                {
                    mime = t.into();
                }
                let t = load(&file, &mime, mtime, size);
                (mime, t)
            })
            .await;
            RUNNING.set(RUNNING.get() - 1);
            if let Ok((mime, texture)) = result {
                let retyped = mime != item.content_type();
                item.set_content_type(Some(mime));
                if texture.is_some() || retyped {
                    item.imp().texture.replace(texture);
                    item.changed();
                }
            }
            pump();
        });
    }
}

fn load(file: &gio::File, mime: &str, mtime: i64, size: i64) -> Option<gdk::Texture> {
    let uri = file.uri();
    let hash = glib::compute_checksum_for_string(glib::ChecksumType::Md5, &uri)?;
    let cache = glib::user_cache_dir().join("thumbnails");
    let path = file.path()?;
    if path.starts_with(&cache) {
        return gdk::Texture::from_filename(&path).ok();
    }
    let fresh = |p: &Path| {
        let pixbuf = gdk_pixbuf::Pixbuf::from_file(p).ok()?;
        let stored = pixbuf.option("tEXt::Thumb::MTime")?;
        (stored.parse::<i64>() == Ok(mtime)).then(|| gdk::Texture::for_pixbuf(&pixbuf))
    };
    for dir in ["large", "x-large", "xx-large", "normal"] {
        let p = cache.join(dir).join(format!("{hash}.png"));
        if p.exists()
            && let Some(t) = fresh(&p)
        {
            return Some(t);
        }
    }
    let failed = cache.join("fail/penguin-file-manager").join(format!("{hash}.png"));
    if size > MAX_FILE && mime.starts_with("image/") || failed.exists() && fresh(&failed).is_some() {
        return None;
    }
    let made = create(&path, &uri, mime);
    let save = |pixbuf: &gdk_pixbuf::Pixbuf, target: &Path| {
        let dir = target.parent().unwrap();
        let _ = std::fs::create_dir_all(dir);
        // Written aside and renamed, as the specification asks.
        let temp = dir.join(format!(".{hash}.{}.tmp", std::process::id()));
        let options = [("tEXt::Thumb::URI", uri.as_str()), ("tEXt::Thumb::MTime", &mtime.to_string())];
        if pixbuf.savev(&temp, "png", &options).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
            let _ = std::fs::rename(&temp, target);
        }
    };
    match made {
        Made::Image(p) => {
            save(&p, &cache.join("large").join(format!("{hash}.png")));
            Some(gdk::Texture::for_pixbuf(&p))
        }
        // Remember failures so broken files aren't retried on every visit.
        Made::Failed => {
            if let Some(p) = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, 1, 1) {
                p.fill(0);
                save(&p, &failed);
            }
            None
        }
        Made::Unsupported => None,
    }
}

enum Made {
    Image(gdk_pixbuf::Pixbuf),
    Failed,
    Unsupported,
}

/// Content type → thumbnailer command line, from the installed `.thumbnailer` files.
fn thumbnailers() -> &'static HashMap<String, String> {
    static T: OnceLock<HashMap<String, String>> = OnceLock::new();
    T.get_or_init(|| {
        let mut map = HashMap::new();
        for dir in std::iter::once(glib::user_data_dir()).chain(glib::system_data_dirs()) {
            for e in std::fs::read_dir(dir.join("thumbnailers")).into_iter().flatten().flatten() {
                let k = glib::KeyFile::new();
                if k.load_from_file(e.path(), glib::KeyFileFlags::NONE).is_err() {
                    continue;
                }
                let get = |key| k.string("Thumbnailer Entry", key).map(|s| s.to_string());
                let Ok(exec) = get("Exec") else { continue };
                if get("TryExec").is_ok_and(|t| glib::find_program_in_path(t).is_none()) {
                    continue;
                }
                for mime in get("MimeType").unwrap_or_default().split(';').filter(|m| !m.is_empty()) {
                    map.entry(mime.to_string()).or_insert_with(|| exec.clone());
                }
            }
        }
        map
    })
}

fn create(path: &Path, uri: &str, mime: &str) -> Made {
    if let Some(exec) = thumbnailers().get(mime) {
        return run_thumbnailer(exec, path, uri).map_or(Made::Failed, Made::Image);
    }
    if mime.starts_with("image/") {
        return match gdk_pixbuf::Pixbuf::from_file_at_scale(path, SIZE, SIZE, true) {
            Ok(p) => Made::Image(p.apply_embedded_orientation().unwrap_or(p)),
            Err(_) => Made::Failed,
        };
    }
    Made::Unsupported
}

fn run_thumbnailer(exec: &str, path: &Path, uri: &str) -> Option<gdk_pixbuf::Pixbuf> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = glib::user_runtime_dir().join(format!("penguin-thumb-{}-{n}", std::process::id()));
    std::fs::create_dir(&dir).ok()?;
    let out = dir.join("out.png");
    let mut args = Vec::new();
    for word in glib::shell_parse_argv(exec).ok()? {
        let word = word.to_string_lossy();
        args.push(match &*word {
            "%i" => path.as_os_str().to_owned(),
            "%o" => out.as_os_str().to_owned(),
            w => w.replace("%u", uri).replace("%s", &SIZE.to_string()).into(),
        });
    }
    // Thumbnailers parse untrusted files: confine them where bubblewrap is available.
    // glycin's sandbox themselves and can't nest.
    let sandbox = glib::find_program_in_path("bwrap").filter(|_| !exec.contains("glycin"));
    let mut cmd = match sandbox {
        Some(bwrap) => {
            let mut c = Command::new(bwrap);
            c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
            c.arg("--ro-bind").arg(path).arg(path).arg("--bind").arg(&dir).arg(&dir);
            c.args(["--unshare-all", "--die-with-parent", "--new-session"]).args(&args);
            c
        }
        None => {
            let mut c = Command::new(args.first()?);
            c.args(&args[1..]);
            c
        }
    };
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let result = child.ok().and_then(|mut child| {
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success().then_some(()),
                Ok(None) if start.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_millis(15)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        }?;
        gdk_pixbuf::Pixbuf::from_file_at_scale(&out, SIZE, SIZE, true).ok()
    });
    let _ = std::fs::remove_dir_all(dir);
    result
}

/// Width and height, for the properties dialog.
pub fn image_size(path: PathBuf) -> Option<(i32, i32)> {
    gdk_pixbuf::Pixbuf::file_info(path).map(|(_, w, h)| (w, h))
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FileImage {
        pub paintable: RefCell<Option<gdk::Paintable>>,
        pub is_thumb: Cell<bool>,
        pub size: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileImage {
        const NAME: &'static str = "PenguinFileImage";
        type Type = super::FileImage;
        type ParentType = gtk::Widget;
        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("fileimage");
            klass.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
    }
    impl ObjectImpl for FileImage {}

    impl FileImage {
        /// Icons are square; thumbnails keep their shape and aren't enlarged.
        fn dimensions(&self) -> (i32, i32) {
            let size = self.size.get();
            match &*self.paintable.borrow() {
                Some(p) if self.is_thumb.get() => {
                    let (w, h) = (p.intrinsic_width().max(1) as f64, p.intrinsic_height().max(1) as f64);
                    let scale = (size as f64 / w.max(h)).min(1.0);
                    (((w * scale) as i32).max(1), ((h * scale) as i32).max(1))
                }
                _ => (size, size),
            }
        }
    }

    impl WidgetImpl for FileImage {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let (w, h) = self.dimensions();
            let v = if orientation == gtk::Orientation::Horizontal { w } else { h };
            (v, v, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(p) = &*self.paintable.borrow() {
                let (w, h) = (self.obj().width() as f64, self.obj().height() as f64);
                if self.is_thumb.get() {
                    // Checkerboard, seen only through transparent images.
                    let square = |x: f32, y: f32, s: f32| graphene::Rect::new(x, y, s, s);
                    snapshot.append_color(&gdk::RGBA::WHITE, &graphene::Rect::new(0.0, 0.0, w as f32, h as f32));
                    snapshot.push_repeat(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32), Some(&square(0.0, 0.0, 32.0)));
                    let grey = gdk::RGBA::new(0.86, 0.86, 0.86, 1.0);
                    snapshot.append_color(&grey, &square(0.0, 0.0, 16.0));
                    snapshot.append_color(&grey, &square(16.0, 16.0, 16.0));
                    snapshot.pop();
                }
                match p.downcast_ref::<gdk::Texture>() {
                    Some(t) if t.width() as f64 > w => {
                        let rect = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
                        snapshot.append_scaled_texture(t, gtk::gsk::ScalingFilter::Trilinear, &rect);
                    }
                    _ => p.snapshot(snapshot, w, h),
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct FileImage(ObjectSubclass<imp::FileImage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl FileImage {
    pub fn new(size: i32) -> Self {
        let o: Self = glib::Object::new();
        o.imp().size.set(size);
        o.add_css_class("file-image");
        o.set_halign(gtk::Align::Center);
        o.set_valign(gtk::Align::Center);
        o
    }

    pub fn show(&self, item: &FileItem) {
        let imp = self.imp();
        let texture = item.imp().texture.borrow().clone();
        let thumb = texture.is_some();
        let paintable = texture.map(|t| t.upcast::<gdk::Paintable>()).unwrap_or_else(|| {
            gtk::IconTheme::for_display(&self.display())
                .lookup_by_gicon(
                    &item.icon(),
                    imp.size.get(),
                    self.scale_factor(),
                    self.direction(),
                    gtk::IconLookupFlags::PRELOAD,
                )
                .upcast()
        });
        imp.is_thumb.set(thumb);
        imp.paintable.replace(Some(paintable));
        if thumb { self.add_css_class("thumbnail") } else { self.remove_css_class("thumbnail") }
        self.queue_resize();
    }
}
