//! File operations on worker threads, with progress, conflicts, and undo.
use crate::{dialogs, file::{copy_name, exists}, starred};
use gtk::{gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Copy,
    /// Also single renames.
    Move,
    /// Batch rename: targets may collide with other sources.
    Rename,
    Link,
    Trash,
    Delete,
    /// Sources are `trash:///` entries.
    Restore,
    /// Sources are the original locations of trashed files.
    Untrash,
    NewFolder,
}

#[derive(Clone, Debug)]
pub struct Op {
    pub kind: Kind,
    /// (source, target). For NewFolder, the source is the folder to create.
    pub items: Vec<(gio::File, Option<gio::File>)>,
}

impl Op {
    pub fn on(kind: Kind, files: impl IntoIterator<Item = gio::File>) -> Self {
        Self { kind, items: files.into_iter().map(|f| (f, None)).collect() }
    }
    pub fn pairs(kind: Kind, pairs: impl IntoIterator<Item = (gio::File, gio::File)>) -> Self {
        Self { kind, items: pairs.into_iter().map(|(a, b)| (a, Some(b))).collect() }
    }
    /// Copy, move or link `files` into `dir`.
    pub fn into_dir(kind: Kind, files: &[gio::File], dir: &gio::File) -> Self {
        Self::pairs(
            kind,
            files.iter().filter_map(|f| {
                let name = f.basename()?;
                let mut target = dir.child(&name);
                if kind == Kind::Link {
                    let name = name.to_string_lossy();
                    let mut n = 1;
                    while exists(&target) {
                        target = dir.child(if n == 1 { format!("Link to {name}") } else { format!("Link to {name} ({n})") });
                        n += 1;
                    }
                }
                Some((f.clone(), target))
            }),
        )
    }
}

// ---------------------------------------------------------------- jobs (progress list)

pub struct Job {
    pub id: u64,
    pub title: String,
    pub detail: String,
    /// `None` while the total is unknown.
    pub fraction: Option<f64>,
    pub cancellable: gio::Cancellable,
    pub finished: bool,
    _hold: Option<gio::ApplicationHoldGuard>,
    started: Instant,
}

type Listener = Box<dyn Fn() -> bool>;

