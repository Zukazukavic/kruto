//! `nativ64-run --prepare`: the shaders and host pipelines of the pipeline book made ready
//! without the title, so that the first run after a rebuild does not translate every shader
//! again and waits less for pipelines. The Linux counterpart of the fork's "Prepare
//! everything" (`victory shaders` and `victory warm --used --again`, apps/victory, Windows
//! only); the renderer's part is `victory_gpu::prepare`.
//!
//! ```text
//! nativ64-run --prepare [--pipelines used|all|none] [--jobs N]
//! ```
//!
//! It is the play binary itself, with the environment a run gets (the launcher's, or
//! `nativ64-launcher --print-env`): the shader cache's key is computed by the same code from
//! the same switches and the same card, and the driver's cache and vkd3d-proton's
//! (`victory-cache/vkd3d/vkd3d-proton.nativ64-run.cache`) are kept by program. No title is
//! loaded; nothing but the caches under `victory-cache/` is written.
//!
//! Steps, each in child processes of the same binary (`--prepare-child`), so that a driver
//! compiler that crashes or hangs costs one item:
//! 1. **shaders**: every container of `pipelines/known-shaders.bin` whose translation the
//!    shader cache does not hold under this binary's key is translated into it
//!    (`victory_gpu::prepare::{in_cache, translate}`), on `--jobs` threads.
//! 2. **pipelines** (`--pipelines`, default `used`): the host pipelines of the book's
//!    pipelines that earlier runs drew with (`early-pipelines.txt` and `slow-pipelines.txt`;
//!    `all`: every one of the book) are made and let go (`known::make_while`), so that the
//!    driver's cache and vkd3d-proton's hold them. One child at a time (vkd3d-proton's cache
//!    takes one writer), `--jobs` threads in it, at most [`PIPELINES_A_CHILD`] a child. What
//!    was made is written to `pipelines/prepared-pipelines.txt` with the fingerprint of the
//!    translator, driver and sampler order (`known::fingerprint`) and the program's path;
//!    what failed to `pipelines/prepare-failed.txt`; a later prepare with the same fingerprint
//!    skips both.
//!
//! A stop (SIGTERM, SIGINT, SIGHUP) lets the children finish the item in hand and ends with
//! [`STOPPED`]; a play run that starts meanwhile stops it the same way. It refuses to start
//! while a play run is up (a `nativ64-run` with `--timeout`) or while another prepare holds
//! `victory-cache/prepare.lock` (an exclusive `flock`, the pid inside: the launcher asks it
//! too). At the end of a prepare that did all it was asked, `victory-cache/prepare-stamp.txt`
//! names the binary (path, size, modification time), the key and the counts.
//!
//! Output, on standard output, every line beginning `prepare: `:
//!
//! ```text
//! prepare: begin shaders=<n> pipelines=<used|all|none> jobs=<n>
//! prepare: host <adapter> key=<16 hex>
//! prepare: step shaders total=<n>
//! prepare: shaders <done>/<total> translated=<n> there=<n> failed=<n>
//! prepare: failed shader <16 hex> <why>
//! prepare: step pipelines total=<n> there=<n> failed-before=<n> todo=<n> fingerprint=<16 hex>
//! prepare: pipelines <done>/<todo> made=<n> failed=<n>
//! prepare: failed pipeline <32 hex> <why>
//! prepare: note <text>
//! prepare: stopping <why>
//! prepare: end <done|stopped|failed> seconds=<n> shaders_translated=<n> shaders_there=<n> shaders_failed=<n> pipelines_made=<n> pipelines_there=<n> pipelines_failed=<n>[ why=<text>]
//! prepare: refused <why>
//! ```
//!
//! Progress lines come at most four a second, and once at the end of each step. Exit codes:
//! [`DONE`] (everything asked was done or already there; single shaders or pipelines that
//! fail are counted and named, not fatal), [`FAILED`], [`STOPPED`], [`REFUSED`], [`USAGE`].

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

/// Everything asked was done or was there.
pub const DONE: u8 = 0;
/// A step could not be done (no card, no cache folder, children that keep ending).
pub const FAILED: u8 = 3;
/// Stopped by a signal or by a play run that started.
pub const STOPPED: u8 = 4;
/// Not started: a play run or another prepare is up.
pub const REFUSED: u8 = 5;
/// A wrong option, or not the renderer's environment.
pub const USAGE: u8 = 64;

/// Pipelines one child makes before another takes its place: the driver's compiler memory
/// goes with it.
pub const PIPELINES_A_CHILD: usize = 400;
/// A child silent for longer is taken for one the compiler hangs in.
const SILENT: Duration = Duration::from_secs(180);
/// A stopped child that has not ended by then is killed.
const STOP_GRACE: Duration = Duration::from_secs(30);
/// Progress lines at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Children in a row that end before doing anything: the step fails.
const DEATHS_IN_A_ROW: usize = 3;

const USAGE_TEXT: &str = "usage: nativ64-run --prepare [--pipelines used|all|none] [--jobs N]";

