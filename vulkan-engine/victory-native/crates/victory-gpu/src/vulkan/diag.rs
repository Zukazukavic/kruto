//! What the direct host did with the title's work: tells "the queue stopped" apart from "work
//! was left out and the queue went on".
//!
//! - The first fatal reason (the one that poisoned the queue) is kept apart from the first
//!   counted refusal (work left out, or a call refused, with the queue going on). Each keeps
//!   where it happened ([`Site`]): the frame (presents completed before it), the console frame
//!   token, the logical queue, the command and the pipeline's shaders.
//! - Every refusal reason keeps one example, its first, and a count; at most [`MAX_REASONS`]
//!   reasons, the rest are only counted together.
//! - Draws and dispatches are counted when a queue is asked to execute them (attempted) and
//!   when they are encoded on the Vulkan queue (retained). A present that completes is counted,
//!   and the attempted and retained figures of the frame it ends.
//!
//! A summary line goes to stderr at the first present, every `VICTORY_VK_DIAG_EVERY` presents
//! (default 300, 0 for never) and at exit. `VICTORY_VK_DIAG_FILE=<path>` also writes the summary
//! as `key=value` lines to that file, replaced whole each time: at device start, at each new
//! reason, at the first fatal reason, with each summary line and at exit.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// Distinct reasons kept with an example; later new reasons are only counted together.
pub const MAX_REASONS: usize = 256;

/// What the work was, where a refusal happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Draw,
    Dispatch,
    IndirectDraw,
    IndirectDispatch,
    MeshDispatch,
    Copy,
    Clear,
    Resolve,
    Discard,
    Barrier,
    ValueWrite,
    MemoryWait,
    /// A list method that records state, not work.
    ListState,
    /// ExecuteCommandLists or ExecuteX, before a command is looked at.
    Execute,
    Present,
    Signal,
    Wait,
    /// Pipeline creation, translation or compilation.
    Pipeline,
    Device,
}
impl Command {
    pub fn name(self) -> &'static str {
        match self {
            Self::Draw => "draw",
            Self::Dispatch => "dispatch",
            Self::IndirectDraw => "indirect-draw",
            Self::IndirectDispatch => "indirect-dispatch",
            Self::MeshDispatch => "mesh-dispatch",
            Self::Copy => "copy",
            Self::Clear => "clear",
            Self::Resolve => "resolve",
            Self::Discard => "discard",
            Self::Barrier => "barrier",
            Self::ValueWrite => "value-write",
            Self::MemoryWait => "memory-wait",
            Self::ListState => "list-state",
            Self::Execute => "execute",
            Self::Present => "present",
            Self::Signal => "signal",
            Self::Wait => "wait",
            Self::Pipeline => "pipeline",
            Self::Device => "device",
        }
    }
}

/// Where a refusal happened. Unknown parts print as `-`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Site {
    /// Presents completed before it: the index of the frame being built.
    pub frame: u64,
    /// The console frame token of the submission (ExecuteX), 0 for none.
    pub token: u64,
    pub queue: Option<u64>,
    pub command: Option<Command>,
    /// The pipeline's shaders, `<stage>:<hash>` joined by `+` (the hashes VICTORY_LEAVE_OUT
    /// takes).
    pub pipeline: Option<Arc<str>>,
}
impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame={} token={} queue=", self.frame, self.token)?;
        match self.queue {
            Some(q) => write!(f, "{q}")?,
            None => f.write_str("-")?,
        }
        write!(
            f,
            " command={} pipeline={}",
            self.command.map_or("-", Command::name),
            self.pipeline.as_deref().unwrap_or("-")
        )
    }
}

/// The first occurrence of a reason, and how often it came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Example {
    pub reason: String,
    /// This reason stopped the queue.
    pub fatal: bool,
    pub count: u64,
    pub site: Site,
}

