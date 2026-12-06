//! Diagnostics: switches that change while the title runs, driven by a file
//! (`VICTORY_HOT_AB=<path>`; unset: nothing here costs more than one atomic
//! load). The file holds lines `VICTORY_NAME=value` (blank lines and `#`
//! lines are skipped). Once a second, at a present, the file's modified time
//! is looked at; when it has changed, its lines replace the override table
//! as a whole (a name no longer in the file goes back to the environment)
//! and the next segment begins. A run is then driven from outside: write
//! file A, wait 30 s, write file B, wait 30 s, and so on, and the log tells
//! each segment's frame times (`hot-ab: segment ...`, when it starts, every
//! five seconds and when the next one begins; the first second of a segment
//! is left out of its numbers).
//!
//! Only switches read through [`var`], [`over`] or [`switch`] at their use
//! site follow the file; those read once into a cache, and anything that
//! changes compiled shaders, do not. Here that is every switch read through
//! `toggled!` and `asked_for!` (`crate::switch`), in every build, and those
//! whose own text says so. A segment's line names the switches of the file
//! that nothing has asked for, so that a segment that changed nothing is not
//! read as "no difference".
//!
//! From VIctory-NVIDIA PR #1619. It stands beside `VICTORY_AB` (`crate::ab`,
//! diagnostics builds: phases by the clock, every combination in turn, on/off
//! only), which goes on as it was; the file wins where both name a switch.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// Whether `VICTORY_HOT_AB` names a file.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The override table: name and value, in the order of the file's lines.
static TABLE: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The number of the table: 1 for the first file read, one more for each
/// one after. For [`switch`]'s caches.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The names asked for through [`over`] since the start, in the file or not.
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `name` is set to by the file now, if it is. Costs one atomic load
/// when `VICTORY_HOT_AB` is unset.
pub(crate) fn over(name: &str) -> Option<String> {
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    {
        let mut asked = lock(&ASKED);
        if !asked.iter().any(|n| n == name) {
            asked.push(name.to_string());
        }
    }
    lock(&TABLE).iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
}

/// What the file says of on/off switch `name` now, if it names it: on unless
/// `0` (`on_unless_zero`), or on only when `1`. `cache` is the use site's own
/// (zeroed): the table is read once per file read, not at every use, so that
/// a switch asked thousands of times a frame costs two atomic loads while a
/// file is followed and one when none is.
pub(crate) fn switch(name: &str, cache: &AtomicU64, on_unless_zero: bool) -> Option<bool> {
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    let generation = GENERATION.load(Relaxed);
    let cached = cache.load(Relaxed);
    if generation != 0 && cached >> 2 == generation {
        return match cached & 3 {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
    }
    let now = over(name).map(|v| if on_unless_zero { v != "0" } else { v == "1" });
    if generation != 0 {
        let state = match now {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        cache.store(generation << 2 | state, Relaxed);
    }
    now
}

/// What `name` is now: the file's value, else the environment's.
#[allow(dead_code)]
pub(crate) fn var(name: &str) -> Option<String> {
    over(name).or_else(|| std::env::var(name).ok())
}

/// The lines of the file as `(name, value)`: `NAME=value`, split at the first
/// `=`, both trimmed; only names that begin with `VICTORY_`; the last line
/// for a name wins.
fn parse(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let (name, value) = (name.trim(), value.trim());
        if !name.starts_with("VICTORY_") || name.len() == "VICTORY_".len() {
            continue;
        }
        match out.iter_mut().find(|(n, _)| n == name) {
            Some(entry) => entry.1 = value.to_string(),
            None => out.push((name.to_string(), value.to_string())),
        }
    }
    out
}

/// `NAME=value NAME=value`, for the log.
fn describe(table: &[(String, String)]) -> String {
    if table.is_empty() {
        return "defaults".to_string();
    }
    table.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join(" ")
}

/// For a segment's line: the names of the table nothing has asked for
/// through [`over`] (empty when all were).
fn unread(table: &[(String, String)], asked: &[String]) -> String {
    let names: Vec<&str> =
        table.iter().map(|(n, _)| n.as_str()).filter(|n| !asked.iter().any(|a| a == n)).collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("; not read through the file so far, so unchanged: {}", names.join(" "))
    }
}