thread_local! {
    pub static JOBS: RefCell<Vec<Job>> = const { RefCell::new(Vec::new()) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
    static UNDO: RefCell<Vec<Step>> = const { RefCell::new(Vec::new()) };
    static REDO: RefCell<Vec<Step>> = const { RefCell::new(Vec::new()) };
}

/// `f` returns false once its owner is gone.
pub fn on_jobs_changed(f: impl Fn() -> bool + 'static) {
    LISTENERS.with_borrow_mut(|l| l.push(Box::new(f)));
}
fn notify() {
    LISTENERS.with_borrow_mut(|l| l.retain(|f| f()));
}

pub fn start_job(title: &str) -> (u64, gio::Cancellable) {
    let id = NEXT.replace(NEXT.get() + 1);
    let cancellable = gio::Cancellable::new();
    JOBS.with_borrow_mut(|j| {
        j.push(Job {
            id,
            title: title.into(),
            detail: "Preparing…".into(),
            fraction: None,
            cancellable: cancellable.clone(),
            finished: false,
            _hold: gio::Application::default().map(|a| a.hold()),
            started: Instant::now(),
        })
    });
    notify();
    (id, cancellable)
}

pub fn update_job(id: u64, detail: String, fraction: Option<f64>) {
    JOBS.with_borrow_mut(|j| {
        if let Some(j) = j.iter_mut().find(|j| j.id == id && !j.finished) {
            j.detail = detail;
            j.fraction = fraction;
        }
    });
    notify();
}

pub fn finish_job(id: u64) {
    let mut note = None;
    JOBS.with_borrow_mut(|j| {
        if let Some(j) = j.iter_mut().find(|j| j.id == id) {
            j.finished = true;
            j._hold = None;
            j.fraction = Some(1.0);
            j.detail = if j.cancellable.is_cancelled() { "Cancelled" } else { "Completed" }.into();
            if !j.cancellable.is_cancelled() && j.started.elapsed() > Duration::from_secs(10) {
                note = Some(j.title.clone());
            }
        }
    });
    if let (Some(title), Some(app)) = (note, gio::Application::default())
        && parent().is_none_or(|w| !w.is_active())
    {
        let n = gio::Notification::new("File Operation Completed");
        n.set_body(Some(&title));
        app.send_notification(Some(&format!("job-{id}")), &n);
    }
    notify();
    glib::timeout_add_local_once(Duration::from_secs(4), move || {
        JOBS.with_borrow_mut(|j| j.retain(|j| j.id != id));
        notify();
    });
}

pub fn parent() -> Option<gtk::Window> {
    gio::Application::default().and_downcast::<gtk::Application>()?.active_window()
}

// ---------------------------------------------------------------- undo

struct Step {
    label: String,
    undo: Op,
    redo: Op,
}

#[derive(Clone, Copy, PartialEq)]
enum History {
    New,
    Undo,
    Redo,
}

pub fn undo_label() -> Option<String> {
    UNDO.with_borrow(|u| u.last().map(|s| s.label.clone()))
}
pub fn redo_label() -> Option<String> {
    REDO.with_borrow(|u| u.last().map(|s| s.label.clone()))
}

pub fn undo(done: impl FnOnce(Vec<gio::File>) + 'static) {
    if let Some(step) = UNDO.with_borrow_mut(Vec::pop) {
        start(step.undo.clone(), History::Undo, Some(step), Box::new(done));
    }
}
pub fn redo(done: impl FnOnce(Vec<gio::File>) + 'static) {
    if let Some(step) = REDO.with_borrow_mut(Vec::pop) {
        start(step.redo.clone(), History::Redo, Some(step), Box::new(done));
    }
}

/// Undo and redo for what an operation really did.
fn invert(kind: Kind, done: &[(gio::File, gio::File)]) -> Option<Step> {
    if done.is_empty() {
        return None;
    }
    let srcs = || done.iter().map(|d| d.0.clone());
    let dsts = || done.iter().map(|d| d.1.clone());
    let back = || done.iter().map(|d| (d.1.clone(), d.0.clone()));
    let again = Op::pairs(kind, done.iter().cloned());
    let (undo, redo, verb) = match kind {
        Kind::Copy => (Op::on(Kind::Trash, dsts()), again, "Copy"),
        Kind::Link => (Op::on(Kind::Trash, dsts()), again, "Create Link"),
        Kind::Move | Kind::Rename => {
            let rename = done.iter().all(|(a, b)| match (a.parent(), b.parent()) {
                (Some(a), Some(b)) => a.equal(&b),
                _ => false,
            });
            (Op::pairs(kind, back()), again, if rename { "Rename" } else { "Move" })
        }
        Kind::Trash => (Op::on(Kind::Untrash, srcs()), Op::on(Kind::Trash, srcs()), "Move to Trash"),
        Kind::Restore | Kind::Untrash => (Op::on(Kind::Trash, dsts()), Op::on(Kind::Untrash, dsts()), "Restore From Trash"),
        Kind::NewFolder => (Op::on(Kind::Trash, srcs()), Op::on(kind, srcs()), "Create Folder"),
        Kind::Delete => return None,
    };
    Some(Step { label: verb.into(), undo, redo })
}

// ---------------------------------------------------------------- running

fn title(op: &Op) -> String {
    let name = |f: &gio::File| f.basename().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let what = match &op.items[..] {
        [(f, _)] => format!("“{}”", name(f)),
        many => format!("{} files", many.len()),
    };
    let dest = || {
        let d = op.items.first().and_then(|i| i.1.as_ref()).and_then(|f| f.parent());
        d.map_or(String::new(), |d| format!(" to “{}”", name(&d)))
    };
    match op.kind {
        Kind::Copy => format!("Copying {what}{}", dest()),
        Kind::Move => format!("Moving {what}{}", dest()),
        Kind::Rename => format!("Renaming {what}"),
        Kind::Link => format!("Linking {what}"),
        Kind::Trash => format!("Trashing {what}"),
        Kind::Delete => format!("Deleting {what}"),
        Kind::Restore | Kind::Untrash => format!("Restoring {what}"),
        Kind::NewFolder => format!("Creating {what}"),
    }
}

/// Runs `op` in the background; `done` gets the files that now exist because of it.
pub fn run(op: Op, done: impl FnOnce(Vec<gio::File>) + 'static) {
    start(op, History::New, None, Box::new(done));
}

fn start(op: Op, history: History, step: Option<Step>, done: Box<dyn FnOnce(Vec<gio::File>)>) {
    if op.items.is_empty() {
        return;
    }
    let (id, cancel) = start_job(&title(&op));
    glib::spawn_future_local(async move {
        let kind = op.kind;
        // A thread of its own: these can block for a long time on user answers.
        let (tx, rx) = mpsc::channel();
        let (wake_tx, wake) = async_oneshot();
        std::thread::spawn(move || {
            let mut w = Worker::new(id, cancel, Box::new(GuiPrompt));
            let _ = w.run(&op);
            let _ = tx.send(w.done);
            wake_tx();
        });
        wake.await;
        let results = rx.recv().unwrap_or_default();
        finish_job(id);
        if matches!(kind, Kind::Move | Kind::Rename) {
            for (a, b) in &results {
                starred::moved(&a.uri(), &b.uri());
            }
        }
        match (history, step) {
            (History::New, _) => {
                if let Some(s) = invert(kind, &results) {
                    UNDO.with_borrow_mut(|u| u.push(s));
                    REDO.with_borrow_mut(Vec::clear);
                }
            }
            // A step that did nothing (cancelled, files gone) is dropped.
            (_, Some(s)) if !results.is_empty() => {
                if history == History::Undo { &REDO } else { &UNDO }.with_borrow_mut(|u| u.push(s))
            }
            _ => {}
        }
        notify();
        let gone = matches!(kind, Kind::Trash | Kind::Delete);
        done(if gone { Vec::new() } else { results.into_iter().map(|r| r.1).collect() });
    });
}

/// Completes the future on the main loop when the closure is called from a thread.
pub fn async_oneshot() -> (impl FnOnce() + Send, impl Future<Output = ()>) {
    let c = gio::Cancellable::new();
    let f = c.future();
    (move || glib::MainContext::default().invoke(move || c.cancel()), f)
}

pub struct Cancelled;
type Res<T> = Result<T, Cancelled>;

#[derive(Clone, Debug, PartialEq)]
pub enum Conflict {
    Cancel,
    Skip,
    /// Replaces files, merges folders.
    Replace,
    Rename(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Problem {
    Cancel,
    Skip,
    SkipAll,
    Retry,
}

/// How a worker asks for decisions. Called on the worker thread; may block.
pub trait Prompt: Send {
    /// The bool is "apply to all".
    fn conflict(&self, src: gio::File, dst: gio::File, merge: bool) -> (Conflict, bool);
    fn problem(&self, title: String, body: String) -> Problem;
    fn delete_instead(&self, count: usize, reason: String) -> bool;
}

struct GuiPrompt;

pub fn ask<T: Send + 'static>(default: T, f: impl FnOnce(gtk::Window, mpsc::Sender<T>) + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    glib::MainContext::default().invoke(move || {
        if let Some(w) = parent() {
            f(w, tx);
        }
    });
    // The sender is dropped, and this unblocks, if there's no window to ask in.
    rx.recv().unwrap_or(default)
}