/// First fatal and first counted reasons, and one example per reason.
#[derive(Default, Debug, Clone)]
pub struct Book {
    pub fatal: Option<Example>,
    pub first_counted: Option<Example>,
    pub reasons: BTreeMap<String, Example>,
    /// Occurrences of reasons past [`MAX_REASONS`].
    pub other: u64,
}
/// What [`Book::record`] found new.
#[derive(Debug, PartialEq, Eq)]
pub struct Noted {
    pub new_reason: bool,
    pub first_fatal: bool,
    pub first_counted: bool,
}
impl Book {
    /// One occurrence of `reason`. Only the first fatal reason is kept as fatal: a queue stops
    /// once.
    pub fn record(&mut self, reason: &str, fatal: bool, site: &Site) -> Noted {
        let example = || Example {
            reason: reason.to_owned(),
            fatal,
            count: 1,
            site: site.clone(),
        };
        let first_fatal = fatal && self.fatal.is_none();
        if first_fatal {
            self.fatal = Some(example());
        }
        let first_counted = !fatal && self.first_counted.is_none();
        if first_counted {
            self.first_counted = Some(example());
        }
        let kept = self.reasons.len();
        let new_reason = match self.reasons.get_mut(reason) {
            Some(e) => {
                e.count += 1;
                e.fatal |= first_fatal;
                false
            }
            None if kept < MAX_REASONS => {
                // Fatal only when it stopped the queue.
                let e = Example {
                    fatal: first_fatal,
                    ..example()
                };
                self.reasons.insert(reason.to_owned(), e);
                true
            }
            None => {
                self.other += 1;
                false
            }
        };
        Noted {
            new_reason,
            first_fatal,
            first_counted,
        }
    }
}

/// Draw and dispatch figures, and presents.
#[derive(Default)]
pub struct Tally {
    /// Draws attempted, draws retained, dispatches attempted, dispatches retained.
    work: [AtomicU64; 4],
    presents: AtomicU64,
    refused_presents: AtomicU64,
    /// Presents whose frame retained fewer draws or dispatches than were attempted in it.
    lossy: AtomicU64,
    /// `work` at the last present, and the frame it ended.
    marks: Mutex<([u64; 4], [u64; 4])>,
}
/// Draws or dispatches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    Draw,
    Dispatch,
}
impl Tally {
    pub fn attempted(&self, w: Work, n: u64) {
        if n != 0 {
            self.work[2 * w as usize].fetch_add(n, Ordering::Relaxed);
        }
    }
    pub fn retained(&self, w: Work) {
        self.work[2 * w as usize + 1].fetch_add(1, Ordering::Relaxed);
    }
    /// Counts a completed present; returns the presents so far.
    pub fn presented(&self) -> u64 {
        let now = self.work();
        let mut marks = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        let frame = std::array::from_fn(|i| now[i] - marks.0[i]);
        *marks = (now, frame);
        if frame[0] > frame[1] || frame[2] > frame[3] {
            self.lossy.fetch_add(1, Ordering::Relaxed);
        }
        self.presents.fetch_add(1, Ordering::Relaxed) + 1
    }
    pub fn refused_present(&self) {
        self.refused_presents.fetch_add(1, Ordering::Relaxed);
    }
    pub fn work(&self) -> [u64; 4] {
        std::array::from_fn(|i| self.work[i].load(Ordering::Relaxed))
    }
    pub fn presents(&self) -> u64 {
        self.presents.load(Ordering::Relaxed)
    }
}