/// The frames' median and nine tenths (ms).
fn summary(frames: &[f32]) -> (f32, f32) {
    if frames.is_empty() {
        return (0.0, 0.0);
    }
    let mut v = frames.to_vec();
    v.sort_unstable_by(f32::total_cmp);
    (v[v.len() / 2], v[(v.len() - 1) * 9 / 10])
}

/// How long the first frames of a segment are left out of its numbers.
const SETTLE: Duration = Duration::from_secs(1);
const CHECK_EVERY: Duration = Duration::from_secs(1);
const LOG_EVERY: Duration = Duration::from_secs(5);

struct Run {
    path: PathBuf,
    seen: Option<SystemTime>,
    checked: Instant,
    frame: u64,
    /// 0 until the first file is applied.
    segment: u64,
    settings: String,
    began: Instant,
    logged: Instant,
    frames: Vec<f32>,
}

impl Run {
    fn line(&self) {
        let (median, p90) = summary(&self.frames);
        tracing::info!(
            "hot-ab: segment {} ({}) frames {} median {median:.1} ms p90 {p90:.1} ms{}",
            self.segment,
            self.settings,
            self.frames.len(),
            unread(&lock(&TABLE), &lock(&ASKED))
        );
    }

    /// Reads the file if it has changed; whether a new segment began.
    fn reload(&mut self, now: Instant) -> bool {
        let Ok(modified) = std::fs::metadata(&self.path).and_then(|m| m.modified()) else { return false };
        if self.seen == Some(modified) {
            return false;
        }
        let Ok(text) = std::fs::read_to_string(&self.path) else { return false };
        self.seen = Some(modified);
        let table = parse(&text);
        if self.segment > 0 {
            self.line();
        }
        self.segment += 1;
        self.settings = describe(&table);
        {
            // The number moves under the table's lock, after the table: a
            // use that sees the new number reads the new table.
            let mut current = lock(&TABLE);
            *current = table;
            GENERATION.fetch_add(1, Relaxed);
        }
        tracing::info!("hot-ab: segment {} starts: {} (frame {})", self.segment, self.settings, self.frame);
        (self.began, self.logged) = (now, now);
        self.frames.clear();
        true
    }
}

fn run() -> &'static Mutex<Option<Run>> {
    static RUN: OnceLock<Mutex<Option<Run>>> = OnceLock::new();
    RUN.get_or_init(|| {
        let run = std::env::var_os("VICTORY_HOT_AB").filter(|p| !p.is_empty()).map(|path| {
            let now = Instant::now();
            ACTIVE.store(true, Relaxed);
            tracing::info!("hot-ab: following {}", PathBuf::from(&path).display());
            Run {
                path: path.into(),
                seen: None,
                checked: now - CHECK_EVERY,
                frame: 0,
                segment: 0,
                settings: String::new(),
                began: now,
                logged: now,
                frames: Vec::new(),
            }
        });
        Mutex::new(run)
    })
}