impl Prompt for GuiPrompt {
    fn conflict(&self, src: gio::File, dst: gio::File, merge: bool) -> (Conflict, bool) {
        ask((Conflict::Cancel, true), move |w, tx| dialogs::conflict(&w, src, dst, merge, tx))
    }
    fn problem(&self, title: String, body: String) -> Problem {
        ask(Problem::Cancel, move |w, tx| dialogs::problem(&w, &title, &body, tx))
    }
    fn delete_instead(&self, count: usize, reason: String) -> bool {
        ask(false, move |w, tx| dialogs::delete_instead(&w, count, &reason, tx))
    }
}

struct Worker {
    id: u64,
    cancel: gio::Cancellable,
    prompt: Box<dyn Prompt>,
    total: u64,
    current: u64,
    started: Instant,
    reported: Option<Instant>,
    file_conflicts: Option<Conflict>,
    dir_conflicts: Option<Conflict>,
    skip_errors: bool,
    /// Top-level results that can be undone without losing anything.
    done: Vec<(gio::File, gio::File)>,
}

const NOFOLLOW: gio::FileQueryInfoFlags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;

fn display(f: &gio::File) -> String {
    f.basename().map_or_else(|| f.uri().into(), |n| n.to_string_lossy().into_owned())
}

/// Whether a transfer removed/finished everything it was asked to.
type Complete = bool;