/// A copy of everything, for the log line, the file and tests.
#[derive(Clone, Debug)]
pub struct Summary {
    /// [`victory_vulkan::Capabilities::identity`] of the selected device.
    pub device: Option<String>,
    pub healthy: bool,
    pub presents: u64,
    pub refused_presents: u64,
    pub draws_attempted: u64,
    pub draws_retained: u64,
    pub dispatches_attempted: u64,
    pub dispatches_retained: u64,
    /// Attempted and retained draws, attempted and retained dispatches, of the frame the last
    /// present ended (work counted since the present before it).
    pub last_frame: [u64; 4],
    pub lossy_frames: u64,
    pub book: Book,
}
fn quoted(e: &Option<Example>) -> String {
    e.as_ref()
        .map_or_else(|| "-".into(), |e| format!("{:?}", e.reason))
}
impl Summary {
    /// `presents=.. refused-presents=.. draws=<retained>/<attempted> dispatches=<retained>/
    /// <attempted> last-frame-draws=../.. last-frame-dispatches=../.. lossy-frames=..
    /// queue=healthy|stopped fatal="<reason>"|- first-counted="<reason>"|- reasons=..`
    pub fn line(&self) -> String {
        let f = self.last_frame;
        format!(
            "presents={} refused-presents={} draws={}/{} dispatches={}/{} last-frame-draws={}/{} last-frame-dispatches={}/{} lossy-frames={} queue={} fatal={} first-counted={} reasons={}",
            self.presents,
            self.refused_presents,
            self.draws_retained,
            self.draws_attempted,
            self.dispatches_retained,
            self.dispatches_attempted,
            f[1],
            f[0],
            f[3],
            f[2],
            self.lossy_frames,
            if self.healthy { "healthy" } else { "stopped" },
            quoted(&self.book.fatal),
            quoted(&self.book.first_counted),
            self.book.reasons.len(),
        )
    }
    /// The file's contents: one `key=value` a line, the value up to the end of the line.
    pub fn key_values(&self) -> String {
        let mut out = String::new();
        let o = &mut out;
        kv(o, "format", &"victory-vk-diag 1");
        kv(o, "device", &self.device.as_deref().unwrap_or("-"));
        kv(
            o,
            "queue",
            &if self.healthy { "healthy" } else { "stopped" },
        );
        kv(o, "presents", &self.presents);
        kv(o, "refused_presents", &self.refused_presents);
        kv(o, "draws_attempted", &self.draws_attempted);
        kv(o, "draws_retained", &self.draws_retained);
        kv(o, "dispatches_attempted", &self.dispatches_attempted);
        kv(o, "dispatches_retained", &self.dispatches_retained);
        kv(o, "last_frame_draws_attempted", &self.last_frame[0]);
        kv(o, "last_frame_draws_retained", &self.last_frame[1]);
        kv(o, "last_frame_dispatches_attempted", &self.last_frame[2]);
        kv(o, "last_frame_dispatches_retained", &self.last_frame[3]);
        kv(o, "lossy_frames", &self.lossy_frames);
        match &self.book.fatal {
            Some(e) => example(o, "fatal", e),
            None => kv(o, "fatal", &"-"),
        }
        match &self.book.first_counted {
            Some(e) => example(o, "first_counted", e),
            None => kv(o, "first_counted", &"-"),
        }
        kv(o, "reasons", &self.book.reasons.len());
        kv(o, "reasons_other", &self.book.other);
        for (i, e) in self.book.reasons.values().enumerate() {
            example(o, &format!("reason.{i}"), e);
        }
        out
    }
}
fn kv(out: &mut String, k: &str, v: &dyn fmt::Display) {
    use std::fmt::Write;
    let _ = writeln!(out, "{k}={v}");
}
fn example(o: &mut String, prefix: &str, e: &Example) {
    kv(o, &format!("{prefix}.reason"), &e.reason);
    kv(o, &format!("{prefix}.count"), &e.count);
    kv(o, &format!("{prefix}.fatal"), &u8::from(e.fatal));
    kv(o, &format!("{prefix}.frame"), &e.site.frame);
    kv(o, &format!("{prefix}.token"), &e.site.token);
    let queue = e.site.queue.map_or_else(|| "-".into(), |q| q.to_string());
    kv(o, &format!("{prefix}.queue"), &queue);
    kv(
        o,
        &format!("{prefix}.command"),
        &e.site.command.map_or("-", Command::name),
    );
    kv(
        o,
        &format!("{prefix}.pipeline"),
        &e.site.pipeline.as_deref().unwrap_or("-"),
    );
}