/// `Some(exit code)` when the arguments after the program's name ask for a prepare (or are a
/// prepare's child); `None` otherwise. Called first thing in `main`, after [`crate::preinit`].
pub fn from_args(args: &[String]) -> Option<u8> {
    if matches!(
        args.first().map(String::as_str),
        Some("--prepare" | "--prepare-child")
    ) && crate::host_choice() != Ok("d3d12")
    {
        // In the protocol the launcher reads (`prepare: refused`), as for a run's environment
        // that is not the renderer's: nothing is started.
        println!(
            "prepare: refused NATIV64_VICTORY_HOST={}: offline Prepare is the reference host's; the direct Vulkan host compiles on its pipeline worker",
            std::env::var("NATIV64_VICTORY_HOST").unwrap_or_default()
        );
        return Some(USAGE);
    }
    match args.first().map(String::as_str) {
        Some("--prepare") => Some(run(&args[1..])),
        Some("--prepare-child") => Some(child::run(&args[1..])),
        _ => None,
    }
}

/// Which host pipelines the second step makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipelines {
    Used,
    All,
    None,
}

impl Pipelines {
    fn name(self) -> &'static str {
        match self {
            Pipelines::Used => "used",
            Pipelines::All => "all",
            Pipelines::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub pipelines: Pipelines,
    pub jobs: usize,
}

/// Half the processors, at least one.
pub fn default_jobs() -> usize {
    (std::thread::available_parallelism().map_or(2, |n| n.get()) / 2).max(1)
}

pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options { pipelines: Pipelines::Used, jobs: default_jobs() };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned()).ok_or(format!("{name} needs a value"));
        match name {
            "--pipelines" => {
                o.pipelines = match value()?.as_str() {
                    "used" => Pipelines::Used,
                    "all" => Pipelines::All,
                    "none" => Pipelines::None,
                    v => return Err(format!("--pipelines {v}: one of used, all, none")),
                }
            }
            "--jobs" => {
                let v = value()?;
                o.jobs = v.parse().ok().filter(|&n| n > 0).ok_or(format!("--jobs {v}: a number above 0"))?;
            }
            _ => return Err(format!("{a}: not an option of --prepare")),
        }
    }
    Ok(o)
}

/// What a step did so far.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    /// Translated or made now.
    pub new: usize,
    /// Already in the cache (a pipeline made by an earlier prepare of the same fingerprint).
    pub there: usize,
    pub failed: usize,
}

impl Tally {
    pub fn done(&self) -> usize {
        self.new + self.there + self.failed
    }
}

pub fn shaders_line(t: &Tally, total: usize) -> String {
    format!("shaders {}/{total} translated={} there={} failed={}", t.done(), t.new, t.there, t.failed)
}

pub fn pipelines_line(t: &Tally, todo: usize) -> String {
    format!("pipelines {}/{todo} made={} failed={}", t.new + t.failed, t.new, t.failed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Stopped,
    Failed,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Stopped => "stopped",
            Status::Failed => "failed",
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Status::Done => DONE,
            Status::Stopped => STOPPED,
            Status::Failed => FAILED,
        }
    }
}

pub fn end_line(status: Status, seconds: f64, s: &Tally, p: &Tally, why: Option<&str>) -> String {
    let mut line = format!(
        "end {} seconds={seconds:.0} shaders_translated={} shaders_there={} shaders_failed={} \
         pipelines_made={} pipelines_there={} pipelines_failed={}",
        status.name(),
        s.new,
        s.there,
        s.failed,
        p.new,
        p.there,
        p.failed
    );
    if let Some(why) = why {
        line.push_str(" why=");
        line.push_str(&one_line(why));
    }
    line
}

/// Text on one line (a reason from the translator may hold line breaks).
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Prints `prepare: ` lines; progress lines at most [`PROGRESS_EVERY`].
struct Out {
    last: Option<Instant>,
}

impl Out {
    fn line(&mut self, text: &str) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "prepare: {text}");
        let _ = out.flush();
    }

    fn progress(&mut self, text: &str, force: bool) {
        if force || self.last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            self.last = Some(Instant::now());
            self.line(text);
        }
    }
}

// Stopping

/// Why the prepare stops (0: it does not).
static STOP: AtomicU8 = AtomicU8::new(0);
const BY_SIGNAL: u8 = 1;
const BY_PLAY: u8 = 2;

fn stop_asked() -> bool {
    STOP.load(Ordering::Relaxed) != 0
}

fn stop_why() -> &'static str {
    match STOP.load(Ordering::Relaxed) {
        BY_SIGNAL => "asked to stop",
        BY_PLAY => "a play run started",
        _ => "",
    }
}

extern "C" fn on_signal(_: libc::c_int) {
    // An atomic store: safe in a signal handler.
    let _ = STOP.compare_exchange(0, BY_SIGNAL, Ordering::Relaxed, Ordering::Relaxed);
}

fn catch_signals(handler: extern "C" fn(libc::c_int)) {
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: a handler that stores one atomic.
        unsafe { libc::signal(sig, handler as libc::sighandler_t) };
    }
}

// Play runs, the lock, the stamp

/// Whether `cmdline` (NUL-separated, as /proc gives it) is a play run's: a `nativ64-run` with
/// `--timeout`, as `pgrep -f 'release/nativ64-ru[n] --timeout'` finds one.
pub fn is_play_cmdline(cmdline: &[u8]) -> bool {
    let mut words = cmdline.split(|&b| b == 0).filter(|w| !w.is_empty());
    let Some(program) = words.next() else { return false };
    let name = program.rsplit(|&b| b == b'/').next().unwrap_or(program);
    name == b"nativ64-run" && words.any(|w| w == b"--timeout")
}