impl Worker {
    fn new(id: u64, cancel: gio::Cancellable, prompt: Box<dyn Prompt>) -> Self {
        Self {
            id,
            cancel,
            prompt,
            total: 0,
            current: 0,
            started: Instant::now(),
            reported: None,
            file_conflicts: None,
            dir_conflicts: None,
            skip_errors: false,
            done: Vec::new(),
        }
    }

    fn check(&self) -> Res<()> {
        if self.cancel.is_cancelled() { Err(Cancelled) } else { Ok(()) }
    }

    fn report(&mut self, extra: u64) {
        if self.reported.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) {
            return;
        }
        self.reported = Some(Instant::now());
        let (done, total) = ((self.current + extra).min(self.total), self.total);
        if total == 0 {
            return;
        }
        let secs = self.started.elapsed().as_secs_f64();
        let mut text = format!("{} / {}", glib::format_size(done), glib::format_size(total));
        if secs > 1.0 && done > 0 {
            let rate = done as f64 / secs;
            text += &format!(" — {} left ({}/s)", duration((total - done) as f64 / rate), glib::format_size(rate as u64));
        }
        let (id, fraction) = (self.id, done as f64 / total as f64);
        glib::MainContext::default().invoke(move || update_job(id, text, Some(fraction)));
    }

    /// `true` means try again, `false` means skip.
    fn problem(&mut self, what: &str, file: &gio::File, error: &glib::Error) -> Res<bool> {
        if error.matches(gio::IOErrorEnum::Cancelled) {
            return Err(Cancelled);
        }
        if self.skip_errors {
            return Ok(false);
        }
        match self.prompt.problem(format!("Error While {what} “{}”", display(file)), error.message().into()) {
            Problem::Cancel => {
                self.cancel.cancel();
                Err(Cancelled)
            }
            Problem::Retry => Ok(true),
            Problem::Skip => Ok(false),
            Problem::SkipAll => {
                self.skip_errors = true;
                Ok(false)
            }
        }
    }

    /// Repeats `f` until it works or the user gives up on it.
    fn attempt(&mut self, what: &str, file: &gio::File, mut f: impl FnMut(&gio::Cancellable) -> Result<(), glib::Error>) -> Res<bool> {
        loop {
            self.check()?;
            match f(&self.cancel) {
                Ok(()) => return Ok(true),
                Err(e) if !self.problem(what, file, &e)? => return Ok(false),
                Err(_) => {}
            }
        }
    }

    fn run(&mut self, op: &Op) -> Res<()> {
        match op.kind {
            Kind::Copy | Kind::Move => {
                for (src, _) in &op.items {
                    self.check()?;
                    if let Ok((size, ..)) = src.measure_disk_usage(gio::FileMeasureFlags::APPARENT_SIZE, Some(&self.cancel), None) {
                        self.total += size;
                    }
                }
                self.started = Instant::now();
                for (src, dst) in &op.items {
                    let Some(dst) = dst else { continue };
                    self.transfer(src, dst, op.kind == Kind::Move, true)?;
                }
            }
            Kind::Rename => self.rename_all(&op.items)?,
            Kind::Link => {
                for (src, dst) in &op.items {
                    let (Some(dst), Some(path)) = (dst, src.path()) else { continue };
                    if self.attempt("Linking", src, |c| dst.make_symbolic_link(&path, Some(c)))? {
                        self.done.push((src.clone(), dst.clone()));
                    }
                }
            }
            Kind::Trash => self.trash(&op.items)?,
            Kind::Delete => {
                for (src, _) in &op.items {
                    if self.delete(src)? {
                        self.done.push((src.clone(), src.clone()));
                    }
                }
            }
            Kind::Restore => {
                for (src, _) in &op.items {
                    let info = src.query_info("trash::orig-path", NOFOLLOW, Some(&self.cancel));
                    match info.map(|i| i.attribute_byte_string("trash::orig-path")) {
                        Ok(Some(path)) => self.restore(src, &gio::File::for_path(path.as_str()))?,
                        Ok(None) => {}
                        Err(e) => drop(self.problem("Restoring", src, &e)?),
                    }
                }
            }
            Kind::Untrash => {
                let found = self.find_in_trash(&op.items);
                for (trashed, orig) in found {
                    self.restore(&trashed, &orig)?;
                }
            }
            Kind::NewFolder => {
                for (f, _) in &op.items {
                    if self.attempt("Creating", f, |c| f.make_directory(Some(c)))? {
                        self.done.push((f.clone(), f.clone()));
                    }
                }
            }
        }
        Ok(())
    }

    fn conflict(&mut self, src: &gio::File, dst: &gio::File, merge: bool) -> Res<Conflict> {
        let saved = if merge { &self.dir_conflicts } else { &self.file_conflicts };
        if let Some(c) = saved {
            return Ok(c.clone());
        }
        let (answer, all) = self.prompt.conflict(src.clone(), dst.clone(), merge);
        if answer == Conflict::Cancel {
            self.cancel.cancel();
            return Err(Cancelled);
        }
        // A new name can't apply to more than one file.
        if all && !matches!(answer, Conflict::Rename(_)) {
            *(if merge { &mut self.dir_conflicts } else { &mut self.file_conflicts }) = Some(answer.clone());
        }
        Ok(answer)
    }

    /// Copies or moves one file or tree.
    fn transfer(&mut self, src: &gio::File, dst: &gio::File, is_move: bool, top: bool) -> Res<Complete> {
        const WANT: &str = "standard::type,standard::size,id::file";
        let what = if is_move { "Moving" } else { "Copying" };
        let mut dst = dst.clone();
        let mut attempt = 1;
        loop {
            self.check()?;
            let info = match src.query_info(WANT, NOFOLLOW, Some(&self.cancel)) {
                Ok(i) => i,
                Err(e) if self.problem(what, src, &e)? => continue,
                Err(_) => return Ok(false),
            };
            let is_dir = info.file_type() == gio::FileType::Directory;
            let mut flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
            let (mut merge, mut replaced) = (false, false);

            if let Ok(old) = dst.query_info(WANT, NOFOLLOW, Some(&self.cancel)) {
                let id = |i: &gio::FileInfo| i.attribute_string("id::file");
                if attempt > 1 || src.equal(&dst) || (id(&info).is_some() && id(&info) == id(&old)) {
                    // Copying onto itself duplicates; moving onto itself is a no-op.
                    if is_move {
                        return Ok(false);
                    }
                    let (Some(name), Some(dir)) = (src.basename(), dst.parent()) else { return Ok(false) };
                    dst = dir.child(copy_name(&name.to_string_lossy(), is_dir, attempt));
                    attempt += 1;
                    continue;
                }
                let old_dir = old.file_type() == gio::FileType::Directory;
                merge = is_dir && old_dir;
                match self.conflict(src, &dst, merge)? {
                    Conflict::Cancel => return Err(Cancelled),
                    Conflict::Skip => return Ok(false),
                    Conflict::Rename(name) => {
                        let Some(dir) = dst.parent() else { return Ok(false) };
                        dst = dir.child(name);
                        continue;
                    }
                    Conflict::Replace if merge => {}
                    // Never destroy a tree to make room for a file, or the reverse.
                    Conflict::Replace if is_dir || old_dir => {
                        let target = dst.clone();
                        if !self.attempt("Replacing", &target, |c| target.trash(Some(c)))? {
                            return Ok(false);
                        }
                    }
                    Conflict::Replace => flags |= gio::FileCopyFlags::OVERWRITE,
                }
                replaced = true;
            }
            if is_dir && (dst.equal(src) || dst.has_prefix(src)) {
                let e = glib::Error::new(gio::IOErrorEnum::Failed, "A folder cannot be placed inside itself.");
                self.problem(what, src, &e)?;
                return Ok(false);
            }

            if is_move && !merge {
                match src.move_(&dst, flags | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE, Some(&self.cancel), None) {
                    Ok(()) => {
                        self.current += info.size() as u64;
                        self.report(0);
                        if top && !replaced {
                            self.done.push((src.clone(), dst));
                        }
                        return Ok(true);
                    }
                    // Another file system: copy, then delete.
                    Err(e)
                        if e.matches(gio::IOErrorEnum::NotSupported)
                            || e.matches(gio::IOErrorEnum::WouldRecurse)
                            || e.matches(gio::IOErrorEnum::WouldMerge) => {}
                    Err(e) if self.problem(what, src, &e)? => continue,
                    Err(_) => return Ok(false),
                }
            }

            let complete = if is_dir {
                if !merge && !self.attempt(what, src, |c| dst.make_directory(Some(c)))? {
                    return Ok(false);
                }
                if top && !replaced {
                    // Recorded early so a cancelled copy can still be undone.
                    self.done.push((src.clone(), dst.clone()));
                }
                let mut complete = true;
                for name in self.children(what, src)? {
                    match name {
                        Some(name) => complete &= self.transfer(&src.child(&name), &dst.child(&name), is_move, false)?,
                        None => complete = false,
                    }
                }
                if !merge {
                    let _ = src.copy_attributes(&dst, flags, Some(&self.cancel));
                }
                complete
            } else {
                let cancel = self.cancel.clone();
                let result = src.copy(&dst, flags, Some(&cancel), Some(&mut |now, _| self.report(now as u64)));
                match result {
                    Ok(()) => {
                        self.current += info.size() as u64;
                        self.report(0);
                        if top && !replaced {
                            self.done.push((src.clone(), dst.clone()));
                        }
                        true
                    }
                    Err(e) => {
                        // Don't leave half a file, but never remove one that isn't ours.
                        if !replaced && !e.matches(gio::IOErrorEnum::Exists) {
                            let _ = dst.delete(gio::Cancellable::NONE);
                        }
                        if self.problem(what, src, &e)? {
                            continue;
                        }
                        false
                    }
                }
            };
            // Only what arrived in full may be removed from the source.
            if is_move && complete {
                return self.attempt("Removing", src, |c| src.delete(Some(c)));
            }
            return Ok(complete);
        }
    }

    /// Names inside `dir`; a `None` entry marks a listing that failed.
    fn children(&mut self, what: &str, dir: &gio::File) -> Res<Vec<Option<std::path::PathBuf>>> {
        let mut names = Vec::new();
        let ok = self.attempt(what, dir, |c| {
            names.clear();
            for info in dir.enumerate_children("standard::name", NOFOLLOW, Some(c))? {
                names.push(Some(info?.name()));
            }
            Ok(())
        })?;
        if !ok {
            names.push(None);
        }
        Ok(names)
    }

    fn delete(&mut self, file: &gio::File) -> Res<Complete> {
        self.check()?;
        match file.delete(Some(&self.cancel)) {
            Ok(()) => return Ok(true),
            Err(e) if e.matches(gio::IOErrorEnum::NotEmpty) => {}
            Err(e) if self.problem("Deleting", file, &e)? => return self.delete(file),
            Err(_) => return Ok(false),
        }
        let mut complete = true;
        for name in self.children("Deleting", file)? {
            complete &= match name {
                Some(n) => self.delete(&file.child(n))?,
                None => false,
            };
        }
        if !complete {
            return Ok(false);
        }
        self.attempt("Deleting", file, |c| file.delete(Some(c)))
    }

    fn trash(&mut self, items: &[(gio::File, Option<gio::File>)]) -> Res<()> {
        let mut stuck = Vec::new();
        let mut reason = String::new();
        for (f, _) in items {
            loop {
                self.check()?;
                match f.trash(Some(&self.cancel)) {
                    Ok(()) => self.done.push((f.clone(), f.clone())),
                    Err(e) if e.matches(gio::IOErrorEnum::NotSupported) => {
                        reason = e.message().into();
                        stuck.push(f.clone());
                    }
                    Err(e) => {
                        if self.problem("Trashing", f, &e)? {
                            continue;
                        }
                    }
                }
                break;
            }
        }
        if !stuck.is_empty() && self.prompt.delete_instead(stuck.len(), reason) {
            for f in stuck {
                // Not recorded: it can't be undone.
                self.delete(&f)?;
            }
        }
        Ok(())
    }

    fn find_in_trash(&self, items: &[(gio::File, Option<gio::File>)]) -> Vec<(gio::File, gio::File)> {
        let trash = gio::File::for_uri("trash:///");
        let mut latest: HashMap<String, (i64, gio::File)> = HashMap::new();
        if let Ok(list) = trash.enumerate_children("standard::name,trash::*", NOFOLLOW, Some(&self.cancel)) {
            for info in list.flatten() {
                if let Some(path) = info.attribute_byte_string("trash::orig-path") {
                    let when = info.deletion_date().map_or(0, |d| d.to_unix());
                    let entry = (when, trash.child(info.name()));
                    let slot = latest.entry(gio::File::for_path(path.as_str()).uri().into()).or_insert_with(|| entry.clone());
                    if when > slot.0 {
                        *slot = entry;
                    }
                }
            }
        }
        items.iter().filter_map(|(orig, _)| Some((latest.remove(orig.uri().as_str())?.1, orig.clone()))).collect()
    }

    fn restore(&mut self, trashed: &gio::File, orig: &gio::File) -> Res<()> {
        if let Some(dir) = orig.parent().filter(|d| !exists(d))
            && !self.attempt("Restoring", orig, |c| dir.make_directory_with_parents(Some(c)))?
        {
            return Ok(());
        }
        self.transfer(trashed, orig, true, true).map(drop)
    }

    fn rename_all(&mut self, items: &[(gio::File, Option<gio::File>)]) -> Res<()> {
        let sources: HashSet<String> = items.iter().map(|i| i.0.uri().into()).collect();
        let tangled = items.iter().any(|(_, d)| d.as_ref().is_some_and(|d| sources.contains(d.uri().as_str())));
        let mut steps = Vec::new();
        for (n, (src, dst)) in items.iter().enumerate() {
            let Some(dst) = dst.as_ref().filter(|d| !d.equal(src)) else { continue };
            let mut from = src.clone();
            // a→b, b→a: step aside through a temporary name first.
            if tangled && let Some(dir) = src.parent() {
                let temp = dir.child(format!(".penguin-rename-{}-{n}", std::process::id()));
                if !self.attempt("Renaming", src, |c| rename(src, &temp, c))? {
                    continue;
                }
                from = temp;
            }
            steps.push((src, from, dst));
        }
        let mut stopped = false;
        for (src, from, dst) in steps {
            let ok = !stopped
                && self.attempt("Renaming", src, |c| rename(&from, dst, c)).unwrap_or_else(|_| {
                    stopped = true;
                    false
                });
            if ok {
                self.done.push((src.clone(), dst.clone()));
            } else if !from.equal(src) {
                let _ = rename(&from, src, &gio::Cancellable::new());
            }
        }
        if stopped { Err(Cancelled) } else { Ok(()) }
    }
}