thread_local! {
    static CURRENT: RefCell<Site> = RefCell::new(Site::default());
}
/// Where the last command that failed with an error failed, and the error's text: for a poison
/// raised after the error has left that command (the worker's loop, or ExecuteCommandLists on the
/// title's thread), whose reason ends with that text.
static LAST_FAILED: Mutex<Option<(Site, String)>> = Mutex::new(None);
static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(Default::default);
static TALLY: LazyLock<Tally> = LazyLock::new(Default::default);
static DEVICE: OnceLock<String> = OnceLock::new();
static WRITING: Mutex<()> = Mutex::new(());

/// Restores the site it replaced when dropped.
pub struct Scope(Option<Site>);
impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            CURRENT.with(|c| *c.borrow_mut() = previous);
        }
    }
}
/// Changes this thread's site until the returned guard drops.
pub fn scope(change: impl FnOnce(&mut Site)) -> Scope {
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let previous = c.clone();
        change(&mut c);
        Scope(Some(previous))
    })
}
/// This thread's site now, with the frame filled in.
pub fn here() -> Site {
    let mut s = CURRENT.with(|c| c.borrow().clone());
    s.frame = TALLY.presents();
    s
}
/// The command in this thread's site failed with `error`, which goes up: a poison raised from it
/// later reports this site.
pub fn failed_here(error: &dyn fmt::Display) {
    *LAST_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some((here(), error.to_string()));
}
/// The site of a fatal `reason`: the last command that failed, when the reason is its error,
/// otherwise this thread's.
fn fatal_site(reason: &str) -> Site {
    let failed = LAST_FAILED.lock().unwrap_or_else(|e| e.into_inner()).take();
    pick(failed, reason, here)
}
fn pick(failed: Option<(Site, String)>, reason: &str, here: impl FnOnce() -> Site) -> Site {
    match failed {
        Some((site, error)) if reason.ends_with(&error) => site,
        _ => here(),
    }
}

pub(crate) fn attempted(w: Work, n: u64) {
    TALLY.attempted(w, n);
}
pub(crate) fn retained(w: Work) {
    TALLY.retained(w);
}
pub(crate) fn refused_present() {
    TALLY.refused_present();
}
/// A present completed. Prints the summary at the first and every `VICTORY_VK_DIAG_EVERY`.
pub(crate) fn presented() {
    let n = TALLY.presented();
    let every = every();
    if n == 1 || (every != 0 && n.is_multiple_of(every)) {
        report();
    }
}
fn every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("VICTORY_VK_DIAG_EVERY")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(300)
    })
}
fn file() -> Option<&'static std::path::Path> {
    static FILE: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| {
        std::env::var_os("VICTORY_VK_DIAG_FILE")
            .filter(|v| !v.is_empty())
            .map(Into::into)
    })
    .as_deref()
}