/// A frame was presented, `interval_ms` after the one before.
pub(crate) fn presented(interval_ms: f32) {
    // Once the first call has found nothing asked for, this is the whole cost.
    static OFF: AtomicBool = AtomicBool::new(false);
    if OFF.load(Relaxed) {
        return;
    }
    let mut guard = lock(run());
    let Some(r) = guard.as_mut() else {
        OFF.store(true, Relaxed);
        return;
    };
    let now = Instant::now();
    r.frame += 1;
    if now.duration_since(r.checked) >= CHECK_EVERY {
        r.checked = now;
        r.reload(now);
    }
    if r.segment == 0 {
        return;
    }
    if now.duration_since(r.began) >= SETTLE {
        r.frames.push(interval_ms);
    }
    if now.duration_since(r.logged) >= LOG_EVERY {
        r.logged = now;
        r.line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that set [`ACTIVE`] and [`TABLE`] run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn parses_lines() {
        let t = parse("# a comment\nVICTORY_A=1\n  VICTORY_B = two words \n\nOTHER=3\nVICTORY_=4\nnoequals\nVICTORY_A=5\nVICTORY_C=\n");
        assert_eq!(
            t,
            vec![("VICTORY_A".into(), "5".into()), ("VICTORY_B".into(), "two words".into()), ("VICTORY_C".into(), "".into())]
        );
        assert_eq!(describe(&t), "VICTORY_A=5 VICTORY_B=two words VICTORY_C=");
        assert_eq!(describe(&[]), "defaults");
    }

    #[test]
    fn table_overrides_then_environment() {
        // Names no other test uses.
        let _one = lock(&SERIAL);
        ACTIVE.store(true, Relaxed);
        *lock(&TABLE) = vec![("VICTORY_HOT_TEST_X".into(), "7".into())];
        assert_eq!(over("VICTORY_HOT_TEST_X").as_deref(), Some("7"));
        assert_eq!(var("VICTORY_HOT_TEST_X").as_deref(), Some("7"));
        assert_eq!(var("VICTORY_HOT_TEST_NONE"), None);
        *lock(&TABLE) = Vec::new();
        assert_eq!(over("VICTORY_HOT_TEST_X"), None);
        ACTIVE.store(false, Relaxed);
        assert_eq!(over("VICTORY_HOT_TEST_X"), None);
    }

    #[test]
    fn reload_follows_file_changes() {
        let _one = lock(&SERIAL);
        let path = std::env::temp_dir().join(format!("victory-hot-ab-test-{}.txt", std::process::id()));
        std::fs::write(&path, "VICTORY_HOT_TEST_Y=1\n").unwrap();
        let now = Instant::now();
        let mut r = Run {
            path: path.clone(),
            seen: None,
            checked: now,
            frame: 3,
            segment: 0,
            settings: String::new(),
            began: now,
            logged: now,
            frames: vec![1.0],
        };
        assert!(r.reload(now));
        assert_eq!((r.segment, r.settings.as_str()), (1, "VICTORY_HOT_TEST_Y=1"));
        assert!(r.frames.is_empty());
        assert!(!r.reload(now));
        std::fs::write(&path, "VICTORY_HOT_TEST_Y=2\n").unwrap();
        let t = std::fs::metadata(&path).unwrap().modified().unwrap() + Duration::from_secs(2);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
        assert!(r.reload(now));
        assert_eq!((r.segment, r.settings.as_str()), (2, "VICTORY_HOT_TEST_Y=2"));
        *lock(&TABLE) = Vec::new();
        let _ = std::fs::remove_file(&path);
    }

    /// An on/off switch follows the table through its site's cache: read
    /// again only when another file was read, and by the site's own rule
    /// (on unless `0`, or on only when `1`). A name the file has that nothing
    /// asked for is named in the segment's line.
    #[test]
    fn a_switch_follows_the_file_through_its_cache() {
        let _one = lock(&SERIAL);
        ACTIVE.store(true, Relaxed);
        let set = |lines: &[(&str, &str)]| {
            let mut t = lock(&TABLE);
            *t = lines.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
            GENERATION.fetch_add(1, Relaxed);
        };
        let (a, b) = (AtomicU64::new(0), AtomicU64::new(0));
        set(&[("VICTORY_HOT_TEST_S", "0"), ("VICTORY_HOT_TEST_NEVER", "1")]);
        assert_eq!(switch("VICTORY_HOT_TEST_S", &a, true), Some(false));
        assert_eq!(switch("VICTORY_HOT_TEST_S", &b, false), Some(false));
        // The cache answers: the table changed without a new number.
        lock(&TABLE)[0].1 = "1".into();
        assert_eq!(switch("VICTORY_HOT_TEST_S", &a, true), Some(false));
        set(&[("VICTORY_HOT_TEST_S", "yes"), ("VICTORY_HOT_TEST_NEVER", "1")]);
        assert_eq!(switch("VICTORY_HOT_TEST_S", &a, true), Some(true));
        assert_eq!(switch("VICTORY_HOT_TEST_S", &b, false), Some(false));
        assert_eq!(
            unread(&lock(&TABLE), &lock(&ASKED)),
            "; not read through the file so far, so unchanged: VICTORY_HOT_TEST_NEVER"
        );
        set(&[]);
        assert_eq!(switch("VICTORY_HOT_TEST_S", &a, true), None);
        assert_eq!(unread(&lock(&TABLE), &lock(&ASKED)), "");
        ACTIVE.store(false, Relaxed);
        assert_eq!(switch("VICTORY_HOT_TEST_S", &a, true), None);
    }

    #[test]
    fn summary_median_and_p90() {
        assert_eq!(summary(&[]), (0.0, 0.0));
        let v: Vec<f32> = (1..=10).map(|n| n as f32).collect();
        assert_eq!(summary(&v), (6.0, 9.0));
    }
}