/// The pid of a play run that is up, if one is.
pub fn play_run() -> Option<u32> {
    let me = std::process::id();
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        if std::fs::read(e.path().join("cmdline")).is_ok_and(|c| is_play_cmdline(&c)) {
            return Some(pid);
        }
    }
    None
}

/// The prepare's files under the cache folder.
pub fn lock_path(cache: &Path) -> PathBuf {
    cache.join("prepare.lock")
}

pub fn stamp_path(cache: &Path) -> PathBuf {
    cache.join("prepare-stamp.txt")
}

/// Holds `prepare.lock` for as long as it lives (an exclusive `flock`; the kernel lets it go
/// when the process ends, however it ends).
struct Lock(#[allow(dead_code)] std::fs::File);

/// Takes the lock, or says who holds it.
fn lock(path: &Path) -> Result<Lock, String> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // SAFETY: a plain call on a file we hold open.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let pid = std::fs::read_to_string(path).unwrap_or_default();
        return Err(format!("another prepare is running (pid {})", pid.trim()));
    }
    let _ = file.set_len(0);
    let _ = (&file).write_all(format!("{}\n", std::process::id()).as_bytes());
    Ok(Lock(file))
}

/// The stamp a prepare that did all it was asked leaves: `key=value` lines.
pub fn stamp_text(binary: &Path, key: &str, pipelines: Pipelines, s: &Tally, p: &Tally, seconds: f64, now: u64) -> String {
    let meta = std::fs::metadata(binary).ok();
    let (size, mtime) = meta.map_or((0, 0), |m| {
        use std::os::unix::fs::MetadataExt;
        (m.len(), m.mtime())
    });
    format!(
        "# nativ64-run --prepare: the last prepare that did all it was asked\n\
         binary={}\nbinary_size={size}\nbinary_mtime={mtime}\nkey={key}\npipelines={}\n\
         shaders_translated={}\nshaders_there={}\nshaders_failed={}\n\
         pipelines_made={}\npipelines_there={}\npipelines_failed={}\nseconds={seconds:.0}\nfinished={now}\n",
        binary.display(),
        pipelines.name(),
        s.new,
        s.there,
        s.failed,
        p.new,
        p.there,
        p.failed
    )
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

// Pipelines made and failed before

/// The keys a list (`<fingerprint> <key>[ <why>]` lines) holds for `fingerprint`.
pub fn listed(text: &str, fingerprint: &str) -> HashSet<String> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split(' ');
            (w.next() == Some(fingerprint)).then(|| w.next().map(str::to_owned)).flatten()
        })
        .collect()
}

/// The keys of the pipelines earlier runs drew with: `early-pipelines.txt` (one key a line)
/// and `slow-pipelines.txt` (`<key> <ms>` lines).
pub fn used_keys(dir: &Path) -> HashSet<String> {
    let mut keys = HashSet::new();
    for file in ["early-pipelines.txt", "slow-pipelines.txt"] {
        let text = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        keys.extend(text.lines().filter_map(|l| l.split_whitespace().next()).map(str::to_owned));
    }
    keys
}

/// What the second step makes: the numbers of `keys` asked for that are not listed as made or
/// failed, those earlier runs drew with first; and how many were made and failed before.
pub fn pipelines_todo(
    keys: &[String],
    which: Pipelines,
    used: &HashSet<String>,
    made: &HashSet<String>,
    failed: &HashSet<String>,
) -> (Vec<usize>, usize, usize, usize) {
    let mut asked: Vec<usize> = (0..keys.len())
        .filter(|&n| match which {
            Pipelines::None => false,
            Pipelines::All => true,
            Pipelines::Used => used.contains(&keys[n]),
        })
        .collect();
    let total = asked.len();
    let there = asked.iter().filter(|&&n| made.contains(&keys[n])).count();
    let before = asked.iter().filter(|&&n| !made.contains(&keys[n]) && failed.contains(&keys[n])).count();
    asked.retain(|&n| !made.contains(&keys[n]) && !failed.contains(&keys[n]));
    asked.sort_by_key(|&n| (!used.contains(&keys[n]), n));
    (asked, total, there, before)
}

// Children

/// What became of an item, as a child says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    New,
    There,
    Failed(String),
}

/// A line of a child: `hello <word>...`, `a <n>` (began), `d <n> new|there`,
/// `d <n> failed <why>`, `end`, `error <why>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildLine {
    Hello(HashMap<String, String>),
    Began(usize),
    Done(usize, Outcome),
    End,
    Error(String),
}

pub fn parse_child_line(line: &str) -> Option<ChildLine> {
    let (head, rest) = line.split_once(' ').unwrap_or((line, ""));
    match head {
        "hello" => Some(ChildLine::Hello(
            rest.split(' ').filter_map(|w| w.split_once('=')).map(|(k, v)| (k.to_owned(), v.replace('\u{1f}', " "))).collect(),
        )),
        "a" => rest.trim().parse().ok().map(ChildLine::Began),
        "d" => {
            let mut w = rest.splitn(3, ' ');
            let n = w.next()?.parse().ok()?;
            let outcome = match w.next()? {
                "new" => Outcome::New,
                "there" => Outcome::There,
                "failed" => Outcome::Failed(w.next().unwrap_or("").to_owned()),
                _ => return None,
            };
            Some(ChildLine::Done(n, outcome))
        }
        "end" => Some(ChildLine::End),
        "error" => Some(ChildLine::Error(rest.to_owned())),
        _ => None,
    }
}