/// The selected device, once: logged, and named in the summaries.
pub(crate) fn device_started(identity: String) {
    eprintln!("VIctory direct Vulkan: device {identity}");
    if DEVICE.set(identity).is_ok() {
        victory_vulkan::exit::at_exit(at_exit);
        write();
    }
}
extern "C" fn at_exit() {
    // The exit can come while another thread holds the book: give up rather than hang the exit.
    for _ in 0..50 {
        if let Ok(book) = BOOK.try_lock() {
            let s = summary_with(book.clone());
            drop(book);
            eprintln!("VIctory direct Vulkan: diag at exit {}", s.line());
            if let Ok(_w) = WRITING.try_lock() {
                write_summary(&s);
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// One occurrence of a refusal; `fatal` for the reason that stops the queue. Returns where.
pub(crate) fn refusal(reason: &str, fatal: bool) -> Site {
    let site = if fatal { fatal_site(reason) } else { here() };
    let noted = BOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(reason, fatal, &site);
    if noted.first_fatal {
        eprintln!("VIctory direct Vulkan: queue stopped, first fatal reason {reason} at {site}");
    }
    if noted.first_counted {
        eprintln!(
            "VIctory direct Vulkan: first counted refusal {reason} at {site} (work left out or a call refused; the queue goes on)"
        );
    }
    if noted.new_reason || noted.first_fatal {
        write();
    }
    site
}

fn summary_with(book: Book) -> Summary {
    let [da, dr, ca, cr] = TALLY.work();
    let marks = TALLY.marks.lock().unwrap_or_else(|e| e.into_inner()).1;
    Summary {
        device: DEVICE.get().cloned(),
        healthy: super::healthy(),
        presents: TALLY.presents(),
        refused_presents: TALLY.refused_presents.load(Ordering::Relaxed),
        draws_attempted: da,
        draws_retained: dr,
        dispatches_attempted: ca,
        dispatches_retained: cr,
        last_frame: marks,
        lossy_frames: TALLY.lossy.load(Ordering::Relaxed),
        book,
    }
}
/// Everything counted so far.
pub fn summary() -> Summary {
    summary_with(BOOK.lock().unwrap_or_else(|e| e.into_inner()).clone())
}
/// Prints the summary line and rewrites the file.
pub fn report() {
    let s = summary();
    eprintln!("VIctory direct Vulkan: diag {}", s.line());
    let _w = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    write_summary(&s);
}
fn write() {
    if file().is_some() {
        let s = summary();
        let _w = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        write_summary(&s);
    }
}
/// Replaces the file whole, through a temporary file beside it.
fn write_summary(s: &Summary) {
    let Some(path) = file() else { return };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let result = std::fs::write(&tmp, s.key_values()).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = result {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            eprintln!(
                "VIctory direct Vulkan: VICTORY_VK_DIAG_FILE {} not written: {e}",
                path.display()
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(frame: u64, command: Command) -> Site {
        Site {
            frame,
            token: 7,
            queue: Some(2),
            command: Some(command),
            pipeline: Some("vertex:00+pixel:11".into()),
        }
    }

    #[test]
    fn the_first_fatal_and_the_first_counted_are_kept_apart() {
        let mut b = Book::default();
        let n = b.record(
            "execute/missing-descriptor-table",
            false,
            &site(3, Command::Draw),
        );
        assert_eq!(
            n,
            Noted {
                new_reason: true,
                first_fatal: false,
                first_counted: true
            }
        );
        let n = b.record(
            "execute/missing-descriptor-table",
            false,
            &site(4, Command::Draw),
        );
        assert!(!n.new_reason && !n.first_counted);
        let n = b.record("list/viewport-count", true, &site(5, Command::ListState));
        assert!(n.new_reason && n.first_fatal && !n.first_counted);
        // A later fatal reason is not the first.
        let n = b.record("queue/other", true, &site(6, Command::Copy));
        assert!(!n.first_fatal);
        let fatal = b.fatal.as_ref().unwrap();
        assert_eq!(fatal.reason, "list/viewport-count");
        assert_eq!(fatal.site, site(5, Command::ListState));
        let counted = b.first_counted.as_ref().unwrap();
        assert_eq!(counted.reason, "execute/missing-descriptor-table");
        assert_eq!(counted.site.frame, 3, "the first example is kept");
        assert_eq!(b.reasons["execute/missing-descriptor-table"].count, 2);
        assert!(b.reasons["list/viewport-count"].fatal);
        assert!(!b.reasons["queue/other"].fatal);
    }

    #[test]
    fn a_fatal_reason_takes_the_site_of_the_failure_it_reports() {
        let failed = || Some((site(2, Command::Copy), "copy exceeds resource".to_owned()));
        let current = || site(2, Command::Execute);
        assert_eq!(
            pick(failed(), "execute/copy exceeds resource", current).command,
            Some(Command::Copy)
        );
        // Another reason (a stale failure, or one raised where it is reported) keeps its own.
        assert_eq!(
            pick(failed(), "list/viewport-count", current).command,
            Some(Command::Execute)
        );
        assert_eq!(
            pick(None, "execute/copy exceeds resource", current).command,
            Some(Command::Execute)
        );
    }

    #[test]
    fn reasons_past_the_bound_are_only_counted() {
        let mut b = Book::default();
        for i in 0..MAX_REASONS + 10 {
            b.record(&format!("r{i}"), false, &Site::default());
        }
        b.record("r0", false, &Site::default());
        assert_eq!(b.reasons.len(), MAX_REASONS);
        assert_eq!(b.other, 10);
        assert_eq!(b.reasons["r0"].count, 2);
    }

    #[test]
    fn a_present_ends_a_frame_and_marks_it_lossy_when_work_was_left_out() {
        let t = Tally::default();
        t.attempted(Work::Draw, 3);
        t.attempted(Work::Dispatch, 1);
        for _ in 0..3 {
            t.retained(Work::Draw);
        }
        t.retained(Work::Dispatch);
        assert_eq!(t.presented(), 1);
        assert_eq!(t.marks.lock().unwrap().1, [3, 3, 1, 1]);
        assert_eq!(t.lossy.load(Ordering::Relaxed), 0);
        t.attempted(Work::Draw, 2);
        t.retained(Work::Draw);
        assert_eq!(t.presented(), 2);
        assert_eq!(t.marks.lock().unwrap().1, [2, 1, 0, 0]);
        assert_eq!(t.lossy.load(Ordering::Relaxed), 1);
        t.refused_present();
        assert_eq!(t.work(), [5, 4, 1, 1]);
        assert_eq!(t.refused_presents.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn scopes_nest_and_restore() {
        assert_eq!(CURRENT.with(|c| c.borrow().clone()), Site::default());
        {
            let _q = scope(|s| {
                s.queue = Some(4);
                s.token = 9;
            });
            {
                let _c = scope(|s| s.command = Some(Command::Dispatch));
                let h = here();
                assert_eq!(
                    (h.queue, h.token, h.command),
                    (Some(4), 9, Some(Command::Dispatch))
                );
            }
            assert_eq!(here().command, None);
            assert_eq!(here().queue, Some(4));
        }
        assert_eq!(CURRENT.with(|c| c.borrow().clone()), Site::default());
    }

    #[test]
    fn the_summary_reads_back_as_key_values() {
        let mut book = Book::default();
        book.record(
            "execute/copy exceeds resource",
            true,
            &site(1, Command::Copy),
        );
        book.record(
            "execute/invalid memory range",
            false,
            &site(0, Command::Draw),
        );
        let s = Summary {
            device: Some("name=\"x\" vendor=0x10005".into()),
            healthy: false,
            presents: 1,
            refused_presents: 1,
            draws_attempted: 3,
            draws_retained: 1,
            dispatches_attempted: 0,
            dispatches_retained: 0,
            last_frame: [2, 1, 0, 0],
            lossy_frames: 1,
            book,
        };
        let text = s.key_values();
        let kv: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
        assert_eq!(kv["format"], "victory-vk-diag 1");
        assert_eq!(kv["device"], "name=\"x\" vendor=0x10005");
        assert_eq!(kv["queue"], "stopped");
        assert_eq!(kv["draws_attempted"], "3");
        assert_eq!(kv["draws_retained"], "1");
        assert_eq!(kv["fatal.reason"], "execute/copy exceeds resource");
        assert_eq!(kv["fatal.command"], "copy");
        assert_eq!(kv["fatal.queue"], "2");
        assert_eq!(kv["fatal.token"], "7");
        assert_eq!(kv["fatal.frame"], "1");
        assert_eq!(kv["fatal.pipeline"], "vertex:00+pixel:11");
        assert_eq!(kv["first_counted.reason"], "execute/invalid memory range");
        assert_eq!(kv["first_counted.command"], "draw");
        assert_eq!(kv["reasons"], "2");
        assert_eq!(
            s.line(),
            "presents=1 refused-presents=1 draws=1/3 dispatches=0/0 last-frame-draws=1/2 last-frame-dispatches=0/0 lossy-frames=1 queue=stopped fatal=\"execute/copy exceeds resource\" first-counted=\"execute/invalid memory range\" reasons=2"
        );
    }
}
