//! The settings diagnostic (`nativ64_victory::patches::settings`) on memory of the test's own,
//! laid out as the title's getter walks it: the object found or refused, the dump's lines
//! against a fixture the script's tests read too, when a dump is written, fields set and
//! held. No thread is started here: each look is a call of `Watcher::step`.

use nativ64::console::Model;
use nativ64_victory::patches::settings::{
    self, dump_lines, parse_sets, snapshot, Asked, Header, Missing, Watcher, MAX_DUMPS, METHOD, OBJECT_BYTES, OFFSET,
    ROOT, SETTLE, SETTLE_AT_MOST, SLOT, WINDOW_BYTES,
};
use std::time::Duration;

/// An "image" of zeros big enough to hold the root pointer (never touched but there), a root,
/// an object with the settings at their place in it, and its vtable.
struct Fake {
    image: Vec<u8>,
    root: Box<[u64; 2]>,
    object: Vec<u8>,
    vtable: Box<[u64; 16]>,
}

impl Fake {
    fn new() -> Fake {
        let mut f = Fake {
            image: vec![0u8; ROOT as usize + 0x1000],
            root: Box::new([0; 2]),
            object: vec![0u8; OFFSET as usize + WINDOW_BYTES],
            vtable: Box::new([0; 16]),
        };
        f.vtable[(SLOT / 8) as usize] = f.base() + u64::from(METHOD);
        let vtable = f.vtable.as_ptr() as u64;
        f.object[..8].copy_from_slice(&vtable.to_le_bytes());
        f.root[1] = f.object.as_ptr() as u64;
        let root = f.root.as_ptr() as u64;
        f.point_root_at(root);
        // the settings: each word its own offset, as a number
        for off in (0..WINDOW_BYTES).step_by(4) {
            f.put(off, &(off as u32).to_le_bytes());
        }
        f
    }

    fn base(&self) -> u64 {
        self.image.as_ptr() as u64
    }

    fn size(&self) -> usize {
        self.image.len()
    }

    fn settings(&self) -> u64 {
        self.object.as_ptr() as u64 + OFFSET
    }

    fn point_root_at(&mut self, root: u64) {
        self.image[ROOT as usize..ROOT as usize + 8].copy_from_slice(&root.to_le_bytes());
    }