/// A word of a hello line: its blanks as unit separators.
pub fn hello_word(text: &str) -> String {
    one_line(text).replace(' ', "\u{1f}")
}

enum Event {
    Line(String),
    Closed,
}

/// One child of the step `step` over `items` (written to its standard input once its hello
/// came and `plan` gave them); what it said, item by item, through `each`.
struct Ran {
    /// The child said `end`.
    ended: bool,
    /// Items it began and did not finish.
    open: Vec<usize>,
    /// Items it finished.
    finished: usize,
    /// How it ended, when not well.
    why: Option<String>,
    error: Option<String>,
}

fn spawn(step: &str, jobs: usize) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    Command::new(exe)
        .args(["--prepare-child", step, "--jobs", &jobs.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
}

fn feed(stdin: Option<ChildStdin>, items: &[usize]) {
    if let Some(mut stdin) = stdin {
        let text: String = items.iter().map(|n| format!("{n}\n")).collect();
        let _ = stdin.write_all(text.as_bytes());
        // Dropped: closed, the child's end of its list.
    }
}

/// Runs one child: `plan(hello)` gives the items once the child has said hello.
fn one_child(
    step: &str,
    jobs: usize,
    mut plan: impl FnMut(&HashMap<String, String>) -> Vec<usize>,
    mut each: impl FnMut(usize, Outcome),
) -> Ran {
    let mut ran = Ran { ended: false, open: Vec::new(), finished: 0, why: None, error: None };
    let mut child = match spawn(step, jobs) {
        Ok(c) => c,
        Err(e) => {
            ran.why = Some(format!("not started: {e}"));
            return ran;
        }
    };
    let mut stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        ran.why = Some("no output".into());
        return ran;
    };
    let (send, events) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if send.send(Event::Line(line)).is_err() {
                return;
            }
        }
        let _ = send.send(Event::Closed);
    });
    let mut open: HashSet<usize> = HashSet::new();
    let mut heard = Instant::now();
    let mut stopping: Option<Instant> = None;
    let mut killed = None;
    loop {
        if stop_asked() && stopping.is_none() {
            stopping = Some(Instant::now());
            // SAFETY: a signal to our own child.
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            // (Not fed yet: it ends at once with nothing to do.)
            drop(stdin.take());
        }
        if killed.is_none() {
            let silent = heard.elapsed() > SILENT;
            let late = stopping.is_some_and(|t| t.elapsed() > STOP_GRACE);
            if silent || late {
                killed = Some(if silent {
                    format!("silent for {} s", SILENT.as_secs())
                } else {
                    format!("not ended {} s after the stop", STOP_GRACE.as_secs())
                });
                let _ = child.kill();
            }
        }
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Line(line)) => {
                heard = Instant::now();
                match parse_child_line(&line) {
                    Some(ChildLine::Hello(words)) => {
                        let items = plan(&words);
                        feed(stdin.take(), &items);
                    }
                    Some(ChildLine::Began(n)) => {
                        open.insert(n);
                    }
                    Some(ChildLine::Done(n, outcome)) => {
                        open.remove(&n);
                        ran.finished += 1;
                        each(n, outcome);
                    }
                    Some(ChildLine::End) => ran.ended = true,
                    Some(ChildLine::Error(why)) => ran.error = Some(why),
                    None => {}
                }
            }
            Ok(Event::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    let _ = reader.join();
    let status = child.wait();
    if !ran.ended || !status.as_ref().is_ok_and(|s| s.success()) {
        ran.why = Some(killed.unwrap_or_else(|| match status {
            Ok(s) => format!("the child ended: {s}"),
            Err(e) => format!("the child was lost: {e}"),
        }));
    }
    ran.open = open.into_iter().collect();
    ran.open.sort_unstable();
    ran
}

/// How a step ended, when not done.
enum StepEnd {
    Stopped,
    Failed(String),
}