fn rename(from: &gio::File, to: &gio::File, c: &gio::Cancellable) -> Result<(), glib::Error> {
    let flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE;
    from.move_(to, flags, Some(c), None)
}

pub fn duration(secs: f64) -> String {
    let s = secs.ceil() as u64;
    let plural = |n: u64, unit: &str| if n == 1 { format!("1 {unit}") } else { format!("{n} {unit}s") };
    match s {
        0..60 => plural(s, "second"),
        60..3600 => plural(s / 60, "minute"),
        _ => plural(s / 3600, "hour"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    struct Script(Conflict);
    impl Prompt for Script {
        fn conflict(&self, _: gio::File, _: gio::File, _: bool) -> (Conflict, bool) {
            (self.0.clone(), true)
        }
        fn problem(&self, _: String, _: String) -> Problem {
            Problem::Skip
        }
        fn delete_instead(&self, _: usize, _: String) -> bool {
            false
        }
    }

    fn go(op: Op, answer: Conflict) -> Vec<(gio::File, gio::File)> {
        let mut w = Worker::new(0, gio::Cancellable::new(), Box::new(Script(answer)));
        let _ = w.run(&op);
        w.done
    }

    fn sandbox(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("penguin-test-{}-{name}", std::process::id()));
        fs::create_dir_all(d.join("src/sub")).unwrap();
        fs::create_dir_all(d.join("dst")).unwrap();
        fs::write(d.join("src/a"), "a").unwrap();
        fs::write(d.join("src/sub/b"), "b").unwrap();
        std::os::unix::fs::symlink("a", d.join("src/link")).unwrap();
        d
    }
    fn f(p: impl AsRef<Path>) -> gio::File {
        gio::File::for_path(p)
    }
    fn read(p: impl AsRef<Path>) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn copy_tree_and_duplicate() {
        let d = sandbox("copy");
        let done = go(Op::into_dir(Kind::Copy, &[f(d.join("src"))], &f(d.join("dst"))), Conflict::Skip);
        assert_eq!(done.len(), 1);
        assert_eq!(read(d.join("dst/src/sub/b")), "b");
        assert!(d.join("dst/src/link").is_symlink());
        // Pasting where it already is makes a copy, twice over.
        for _ in 0..2 {
            go(Op::into_dir(Kind::Copy, &[f(d.join("src/a"))], &f(d.join("src"))), Conflict::Cancel);
        }
        assert!(d.join("src/a (Copy)").exists() && d.join("src/a (Copy 2)").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn move_merges_and_keeps_skipped() {
        let d = sandbox("merge");
        fs::create_dir_all(d.join("dst/src/sub")).unwrap();
        fs::write(d.join("dst/src/a"), "old").unwrap();
        fs::write(d.join("dst/src/keep"), "keep").unwrap();
        let mut w = Worker::new(0, gio::Cancellable::new(), Box::new(Script(Conflict::Skip)));
        w.dir_conflicts = Some(Conflict::Replace);
        let _ = w.run(&Op::into_dir(Kind::Move, &[f(d.join("src"))], &f(d.join("dst"))));
        assert_eq!(read(d.join("dst/src/a")), "old", "skipped file was overwritten");
        assert_eq!(read(d.join("src/a")), "a", "skipped source was removed");
        assert_eq!(read(d.join("dst/src/keep")), "keep");
        assert_eq!(read(d.join("dst/src/sub/b")), "b");
        assert!(!d.join("src/sub").exists());
        assert!(w.done.is_empty(), "a merge can't be undone safely");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn refuses_to_nest_or_self_overwrite() {
        let d = sandbox("nest");
        for kind in [Kind::Copy, Kind::Move] {
            let done = go(Op::into_dir(kind, &[f(d.join("src"))], &f(d.join("src/sub"))), Conflict::Replace);
            assert!(done.is_empty());
        }
        // Same file through a symlinked folder: moving must not destroy it.
        std::os::unix::fs::symlink(d.join("src"), d.join("alias")).unwrap();
        go(Op::into_dir(Kind::Move, &[f(d.join("src/a"))], &f(d.join("alias"))), Conflict::Replace);
        assert_eq!(read(d.join("src/a")), "a");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn replace_and_rename() {
        let d = sandbox("replace");
        fs::write(d.join("dst/a"), "old").unwrap();
        let op = Op::into_dir(Kind::Copy, &[f(d.join("src/a"))], &f(d.join("dst")));
        assert_eq!(go(op.clone(), Conflict::Rename("a2".into())).len(), 1);
        assert_eq!((read(d.join("dst/a")), read(d.join("dst/a2"))), ("old".into(), "a".into()));
        assert!(go(op, Conflict::Replace).is_empty(), "overwriting isn't undoable");
        assert_eq!(read(d.join("dst/a")), "a");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn swap_rename_and_undo() {
        let d = sandbox("swap");
        fs::write(d.join("dst/x"), "x").unwrap();
        fs::write(d.join("dst/y"), "y").unwrap();
        let (x, y) = (f(d.join("dst/x")), f(d.join("dst/y")));
        let done = go(Op::pairs(Kind::Rename, [(x.clone(), y.clone()), (y, x)]), Conflict::Cancel);
        assert_eq!((read(d.join("dst/x")), read(d.join("dst/y"))), ("y".into(), "x".into()));
        go(invert(Kind::Rename, &done).unwrap().undo, Conflict::Cancel);
        assert_eq!((read(d.join("dst/x")), read(d.join("dst/y"))), ("x".into(), "y".into()));
        assert_eq!(fs::read_dir(d.join("dst")).unwrap().count(), 2);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn delete_does_not_follow_links() {
        let d = sandbox("delete");
        std::os::unix::fs::symlink(d.join("src"), d.join("dst/out")).unwrap();
        assert_eq!(go(Op::on(Kind::Delete, [f(d.join("dst"))]), Conflict::Cancel).len(), 1);
        assert!(!d.join("dst").exists());
        assert_eq!(read(d.join("src/sub/b")), "b");
        fs::remove_dir_all(d).unwrap();
    }
}