    /// The "title" writes `bytes` at `off` of its settings.
    fn put(&mut self, off: usize, bytes: &[u8]) {
        let at = OFFSET as usize + off;
        self.object[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// The settings' bytes as the kernel reads them (the watcher writes through the kernel).
    fn word(&self, off: usize) -> u32 {
        let mut w = [0u8; 4];
        assert_eq!(settings::read_at(self.settings() + off as u64, &mut w), 4);
        u32::from_le_bytes(w)
    }

    fn watcher(&self, asked: Asked) -> Watcher {
        Watcher::new(asked, Model::SeriesX, self.base(), self.size())
    }
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

#[test]
fn the_object_is_found_as_the_titles_getter_finds_it() {
    let mut f = Fake::new();
    let snap = snapshot(f.base(), f.size()).unwrap();
    assert_eq!(snap.at, f.settings());
    assert_eq!(snap.bytes.len(), WINDOW_BYTES);
    assert!(snap.bytes.chunks(4).enumerate().all(|(i, w)| w == (i as u32 * 4).to_le_bytes()));

    // another build: the method in the slot is not the expected one
    let good = f.vtable[(SLOT / 8) as usize];
    f.vtable[(SLOT / 8) as usize] = good + 0x10;
    assert_eq!(snapshot(f.base(), f.size()), Err(Missing::OtherMethod(good + 0x10)));
    f.vtable[(SLOT / 8) as usize] = good;

    // before the title has made its objects
    f.root[1] = 0;
    assert_eq!(snapshot(f.base(), f.size()), Err(Missing::NotYet("the root's object")));
    f.point_root_at(0);
    assert_eq!(snapshot(f.base(), f.size()), Err(Missing::NotYet("the root pointer")));

    // an image too small for the places
    assert_eq!(snapshot(f.base(), 0x1000), Err(Missing::OtherImage));
}

#[test]
fn an_unmapped_address_is_refused_not_a_fault() {
    let mut f = Fake::new();
    // the root names the zero page, then an address no process has
    for nowhere in [0x1000u64, 0xffff_8000_0000_0000, u64::MAX - 4] {
        f.point_root_at(nowhere);
        assert_eq!(snapshot(f.base(), f.size()), Err(Missing::Unreadable("the root")), "{nowhere:#x}");
    }
    // the root is fine, the object it names is gone
    let root = f.root.as_ptr() as u64;
    f.point_root_at(root);
    f.root[1] = 0x2000;
    assert_eq!(snapshot(f.base(), f.size()), Err(Missing::Unreadable("the object")));
    // the image itself unmapped (a test image dropped under a thread still looking)
    assert_eq!(snapshot(0x3000, f.size()), Err(Missing::Unreadable("the root pointer")));
    // a write there is an error too
    assert!(settings::write_at(0x1000, &[1, 2, 3, 4]).is_err());
    let mut out = [0u8; 4];
    assert_eq!(settings::read_at(0x1000, &mut out), 0);

    // a watcher with everything asked says so once, half a minute in, and writes nothing
    let (sets, _) = parse_sets("1f4:u32=1");
    f.point_root_at(0x1000);
    let mut w = f.watcher(Asked { dump: true, sets, notes: vec![] });
    assert!(w.step(secs(1.0)).is_empty());
    let said = w.step(secs(31.0));
    assert_eq!(said, ["nativ64-victory: settings: not found 31 s in: the root is not readable"]);
    assert!(w.step(secs(40.0)).is_empty());
}

/// The object at the end of a mapping: the dump is the bytes there are, the whole object at
/// least, and nothing faults.
#[test]
fn a_window_that_runs_into_unmapped_memory_is_cut() {
    let mut f = Fake::new();
    let page = 4096usize;
    // two pages, the second without access: the object's settings end 0xc0 before it
    let map = unsafe {
        libc::mmap(std::ptr::null_mut(), 2 * page, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
    };
    assert_ne!(map, libc::MAP_FAILED);
    assert_eq!(unsafe { libc::mprotect(map.cast::<u8>().add(page).cast(), page, libc::PROT_NONE) }, 0);
    let object = map as u64;
    assert!(OFFSET as usize + OBJECT_BYTES < page && OFFSET as usize + WINDOW_BYTES > page);
    unsafe { (map as *mut u64).write(f.vtable.as_ptr() as u64) };
    f.root[1] = object;
    let snap = snapshot(f.base(), f.size()).unwrap();
    assert_eq!(snap.at, object + OFFSET);
    assert_eq!(snap.bytes.len(), page - OFFSET as usize);
    assert!(snap.bytes.len() >= OBJECT_BYTES && snap.bytes.len() < WINDOW_BYTES);
    let lines = dump_lines(&Header { n: 1, console: "Series X", at: snap.at, image: (f.base(), f.size()), seconds: 0 }, &snap.bytes, None);
    assert_eq!(lines.len(), snap.bytes.len() / 4 + 2);
    assert!(lines[0].contains(" window=0x368 "), "{}", lines[0]);
    // the object itself out of reach: refused
    f.root[1] = object + page as u64 - 0x800;
    unsafe { ((object + page as u64 - 0x800) as *mut u64).write(f.vtable.as_ptr() as u64) };
    assert_eq!(snapshot(f.base(), f.size()), Err(Missing::Unreadable("the settings")));
    unsafe { libc::munmap(map, 2 * page) };
}

/// The fixture's bytes: the start of an object as the title lays it out (a vtable, a word, a
/// vtable, a word, then data), and the same after one level fell from 3 to 1.
fn fixture_bytes() -> (Vec<u8>, Vec<u8>) {
    let mut a = Vec::new();
    a.extend(0x1_4655_b9b0u64.to_le_bytes());
    a.extend(0x1234_5678u32.to_le_bytes());
    a.extend(0u32.to_le_bytes());
    a.extend(0x1_4655_aa60u64.to_le_bytes());
    a.extend(3u32.to_le_bytes());
    a.extend(0u32.to_le_bytes());
    a.extend(1.0f32.to_le_bytes());
    a.extend(0.8f32.to_le_bytes());
    a.extend((-1i32).to_le_bytes());
    a.extend(2560u32.to_le_bytes());
    let mut b = a.clone();
    b[0x18] = 1;
    (a, b)
}

const FIXTURE: &str = include_str!("data/settings-dump.log");

/// The dump's lines are the fixture's, which `scripts/session-2026-11-29/test_settings_diff.py`
/// reads back with the script's parser. `NATIV64_BLESS=1` writes the fixture anew.
#[test]
fn the_dumps_lines_are_the_fixtures() {
    let (a, b) = fixture_bytes();
    let image = (0x1_4000_0000u64, 0x0b06_d000usize);
    let mut text = String::new();
    for (n, bytes, before, seconds) in [(1, &a, None, 12), (2, &b, Some(a.as_slice()), 340)] {
        for line in dump_lines(&Header { n, console: "Series X", at: 0x2_1e3f_0c98, image, seconds }, bytes, before) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    if std::env::var_os("NATIV64_BLESS").is_some() {
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/settings-dump.log"), &text).unwrap();
        return;
    }
    assert_eq!(text, FIXTURE);
    // what the script's test expects of it
    assert!(text.starts_with(
        "nativ64-victory: settings dump begin n=1 console=Series-X at=0x21e3f0c98 class=image+0x655b9b0 object=0x2a8 window=0x30 seconds=12 hash=0x"
    ));
    assert!(text.contains("\nnativ64-victory: settings dump word n=1 off=0x018 size=4 data=1 hex=03000000 int=3 float=-\n"));
    assert!(text.contains("\nnativ64-victory: settings dump word n=2 off=0x018 size=4 data=1 hex=01000000 int=1 float=- was=03000000\n"));
    assert!(text.contains(" off=0x024 size=4 data=1 hex=cdcc4c3f int=1061997773 float=0.8\n"));
    assert!(text.contains(" off=0x028 size=4 data=1 hex=ffffffff int=-1 float=-\n"));
    assert!(text.contains(" off=0x000 size=4 data=0 hex=b0b95546 "));
    assert!(text.ends_with("nativ64-victory: settings dump end n=2 words=12\n"));
}

#[test]
fn a_dump_waits_for_the_object_to_stand_still_and_follows_its_changes() {
    let mut f = Fake::new();
    let mut w = f.watcher(Asked { dump: true, ..Asked::default() });
    assert_eq!(w.interval(secs(1.0)), Duration::from_millis(500));
    // found: said once; not dumped before it has stood still
    let first = w.step(secs(5.0));
    assert_eq!(first.len(), 1);
    assert!(first[0].starts_with("nativ64-victory: settings: the object is at 0x"), "{}", first[0]);
    assert!(w.step(secs(6.0)).is_empty());
    // the title stores again: the wait starts over
    f.put(0x1f4, &3u32.to_le_bytes());
    assert!(w.step(secs(6.5)).is_empty());
    assert!(w.step(secs(8.0)).is_empty());
    let dump = w.step(secs(6.5) + SETTLE);
    assert_eq!(dump.len(), WINDOW_BYTES / 4 + 2);
    assert!(dump[0].starts_with("nativ64-victory: settings dump begin n=1 console=Series-X at=0x"), "{}", dump[0]);
    assert!(dump[0].contains(" object=0x2a8 window=0x400 seconds=8 hash=0x"), "{}", dump[0]);
    assert!(dump.contains(&"nativ64-victory: settings dump word n=1 off=0x1f4 size=4 data=1 hex=03000000 int=3 float=-".to_string()));
    assert_eq!(dump.last().unwrap(), "nativ64-victory: settings dump end n=1 words=256");
    // unchanged: nothing more
    assert!(w.step(secs(20.0)).is_empty());
    // bytes after the object change (not the settings): nothing
    f.put(OBJECT_BYTES + 8, &7u32.to_le_bytes());
    assert!(w.step(secs(25.0)).is_empty() && w.step(secs(30.0)).is_empty());
    // a field changes: dumped again once still, the word marked
    f.put(0x1f4, &1u32.to_le_bytes());
    assert!(w.step(secs(40.0)).is_empty());
    let again = w.step(secs(42.5));
    assert!(again[0].contains(" dump begin n=2 "));
    assert!(again.contains(&"nativ64-victory: settings dump word n=2 off=0x1f4 size=4 data=1 hex=01000000 int=1 float=- was=03000000".to_string()));
    // the change after the object is in this dump, as a change since the last one
    assert!(again.iter().any(|l| l.contains(" off=0x2b0 size=4 data=0 hex=07000000 ") && l.ends_with(" was=b0020000")));
    assert_eq!(again.iter().filter(|l| l.contains(" was=")).count(), 2);

    // a field that never stands still is dumped all the same, after the longest wait
    let mut t = 100.0;
    while secs(t) < secs(100.0) + SETTLE_AT_MOST {
        f.put(0x44, &(t as f32).to_le_bytes());
        assert!(w.step(secs(t)).is_empty(), "{t}");
        t += 1.0;
    }
    f.put(0x44, &0.5f32.to_le_bytes());
    let third = w.step(secs(t));
    assert!(third[0].contains(" dump begin n=3 "));
    assert!(third.iter().any(|l| l.contains(" off=0x044 size=4 data=1 hex=0000003f int=1056964608 float=0.5 was=")));

    // no more than MAX_DUMPS, and the end of them said once
    for n in 4..=MAX_DUMPS + 2 {
        let at = 200.0 + f64::from(n) * 10.0;
        f.put(0x48, &n.to_le_bytes());
        assert!(w.step(secs(at)).is_empty());
        let lines = w.step(secs(at + 3.0));
        if n <= MAX_DUMPS {
            assert!(lines[0].contains(&format!(" dump begin n={n} ")), "{}", lines[0]);
        } else if n == MAX_DUMPS + 1 {
            assert_eq!(lines.len(), 1);
            assert!(lines[0].ends_with(&format!("{MAX_DUMPS} dumps written, no more")), "{}", lines[0]);
        } else {
            assert!(lines.is_empty());
        }
    }
}

#[test]
fn fields_are_set_held_and_said() {
    let mut f = Fake::new();
    f.put(0x1f4, &3u32.to_le_bytes());
    f.put(0x44, &1.0f32.to_le_bytes());
    f.put(0x1e8, &[1]);
    let (sets, bad) = parse_sets("1f4:u32=1,44:f32=0.8,1e8:u8=0,2a8:u32=9");
    assert_eq!(bad.len(), 1);
    let mut w = f.watcher(Asked { dump: false, sets, notes: vec![] });
    assert_eq!(w.interval(secs(1.0)), Duration::from_millis(2));
    assert_eq!(w.interval(secs(61.0)), Duration::from_millis(100));
    let lines = w.step(secs(1.0));
    assert_eq!(
        lines[1..],
        [
            "nativ64-victory: settings set off=0x1f4 type=u32 old=3 new=1 write=1",
            "nativ64-victory: settings set off=0x044 type=f32 old=1 new=0.8 write=1",
            "nativ64-victory: settings set off=0x1e8 type=u8 old=1 new=0 write=1",
        ]
    );
    assert_eq!(f.word(0x1f4), 1);
    assert_eq!(f.word(0x44), 0.8f32.to_bits());
    // the byte alone: the rest of its word as it was (0x1e8's own number above the byte)
    assert_eq!(f.word(0x1e8), 0x100);
    // the word past the object, refused when the set was read, was not written
    assert_eq!(f.word(0x2a8), 0x2a8);
    // nothing to do: nothing said, nothing dumped without the dump switch
    assert!(w.step(secs(1.002)).is_empty());
    assert!(w.step(secs(10.0)).is_empty());
    // the title stores its settings again: written again, each time said at first
    for write in 2..=6u64 {
        f.put(0x1f4, &2u32.to_le_bytes());
        let lines = w.step(secs(10.0 + write as f64));
        assert_eq!(f.word(0x1f4), 1);
        if write <= 4 {
            assert_eq!(lines, [format!("nativ64-victory: settings set off=0x1f4 type=u32 old=2 new=1 write={write}")]);
        } else {
            assert!(lines.is_empty(), "write {write} is not said: {lines:?}");
        }
    }

    // with the dump on, the dump shows the value set, not the title's
    let mut f = Fake::new();
    f.put(0x1f4, &3u32.to_le_bytes());
    let (sets, _) = parse_sets("1f4:u32=1");
    let mut w = f.watcher(Asked { dump: true, sets, notes: vec![] });
    assert_eq!(w.step(secs(0.0)).len(), 2);
    let dump = w.step(secs(2.0));
    assert!(dump.contains(&"nativ64-victory: settings dump word n=1 off=0x1f4 size=4 data=1 hex=01000000 int=1 float=-".to_string()));
}

/// A field in memory the kernel will not write (read-only): refused and said once, no fault.
#[test]
fn a_field_that_cannot_be_written_is_refused_once() {
    let mut f = Fake::new();
    let page = 4096usize;
    let map = unsafe {
        libc::mmap(std::ptr::null_mut(), 2 * page, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
    };
    assert_ne!(map, libc::MAP_FAILED);
    unsafe { (map as *mut u64).write(f.vtable.as_ptr() as u64) };
    assert_eq!(unsafe { libc::mprotect(map, 2 * page, libc::PROT_READ) }, 0);
    f.root[1] = map as u64;
    let (sets, _) = parse_sets("1f4:u32=1");
    let mut w = f.watcher(Asked { dump: false, sets, notes: vec![] });
    let lines = w.step(secs(1.0));
    assert_eq!(lines.len(), 2);
    assert!(lines[1].starts_with("nativ64-victory: settings set off=0x1f4 type=u32 refused: the kernel would not write there (errno "), "{}", lines[1]);
    assert!(w.step(secs(2.0)).is_empty());
    assert_eq!(unsafe { ((map as u64 + OFFSET + 0x1f4) as *const u32).read() }, 0);
    unsafe { libc::munmap(map, 2 * page) };
}

/// Two dumps as the watcher writes them, through `scripts/session-2026-11-29/settings-diff.py`
/// itself: it names the words that differ and gives them back as a set this module reads.
/// Skipped (said) where there is no `python3`.
#[test]
fn the_script_reads_what_the_watcher_writes() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/session-2026-11-29/settings-diff.py");
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let mut paths = Vec::new();
    for (name, model, level, scale) in [("x", Model::SeriesX, 3u32, 1.0f32), ("s", Model::SeriesS, 1, 0.8)] {
        let mut f = Fake::new();
        f.put(0x1f4, &level.to_le_bytes());
        f.put(0x44, &scale.to_le_bytes());
        f.put(0x210, &30u32.to_le_bytes());
        f.put(0x10, &(0x7f00_0000u32 + level).to_le_bytes());
        let mut w = Watcher::new(Asked { dump: true, ..Asked::default() }, model, f.base(), f.size());
        let mut log = vec!["some other line of the run".to_string()];
        log.extend(w.step(secs(0.0)));
        log.extend(w.step(secs(3.0)));
        // a dump cut short by the end of the run, after the complete one
        f.put(0x1f4, &9u32.to_le_bytes());
        w.step(secs(4.0));
        let cut = w.step(secs(7.0));
        log.extend(cut[..40].iter().cloned());
        let path = dir.join(format!("settings-{name}.log"));
        std::fs::write(&path, log.join("\n") + "\n").unwrap();
        paths.push(path);
    }
    let out = match std::process::Command::new("python3").arg("-I").arg(script).args(&paths).output() {
        Ok(out) => out,
        Err(e) => {
            eprintln!("no python3 ({e}): the script was not run");
            return;
        }
    };
    let (text, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{text}\n{err}");
    assert!(text.contains("dump 1 of 2, console Series-X, 256 words, 3 s in"), "{text}");
    assert!(text.contains("dump 1 of 2, console Series-S, 256 words"), "{text}");
    assert!(text.contains("2 words differ in the settings' data:"), "{text}");
    assert!(text.contains("  +0x044  A 1 (0000803f)"), "{text}");
    assert!(text.contains("B 0.8 (cdcc4c3f)"), "{text}");
    assert!(text.contains("  +0x1f4  A 3 (03000000)"), "{text}");
    assert!(text.contains("1 words differ outside it"), "{text}");
    assert!(text.contains("  +0x010  A 2130706435 (0300007f)"), "{text}");
    assert!(err.contains("1 dump(s) cut short, left out"), "{err}");
    // the set string it offers is one this module takes whole
    let set = text.lines().find_map(|l| l.trim().strip_prefix("NATIV64_VICTORY_SETTINGS_SET=")).expect("a set string");
    assert_eq!(set, "44:f32=0.8,1f4:u32=1");
    let (sets, bad) = parse_sets(set);
    assert_eq!((sets.len(), bad.len()), (2, 0));
}

/// The title's executable: `NATIV64_TITLE_EXE`, else where this machine keeps it.
fn title_exe() -> Option<Vec<u8>> {
    let path = std::env::var_os("NATIV64_TITLE_EXE")
        .unwrap_or_else(|| "/path/to/game/title.exe".into());
    std::fs::read(path).ok()
}

/// The code the places are read from against the title's executable (version 1.0.2.1), and
/// the root pointer in data the file does not hold (the title fills it). Nothing is written,
/// nothing of the file is kept. Passes without the file.
#[test]
#[ignore = "reads the title's executable: cargo test -- --ignored"]
fn the_checked_code_is_the_titles() {
    let Some(data) = title_exe() else {
        eprintln!("no title executable: nothing compared");
        return;
    };
    let pe = nativ64_loader::Pe::parse(&data).unwrap();
    let at = |rva: u32, len: usize| -> Option<&[u8]> {
        let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size)?;
        let o = (s.raw_offset + rva - s.virtual_address) as usize;
        data.get(o..o + len)
    };
    for (rva, code) in settings::CODE {
        assert_eq!(at(rva, code.len()), Some(code), "+{rva:#x}");
    }
    assert!(settings::code_is_the_titles(at));
    assert!((ROOT as usize + 8) <= pe.size_of_image as usize);
    assert!(at(ROOT, 8).is_none(), "the root pointer is not in the file");
    // the graphics settings' vtable lies in the file's read-only data
    assert!(at(settings::CLASS, 16).is_some());
}