/// Runs children over the items `plan` gives (asked once, at the first hello), at most
/// `a_child` a child; a child that ends while doing items has those it was in done again one
/// at a time, each alone in a child: one that ends that child too has failed.
fn through_children(
    step: &str,
    jobs: usize,
    a_child: usize,
    mut plan: impl FnMut(&HashMap<String, String>) -> Vec<usize>,
    mut each: impl FnMut(usize, Outcome),
) -> Result<(), StepEnd> {
    let mut todo: Option<Vec<usize>> = None;
    let mut suspects: Vec<usize> = Vec::new();
    let mut deaths = 0;
    loop {
        if stop_asked() {
            return Err(StepEnd::Stopped);
        }
        // The next child's items: the suspects alone, one each, else the next part of the list.
        let (alone, items): (bool, Vec<usize>) = match (&mut todo, suspects.pop()) {
            (_, Some(n)) => (true, vec![n]),
            (Some(list), None) if list.is_empty() => return Ok(()),
            (Some(list), None) => {
                let rest = list.split_off(a_child.min(list.len()));
                (false, std::mem::replace(list, rest))
            }
            (None, None) => (false, Vec::new()),
        };
        let first = todo.is_none();
        let mut given: Vec<usize> = items.clone();
        let mut done = HashSet::new();
        let ran = one_child(
            step,
            if alone { 1 } else { jobs },
            |hello| {
                if first {
                    let mut all = plan(hello);
                    let rest = all.split_off(a_child.min(all.len()));
                    todo = Some(rest);
                    given = all;
                }
                given.clone()
            },
            |n, outcome| {
                done.insert(n);
                each(n, outcome);
            },
        );
        if let Some(why) = ran.error {
            return Err(StepEnd::Failed(why));
        }
        if ran.why.is_none() {
            deaths = 0;
            if stop_asked() {
                return Err(StepEnd::Stopped);
            }
            continue;
        }
        if stop_asked() {
            return Err(StepEnd::Stopped);
        }
        let why = ran.why.unwrap_or_default();
        if alone {
            // The one it was given, if it did not say what came of it.
            for n in given.iter().filter(|n| !done.contains(n)) {
                each(*n, Outcome::Failed(format!("ended its process ({why})")));
            }
            continue;
        }
        if ran.finished == 0 && ran.open.is_empty() {
            deaths += 1;
            if deaths >= DEATHS_IN_A_ROW {
                return Err(StepEnd::Failed(format!("{step}: {DEATHS_IN_A_ROW} children in a row ended before any work ({why})")));
            }
        } else {
            deaths = 0;
        }
        // Those it was in: alone, one by one; those it did not reach: back on the list.
        suspects.extend(ran.open.iter().copied());
        let left: Vec<usize> = given.iter().copied().filter(|n| !done.contains(n) && !ran.open.contains(n)).collect();
        if let Some(list) = &mut todo {
            let mut back = left;
            back.append(list);
            *list = back;
        }
    }
}

// The prepare

fn run(args: &[String]) -> u8 {
    let mut out = Out { last: None };
    let options = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("nativ64-run: {e}\n{USAGE_TEXT}");
            return USAGE;
        }
    };
    if !crate::selected() {
        out.line(&format!("refused {}={} is not set: start it with a run's environment", crate::SWITCH, crate::SWITCH_VALUE));
        return USAGE;
    }
    let cache = crate::cache_dir();
    let pipelines_dir = cache.join("pipelines");
    if let Err(e) = std::fs::create_dir_all(cache.join("shaders")).and_then(|()| std::fs::create_dir_all(&pipelines_dir)) {
        out.line(&format!("refused no cache folder: {e}"));
        return FAILED;
    }
    let _lock = match lock(&lock_path(&cache)) {
        Ok(l) => l,
        Err(why) => {
            out.line(&format!("refused {why}"));
            return REFUSED;
        }
    };
    if let Some(pid) = play_run() {
        out.line(&format!("refused a play run is up (pid {pid}): prepare once it has ended"));
        return REFUSED;
    }
    catch_signals(on_signal);
    // Below the desktop and a run's priority; the children inherit it.
    // SAFETY: a plain call.
    unsafe { libc::nice(10) };
    let watching = AtomicBool::new(true);
    let began = Instant::now();
    let book = victory_gpu::prepare::book_shaders(&pipelines_dir);
    let keys = victory_gpu::pipeline::known::keys(&pipelines_dir);
    out.line(&format!("begin shaders={} pipelines={} jobs={}", book.len(), options.pipelines.name(), options.jobs));
    if book.is_empty() {
        out.line("note no book of shaders yet: runs with VICTORY_PIPELINE_BOOK=1 write it");
    }
    let (mut s, mut p) = (Tally::default(), Tally::default());
    let key = Mutex::new(String::new());
    let finish = |out: &mut Out, status: Status, s: &Tally, p: &Tally, why: Option<&str>| {
        out.line(&end_line(status, began.elapsed().as_secs_f64(), s, p, why));
        status.code()
    };
    let status = std::thread::scope(|scope| {
        scope.spawn(|| {
            while watching.load(Ordering::Relaxed) {
                if play_run().is_some() {
                    let _ = STOP.compare_exchange(0, BY_PLAY, Ordering::Relaxed, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let mut said_stop = false;
        let mut say_stop = |out: &mut Out| {
            if stop_asked() && !said_stop {
                said_stop = true;
                out.line(&format!("stopping {}", stop_why()));
            }
        };
        let result = (|| -> Result<(), StepEnd> {
            // 1. Shaders.
            out.line(&format!("step shaders total={}", book.len()));
            let total = book.len();
            let out_cell = std::cell::RefCell::new(&mut out);
            let shaders = through_children(
                "shaders",
                options.jobs,
                usize::MAX,
                |hello| {
                    let k = hello.get("key").cloned().unwrap_or_default();
                    out_cell.borrow_mut().line(&format!("host {} key={k}", hello.get("host").map_or("", String::as_str)));
                    *key.lock().unwrap_or_else(|e| e.into_inner()) = k;
                    if hello.get("book").and_then(|b| b.parse::<usize>().ok()) != Some(total) {
                        out_cell.borrow_mut().line("note the child read another book than this process: its numbers are used");
                    }
                    (0..total).collect()
                },
                |n, outcome| {
                    let mut out = out_cell.borrow_mut();
                    match outcome {
                        Outcome::New => s.new += 1,
                        Outcome::There => s.there += 1,
                        Outcome::Failed(why) => {
                            s.failed += 1;
                            let name = book.get(n).map_or_else(|| format!("#{n}"), |b| b.name());
                            out.line(&format!("failed shader {name} {}", one_line(&why)));
                        }
                    }
                    out.progress(&shaders_line(&s, total), false);
                    say_stop(&mut out);
                },
            );
            out.progress(&shaders_line(&s, total), true);
            shaders?;
            // 2. Pipelines.
            if options.pipelines == Pipelines::None {
                return Ok(());
            }
            let made_file = pipelines_dir.join("prepared-pipelines.txt");
            let failed_file = pipelines_dir.join("prepare-failed.txt");
            let program = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            // (Shared by the step's two callbacks: what the first hello set up.)
            struct Step {
                fingerprint: String,
                todo: usize,
                made: Option<std::fs::File>,
                failed: Option<std::fs::File>,
            }
            let step = std::cell::RefCell::new(Step { fingerprint: String::new(), todo: 0, made: None, failed: None });
            let tally = std::cell::RefCell::new(Tally::default());
            let out_cell = std::cell::RefCell::new(&mut out);
            let pipelines = through_children(
                "pipelines",
                options.jobs,
                PIPELINES_A_CHILD,
                |hello| {
                    let mut st = step.borrow_mut();
                    // The driver keeps pipelines by program: made by another, not this one's.
                    st.fingerprint = with_program(hello.get("fingerprint").map_or("", String::as_str), &program);
                    let made = listed(&std::fs::read_to_string(&made_file).unwrap_or_default(), &st.fingerprint);
                    let failed = listed(&std::fs::read_to_string(&failed_file).unwrap_or_default(), &st.fingerprint);
                    let (todo, total, there, before) =
                        pipelines_todo(&keys, options.pipelines, &used_keys(&pipelines_dir), &made, &failed);
                    tally.borrow_mut().there = there;
                    st.todo = todo.len();
                    out_cell.borrow_mut().line(&format!(
                        "step pipelines total={total} there={there} failed-before={before} todo={} fingerprint={}",
                        todo.len(),
                        st.fingerprint
                    ));
                    let append = |path: &Path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok();
                    st.made = append(&made_file);
                    st.failed = append(&failed_file);
                    todo
                },
                |n, outcome| {
                    let mut out = out_cell.borrow_mut();
                    let mut st = step.borrow_mut();
                    let mut p = tally.borrow_mut();
                    let key = keys.get(n).cloned().unwrap_or_else(|| format!("#{n}"));
                    let fingerprint = st.fingerprint.clone();
                    match outcome {
                        Outcome::New | Outcome::There => {
                            p.new += 1;
                            if let Some(f) = &mut st.made {
                                let _ = writeln!(f, "{fingerprint} {key}");
                            }
                        }
                        Outcome::Failed(why) => {
                            p.failed += 1;
                            let why = one_line(&why);
                            out.line(&format!("failed pipeline {key} {why}"));
                            if let Some(f) = &mut st.failed {
                                let _ = writeln!(f, "{fingerprint} {key} {why}");
                            }
                        }
                    }
                    out.progress(&pipelines_line(&p, st.todo), false);
                    say_stop(&mut out);
                },
            );
            p = *tally.borrow();
            let todo = step.borrow().todo;
            out.progress(&pipelines_line(&p, todo), true);
            pipelines
        })();
        say_stop(&mut out);
        watching.store(false, Ordering::Relaxed);
        result
    });
    let key = key.into_inner().unwrap_or_else(|e| e.into_inner());
    match status {
        Ok(()) => {
            let binary = std::env::current_exe().unwrap_or_default();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let text = stamp_text(&binary, &key, options.pipelines, &s, &p, began.elapsed().as_secs_f64(), now);
            if let Err(e) = write_atomic(&stamp_path(&cache), &text) {
                out.line(&format!("note the stamp was not written: {e}"));
            }
            finish(&mut out, Status::Done, &s, &p, None)
        }
        Err(StepEnd::Stopped) => finish(&mut out, Status::Stopped, &s, &p, Some(stop_why())),
        Err(StepEnd::Failed(why)) => finish(&mut out, Status::Failed, &s, &p, Some(&why)),
    }
}

/// The renderer's fingerprint (translator, driver, sampler order) with the program's path, as
/// the lists keep it (16 hex digits: the renderer's first 8, then FNV-1a of both, which stays
/// the same across builds of this program).
pub fn with_program(renderer: &str, program: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in renderer.bytes().chain([0]).chain(program.bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:.8}{:08x}", renderer, h as u32)
}

mod child {
    //! `nativ64-run --prepare-child shaders|pipelines --jobs N`: one child of a prepare.
    //! Says hello, reads the numbers of its items from standard input (to its end), does
    //! them, says `end`. SIGTERM: the items in hand are finished, the rest left.

    use super::*;

    static STOP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }

    fn say(text: &str) {
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
            // Whoever asked is gone.
            // SAFETY: ends the process at once; every cache file is written whole or not at all.
            unsafe { libc::_exit(super::STOPPED as i32) };
        }
    }

    fn items() -> Vec<usize> {
        std::io::stdin().lock().lines().map_while(Result::ok).filter_map(|l| l.trim().parse().ok()).collect()
    }

    pub(super) fn run(args: &[String]) -> u8 {
        // Ends with the prepare, however it ends.
        // SAFETY: a plain call.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
        catch_signals(on_signal);
        // `NATIV64_PREPARE_LOG=<filter>` (`info`, `warn`, ...): the renderer's own log lines of
        // what this child translates and makes, on stderr with the prepare's lines. Off unless
        // set: a prepare prints progress, not the log of a run.
        if let Ok(filter) = std::env::var("NATIV64_PREPARE_LOG") {
            use tracing_subscriber::prelude::*;
            let lines = tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .with_filter(tracing_subscriber::EnvFilter::new(filter));
            let _ = tracing_subscriber::registry().with(lines).try_init();
        }
        let step = args.first().map(String::as_str).unwrap_or("");
        let jobs = args
            .iter()
            .position(|a| a == "--jobs")
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(1usize)
            .max(1);
        if !crate::selected() {
            say("error not the renderer's environment");
            return USAGE;
        }
        let cache = crate::cache_dir();
        let shaders = cache.join("shaders");
        let pipelines = cache.join("pipelines");
        // As a run: the failure report, the console, the sampler order's list and the shader
        // cache; no pipeline library (what is made is the driver's and vkd3d-proton's to keep).
        crate::d3d12::setup_prepare();
        victory_gpu::pipeline::known::use_translations(shaders.clone());
        let host = match victory_gpu::prepare::open_host() {
            Ok(h) => h,
            Err(e) => {
                say(&format!("error {e}"));
                return FAILED;
            }
        };
        match step {
            "shaders" => shaders_step(&shaders, &pipelines, &host, jobs),
            "pipelines" => pipelines_step(&pipelines, &host, jobs),
            _ => {
                say(&format!("error {step}: not a step"));
                USAGE
            }
        }
    }

    fn shaders_step(cache: &Path, dir: &Path, host: &str, jobs: usize) -> u8 {
        let book = victory_gpu::prepare::book_shaders(dir);
        say(&format!(
            "hello host={} key={} book={}",
            hello_word(host),
            victory_gpu::prepare::translation_key(),
            book.len()
        ));
        let items = items();
        let file = match std::fs::File::open(victory_gpu::prepare::book_file(dir)) {
            Ok(f) => f,
            Err(_) if book.is_empty() => {
                say("end");
                return DONE;
            }
            Err(e) => {
                say(&format!("error the book: {e}"));
                return FAILED;
            }
        };
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..jobs.min(items.len()) {
                s.spawn(|| loop {
                    if STOP.load(Ordering::Relaxed) {
                        return;
                    }
                    let Some(&n) = items.get(next.fetch_add(1, Ordering::Relaxed)) else { return };
                    let Some(shader) = book.get(n) else {
                        say(&format!("d {n} failed not in the book"));
                        continue;
                    };
                    let container = match shader.read(&file) {
                        Ok(c) => c,
                        Err(e) => {
                            say(&format!("d {n} failed not read from the book: {e}"));
                            continue;
                        }
                    };
                    if victory_gpu::prepare::in_cache(cache, &container) {
                        say(&format!("d {n} there"));
                        continue;
                    }
                    say(&format!("a {n}"));
                    match victory_gpu::prepare::translate(&container) {
                        Ok(()) => say(&format!("d {n} new")),
                        Err(why) => say(&format!("d {n} failed {}", one_line(&why))),
                    }
                });
            }
        });
        say("end");
        DONE
    }

    fn pipelines_step(dir: &Path, host: &str, jobs: usize) -> u8 {
        say(&format!("hello host={} fingerprint={}", hello_word(host), victory_gpu::pipeline::known::fingerprint()));
        let items = items();
        std::thread::scope(|s| {
            for t in 0..jobs.min(items.len()) {
                let these: Vec<usize> = items.iter().copied().skip(t).step_by(jobs).collect();
                s.spawn(move || {
                    victory_gpu::pipeline::known::make_while(
                        dir,
                        &these,
                        || !STOP.load(Ordering::Relaxed),
                        |n, came| match came {
                            None => say(&format!("a {n}")),
                            Some((_, true)) => say(&format!("d {n} new")),
                            Some((_, false)) => say(&format!("d {n} failed no host pipeline")),
                        },
                    );
                });
            }
        });
        // Those it never reached (not in the book), unless stopped.
        say("end");
        DONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn options_are_read_and_wrong_ones_refused() {
        let o = parse(&[]).unwrap();
        assert_eq!((o.pipelines, o.jobs), (Pipelines::Used, default_jobs()));
        assert!(default_jobs() >= 1);
        let o = parse(&args(&["--pipelines", "all", "--jobs", "3"])).unwrap();
        assert_eq!((o.pipelines, o.jobs), (Pipelines::All, 3));
        assert_eq!(parse(&args(&["--pipelines=none"])).unwrap().pipelines, Pipelines::None);
        for bad in [&["--pipelines", "some"][..], &["--jobs", "0"], &["--jobs"], &["--fast"]] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
        assert_eq!(from_args(&args(&["--check"])), None);
    }

    #[test]
    fn lines_have_their_documented_form() {
        let s = Tally { new: 1100, there: 97, failed: 3 };
        assert_eq!(shaders_line(&s, 19110), "shaders 1200/19110 translated=1100 there=97 failed=3");
        let p = Tally { new: 290, there: 8, failed: 2 };
        assert_eq!(pipelines_line(&p, 2552), "pipelines 292/2552 made=290 failed=2");
        assert_eq!(
            end_line(Status::Done, 312.4, &s, &p, None),
            "end done seconds=312 shaders_translated=1100 shaders_there=97 shaders_failed=3 \
             pipelines_made=290 pipelines_there=8 pipelines_failed=2"
        );
        assert!(end_line(Status::Stopped, 1.0, &s, &p, Some("a play\nrun started")).ends_with(" why=a play run started"));
        assert_eq!((Status::Done.code(), Status::Failed.code(), Status::Stopped.code()), (0, 3, 4));
        assert!(REFUSED != DONE && REFUSED != FAILED && REFUSED != STOPPED && USAGE == 64);
    }

    #[test]
    fn child_lines_are_read_back() {
        assert_eq!(parse_child_line("a 12"), Some(ChildLine::Began(12)));
        assert_eq!(parse_child_line("d 3 new"), Some(ChildLine::Done(3, Outcome::New)));
        assert_eq!(parse_child_line("d 3 there"), Some(ChildLine::Done(3, Outcome::There)));
        assert_eq!(
            parse_child_line("d 4 failed LDS over the host's 8192"),
            Some(ChildLine::Done(4, Outcome::Failed("LDS over the host's 8192".into())))
        );
        assert_eq!(parse_child_line("end"), Some(ChildLine::End));
        assert_eq!(parse_child_line("error no host"), Some(ChildLine::Error("no host".into())));
        assert_eq!(parse_child_line("d x new"), None);
        assert_eq!(parse_child_line("noise from a library"), None);
        let Some(ChildLine::Hello(words)) = parse_child_line(&format!("hello host={} key=0123", hello_word("NVIDIA GeForce RTX 5090"))) else {
            panic!("a hello");
        };
        assert_eq!(words["host"], "NVIDIA GeForce RTX 5090");
        assert_eq!(words["key"], "0123");
    }

    #[test]
    fn a_play_run_is_told_from_a_prepare() {
        assert!(is_play_cmdline(b"/x/target/victory-opt/release/nativ64-run\0--timeout\00\0--data\0/g\0/g/t.exe\0"));
        assert!(!is_play_cmdline(b"/x/release/nativ64-run\0--prepare\0--jobs\04\0"));
        assert!(!is_play_cmdline(b"/x/release/nativ64-run\0--prepare-child\0shaders\0"));
        assert!(!is_play_cmdline(b"grep\0nativ64-run --timeout\0"));
        assert!(!is_play_cmdline(b""));
    }

    /// Made and failed pipelines of this fingerprint are skipped; another fingerprint's not.
    #[test]
    fn a_second_prepare_skips_what_is_there() {
        let keys: Vec<String> = ["k0", "k1", "k2", "k3", "k4"].iter().map(|k| (*k).to_owned()).collect();
        let used: HashSet<String> = ["k1", "k3", "k4", "elsewhere"].iter().map(|k| (*k).to_owned()).collect();
        let made_text = "fp k1\nold k3\nfp k0\n";
        let failed_text = "fp k4 no host pipeline\n";
        let made = listed(made_text, "fp");
        let failed = listed(failed_text, "fp");
        assert_eq!(made, ["k1", "k0"].iter().map(|k| (*k).to_owned()).collect());
        let (todo, total, there, before) = pipelines_todo(&keys, Pipelines::Used, &used, &made, &failed);
        assert_eq!((todo, total, there, before), (vec![3], 3, 1, 1));
        let (todo, total, there, before) = pipelines_todo(&keys, Pipelines::All, &used, &made, &failed);
        // The used ones first.
        assert_eq!((todo, total, there, before), (vec![3, 2], 5, 2, 1));
        let (todo, total, ..) = pipelines_todo(&keys, Pipelines::None, &used, &made, &failed);
        assert!(todo.is_empty() && total == 0);
        // Another fingerprint (a new driver or translator): all again.
        let (todo, ..) = pipelines_todo(&keys, Pipelines::Used, &used, &listed(made_text, "new"), &HashSet::new());
        assert_eq!(todo, vec![1, 3, 4]);
    }

    #[test]
    fn the_used_lists_are_read() {
        let dir = std::env::temp_dir().join(format!("nativ64-prepare-used-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("early-pipelines.txt"), "aa\nbb\n").unwrap();
        std::fs::write(dir.join("slow-pipelines.txt"), "\ncc 1200\n\nbb 1500\n").unwrap();
        let used = used_keys(&dir);
        assert_eq!(used, ["aa", "bb", "cc"].iter().map(|k| (*k).to_owned()).collect());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_lock_is_one_holders_and_the_stamp_names_the_binary() {
        let dir = std::env::temp_dir().join(format!("nativ64-prepare-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let held = lock(&lock_path(&dir)).expect("free");
        let again = lock(&lock_path(&dir)).err().expect("held");
        assert!(again.contains(&std::process::id().to_string()), "{again}");
        drop(held);
        assert!(lock(&lock_path(&dir)).is_ok(), "let go with its holder");
        let binary = dir.join("nativ64-run");
        std::fs::write(&binary, b"0123").unwrap();
        let text = stamp_text(&binary, "00ff", Pipelines::Used, &Tally { new: 1, there: 2, failed: 0 }, &Tally::default(), 9.6, 77);
        for line in [&format!("binary={}", binary.display())[..], "binary_size=4", "key=00ff", "pipelines=used", "shaders_there=2", "seconds=10", "finished=77"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        write_atomic(&stamp_path(&dir), &text).unwrap();
        assert_eq!(std::fs::read_to_string(stamp_path(&dir)).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
