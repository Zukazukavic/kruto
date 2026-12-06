//! The settings menu's Cheats page end to end, on an image shaped as the title's build (the
//! pattern of `hook_calls.rs`): the cheat input update (title+0x1BAE8A0) and its reader are
//! written as the title has them, each cheat function of the table with its first instructions
//! and then code of ours that writes which one ran into a cell and returns, the clock setter
//! likewise with the time it was given, and the title's cheat table with the functions'
//! addresses. The `cheats` set is placed, the menu is driven through the glue's key observer,
//! and the update is called as the title calls it each frame.
//!
//! Two of the table's cheats are left differing from it: the weather's is missing from the
//! title's cheat table, and the jetmax's first bytes differ. Both must be refused.
//!
//! The set, the cheats' queue and the menu are state of the process, so the tests take one lock.

mod common;

use std::sync::{Mutex, MutexGuard, OnceLock};

use common::HASH;
use larp_game::cheats::{self, Action, ITEMS};
use nativ64::image_patch::{Patch, PatchSet, Provider};
use nativ64_gpu::wsi::KeyEvent;
use nativ64_larp::hle::{cheats as hle_cheats, settings};
use nativ64_larp::{glue, hooks, loader};

/// Cells of ours in the image's last page (`.data`): the index of the cheat function that ran,
/// the hash its code had in rcx, the time the clock setter was given, the reader's calls.
const RAN: u32 = 0x0B06_C200;
const HASH_SEEN: u32 = RAN + 8;
const CLOCK_SEEN: u32 = RAN + 0x10;
const READS: u32 = RAN + 0x20;
/// The money path's cells: the item the transaction was given (hash, count), the inventory,
/// the transaction's vtable, source, other hash and the flags byte the add saw, the adds,
/// what was freed.
const ITEM_SEEN: u32 = RAN + 0x30;
const INV_SEEN: u32 = RAN + 0x38;
const VT_SEEN: u32 = RAN + 0x40;
const SRC_SEEN: u32 = RAN + 0x48;
const KIND_SEEN: u32 = RAN + 0x4C;
const FLAGS_SEEN: u32 = RAN + 0x50;
const ADDS: u32 = RAN + 0x54;
const FREED: u32 = RAN + 0x58;
/// The player ped (its handle at +0x9C), the inventory the title's lookup gives, the list the
/// transaction's listing allocates.
const PED: u32 = 0x0B06_C300;
const INVENTORY: u32 = 0x0B06_C400;
const LIST: u32 = 0x0B06_C410;

fn table() -> &'static cheats::Table {
    cheats::table(HASH).unwrap()
}

fn rel32(from_end: u32, to: u32) -> [u8; 4] {
    (to as i32).wrapping_sub(from_end as i32).to_le_bytes()
}

/// `mov dword [rip -> cell], value` placed at `at`.
fn store_imm(at: u32, cell: u32, value: u32) -> Vec<u8> {
    let mut c = vec![0xC7, 0x05];
    c.extend(rel32(at + 10, cell));
    c.extend(value.to_le_bytes());
    c
}

/// The code of the update, the reader, the cheat functions and the clock setter.
fn code() -> PatchSet {
    let t = table();
    let mut code: Vec<(u32, Vec<u8>)> = Vec::new();
    // the update: sub rsp, 28h; call reader; mov al, 1; add rsp, 28h; ret (the title's bytes)
    let update = t.tick.rva as u32 - 4;
    let mut u = vec![0x48, 0x83, 0xEC, 0x28];
    u.extend(t.tick.bytes);
    u.extend([0xB0, 0x01, 0x48, 0x83, 0xC4, 0x28, 0xC3]);
    code.push((update, u));
    // the reader: lock inc dword [READS]; ret
    let r = t.reader as u32;
    let mut c = vec![0xF0, 0xFF, 0x05];
    c.extend(rel32(r + 7, READS));
    c.push(0xC3);
    code.push((r, c));
    // what cheat 6's entry calls (title+0x30119A0, the frame marked as cheated): ret
    code.push((0x0301_19A0, vec![0xC3]));
    for f in t.cheats {
        let rva = f.rva as u32;
        let mut entry = f.entry.to_vec();
        if f.index == 10 {
            // jetmax: not the title's code
            *entry.last_mut().unwrap() ^= 0xFF;
        }
        match f.index {
            // a jump to the body: the body at its target writes the index and returns
            3 | 4 => {
                code.push((rva, entry));
                let target = rva + 5 + u32::from_le_bytes(f.entry[1..5].try_into().unwrap());
                let mut b = store_imm(target, RAN, f.index as u32);
                b.push(0xC3);
                code.push((target, b));
            }
            _ => {
                let mut c = entry;
                let mut at = rva + c.len() as u32;
                let s = store_imm(at, RAN, f.index as u32);
                at += s.len() as u32;
                c.extend(s);
                if c[4..6] == [0x48, 0xB9] {
                    // mov [HASH_SEEN], rcx: the model's hash the entry loaded
                    c.extend([0x48, 0x89, 0x0D]);
                    c.extend(rel32(at + 7, HASH_SEEN));
                }
                // the prologue undone
                if f.index == 2 {
                    c.extend([0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3]);
                } else {
                    c.extend([0x48, 0x83, 0xC4, 0x28, 0xC3]);
                }
                code.push((rva, c));
            }
        }
    }
    // the clock setter: its entry (five pushes, sub rsp, 30h; mov esi, r8d), then
    // mov [CLOCK_SEEN], ecx; mov [+4], edx; mov [+8], esi; add rsp, 30h; the pops; ret
    let cf = t.clock_forward as u32;
    let mut c = t.clock_forward_entry.to_vec();
    for (op, off) in [(0x0Du8, 0u32), (0x15, 4), (0x35, 8)] {
        let at = cf + c.len() as u32;
        c.extend([0x89, op]);
        c.extend(rel32(at + 6, CLOCK_SEEN + off));
    }
    c.extend([0x48, 0x83, 0xC4, 0x30, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5E, 0xC3]);
    code.push((cf, c));
    code.extend(money_code());
    PatchSet {
        name: "cheat code".into(),
        patches: code.into_iter().map(|(rva, c)| Patch::new(format!("code at +{rva:#x}"), rva, &vec![0; c.len()], &c)).collect(),
    }
}

/// The money path: each function with its first instructions and then code that records what
/// it was given; the title's money reward's code (the evidence) as the title has it.
fn money_code() -> Vec<(u32, Vec<u8>)> {
    let m = table().money.unwrap();
    let mut code: Vec<(u32, Vec<u8>)> = m.evidence.iter().map(|&(rva, b)| (rva as u32, b.to_vec())).collect();
    // `mov [rip -> cell], <reg>` (`op` the instruction's bytes before the displacement)
    let store = |c: &mut Vec<u8>, at: u32, op: &[u8], cell: u32| {
        c.extend(op);
        let end = at + c.len() as u32 + 4;
        c.extend(rel32(end, cell));
    };
    const POPS: [u8; 10] = [0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5F, 0x5E, 0x41, 0x5E, 0xC3];
    // is_player: its entry (and ecx, 0x1FFFF; cmp ecx, 0x1FFFF) | setne al; ret: a player
    // unless the handle is the invalid one
    let mut c = m.is_player.entry.to_vec();
    c.extend([0x0F, 0x95, 0xC0, 0xC3]);
    code.push((m.is_player.rva as u32, c));
    // inventory_of: sub rsp, 28h; call +0x20 | add rsp, 28h; ret, and at the call's target
    // lea rax, [INVENTORY]; ret
    let r = m.inventory_of.rva as u32;
    let mut c = m.inventory_of.entry.to_vec();
    c.extend([0x48, 0x83, 0xC4, 0x28, 0xC3]);
    code.push((r, c));
    let target = r + 9 + u32::from_le_bytes(m.inventory_of.entry[5..9].try_into().unwrap());
    let mut c = vec![0x48, 0x8D, 0x05];
    c.extend(rel32(target + 7, INVENTORY));
    c.push(0xC3);
    code.push((target, c));
    // list_item: its entry | the item's hash and count kept, a list of the title's at +0x28
    let r = m.list_item.rva as u32;
    let mut c = m.list_item.entry.to_vec();
    c.extend([0x8B, 0x02]); // mov eax, [rdx]
    store(&mut c, r, &[0x89, 0x05], ITEM_SEEN);
    c.extend([0x8B, 0x42, 0x04]); // mov eax, [rdx + 4]
    store(&mut c, r, &[0x89, 0x05], ITEM_SEEN + 4);
    store(&mut c, r, &[0x48, 0x8D, 0x05], LIST); // lea rax, [LIST]
    c.extend([0x48, 0x89, 0x41, 0x28]); // mov [rcx + 0x28], rax
    c.extend(POPS);
    code.push((r, c));
    // add: its entry | the inventory, the transaction's vtable, source and other hash, the
    // flags byte kept, one add counted
    let r = m.add.rva as u32;
    let mut c = m.add.entry.to_vec();
    store(&mut c, r, &[0x48, 0x89, 0x0D], INV_SEEN);
    c.extend([0x49, 0x8B, 0x00]); // mov rax, [r8]
    store(&mut c, r, &[0x48, 0x89, 0x05], VT_SEEN);
    c.extend([0x41, 0x8B, 0x40, 0x10]); // mov eax, [r8 + 0x10]
    store(&mut c, r, &[0x89, 0x05], SRC_SEEN);
    c.extend([0x41, 0x8B, 0x40, 0x18]); // mov eax, [r8 + 0x18]
    store(&mut c, r, &[0x89, 0x05], KIND_SEEN);
    c.extend([0x41, 0x0F, 0xB6, 0x01]); // movzx eax, byte [r9]
    store(&mut c, r, &[0x89, 0x05], FLAGS_SEEN);
    store(&mut c, r, &[0xF0, 0xFF, 0x05], ADDS); // lock inc dword [ADDS]
    c.extend(POPS);
    code.push((r, c));
    // free: jmp +0x20 | at its target, mov [FREED], rcx; ret
    let r = m.free.rva as u32;
    code.push((r, m.free.entry.to_vec()));
    let target = r + 5 + u32::from_le_bytes(m.free.entry[1..5].try_into().unwrap());
    let mut c = Vec::new();
    store(&mut c, target, &[0x48, 0x89, 0x0D], FREED);
    c.push(0xC3);
    code.push((target, c));
    code
}

/// The title's cheat table: each function's address (not the weather's).
fn dispatch(base: u64) -> PatchSet {
    let t = table();
    PatchSet {
        name: "cheat table".into(),
        patches: t
            .cheats
            .iter()
            .filter(|f| f.index != 6)
            .map(|f| {
                let at = (t.dispatch + 8 * f.index) as u32;
                Patch::new(format!("slot {}", f.index), at, &[0; 8], &(base + f.rva as u64).to_le_bytes())
            })
            .collect(),
    }
}

/// The image, loaded once with the `cheats` set placed: its base.
fn image() -> u64 {
    static IMAGE: OnceLock<u64> = OnceLock::new();
    *IMAGE.get_or_init(|| {
        let img = common::load(
            &common::title_shaped(),
            Provider::new(|p| {
                p.apply(&code()).unwrap();
                let base = p.base();
                p.apply(&dispatch(base)).unwrap();
                loader::take_tally();
                // the host's switch (NATIV64_CHEATS=1 does this in `hooks::install`)
                hle_cheats::switch_on();
                loader::with_patcher(p, || hooks::cheats(HASH, base as usize));
                let t = loader::take_tally();
                assert_eq!((t.detours, t.replaced, t.patches, t.refused), (0, 0, 1, 0));
            }),
        );
        let base = img.base();
        // the image stays mapped for the process: its code is called after this
        std::mem::forget(img);
        // a player: a ped whose handle (+0x9C) is 5
        unsafe { ((base + table().player as u64) as *mut u64).write_volatile(base + u64::from(PED)) };
        unsafe { ((base + u64::from(PED) + 0x9C) as *mut u32).write_volatile(5) };
        base
    })
}

fn cell<T>(rva: u32) -> *mut T {
    (image() + u64::from(rva)) as *mut T
}

/// The title's frame: the update called as the title calls it.
fn frame() {
    let f: extern "win64" fn() -> u8 = unsafe { std::mem::transmute(image() + table().tick.rva as u64 - 4) };
    assert_eq!(f(), 1);
}

fn ran() -> u32 {
    unsafe { cell::<u32>(RAN).read_volatile() }
}

fn forget_ran() {
    unsafe { cell::<u32>(RAN).write_volatile(u32::MAX) };
}

fn item(key: &str) -> usize {
    ITEMS.iter().position(|i| i.key == key).unwrap()
}

fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    image();
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn a_picked_cheat_runs_once_at_the_next_update_and_nothing_runs_unpicked() {
    let _l = lock();
    let reads = || unsafe { cell::<u32>(READS).read_volatile() };
    forget_ran();
    let before = reads();
    // no pick: the reader runs, nothing else
    frame();
    frame();
    assert_eq!(reads(), before + 2);
    assert_eq!(ran(), u32::MAX);
    // with no player (the title's menus, a load) a title cheat picked is dropped
    let player = cell::<u64>(table().player as u32);
    let runs = hle_cheats::runs();
    let ped = unsafe { player.read_volatile() };
    unsafe { player.write_volatile(0) };
    hle_cheats::request(item("comet")).unwrap();
    frame();
    assert_eq!((ran(), hle_cheats::runs()), (u32::MAX, runs));
    unsafe { player.write_volatile(ped) };
    frame();
    assert_eq!(ran(), u32::MAX, "dropped, not kept for later");
    // the health cheat, once
    hle_cheats::request(item("health")).unwrap();
    assert_eq!(ran(), u32::MAX, "not before the title's update");
    frame();
    assert_eq!((ran(), reads()), (2, before + 5));
    forget_ran();
    frame();
    assert_eq!(ran(), u32::MAX, "once");
    assert_eq!(hle_cheats::runs(), runs + 1);
    // two picks: one per update, in order
    hle_cheats::request(item("wanted_up")).unwrap();
    hle_cheats::request(item("wanted_down")).unwrap();
    frame();
    assert_eq!(ran(), 3);
    frame();
    assert_eq!(ran(), 4);
    // a vehicle: the function of its index, with the model's hash
    for (key, index, hash) in [("comet", 11, 0xC39F_87F8_ECBD_A3FBu64), ("annihilator", 12, 0x1D27_91CE_E56C_976B), ("sanchez", 15, 0x10D3_23D5_55AC_74DB), ("fbi", 9, 0x4E86_41A5_68EE_2D15)] {
        hle_cheats::request(item(key)).unwrap();
        frame();
        assert_eq!(ran(), index, "{key}");
        assert_eq!(unsafe { cell::<u64>(HASH_SEEN).read_volatile() }, hash, "{key}");
    }
}

#[test]
fn the_clock_items_give_the_titles_setter_the_time_forward() {
    let _l = lock();
    let clock = cell::<[i32; 3]>(table().clock as u32);
    let seen = || unsafe { cell::<[i32; 3]>(CLOCK_SEEN).read_volatile() };
    unsafe { clock.write_volatile([23, 15, 7]) };
    hle_cheats::request(item("hour")).unwrap();
    frame();
    assert_eq!(seen(), [0, 15, 7]);
    for (key, at) in [("morning", 6), ("noon", 12), ("evening", 18), ("midnight", 0)] {
        hle_cheats::request(item(key)).unwrap();
        frame();
        assert_eq!(seen(), [at, 0, 0], "{key}");
        assert!(matches!(ITEMS[item(key)].action, Action::ClockTo(_)));
    }
}

#[test]
fn cheats_whose_code_differs_are_refused_and_picks_do_not_pile_up() {
    let _l = lock();
    for (i, it) in ITEMS.iter().enumerate() {
        let want = if ["weather", "jetmax"].contains(&it.key) { Err(hle_cheats::Refusal::Unavailable) } else { Ok(()) };
        assert_eq!(hle_cheats::available(i), want, "{}", it.key);
    }
    forget_ran();
    assert_eq!(hle_cheats::request(item("weather")), Err(hle_cheats::Refusal::Unavailable));
    frame();
    assert_eq!(ran(), u32::MAX);
    for _ in 0..cheats::Queue::LIMIT {
        hle_cheats::request(item("wanted_up")).unwrap();
    }
    assert_eq!(hle_cheats::request(item("wanted_up")), Err(hle_cheats::Refusal::Busy));
    for _ in 0..cheats::Queue::LIMIT {
        forget_ran();
        frame();
        assert_eq!(ran(), 3);
    }
    forget_ran();
    frame();
    assert_eq!(ran(), u32::MAX);
}

/// A key pressed and let go in the title's window.
fn press(code: u32) {
    glue::on_key(KeyEvent::Key { code, down: true });
    glue::on_key(KeyEvent::Key { code, down: false });
}

fn text() -> String {
    settings::menu_text().expect("the menu is open").join("\n")
}

#[test]
fn f10_opens_the_menu_and_enter_on_the_cheats_page_queues_the_row_picked() {
    let _l = lock();
    let dir = std::env::temp_dir().join(format!("nativ64-larp-cheats-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    settings::load(dir.join("larp-settings.ini"));
    glue::on_key(KeyEvent::Focus(true));
    assert!(!settings::is_open());
    // Enter and the arrows do nothing while it is closed
    press(28);
    assert!(!settings::is_open() && settings::menu_text().is_none());
    press(68);
    assert!(settings::is_open());
    // Tab twice: Picture, Untested, Cheats
    press(15);
    press(15);
    let t = text();
    assert!(t.contains("[Cheats]"), "{t}");
    assert!(t.contains("Restore health  run once"), "{t}");
    assert!(t.contains("Next weather  not available"), "{t}");
    // Down three times is the weather: refused, nothing queued
    forget_ran();
    for _ in 0..3 {
        press(108);
    }
    press(28);
    let t = text();
    assert!(t.contains(hle_cheats::Refusal::Unavailable.text()), "{t}");
    // Up once is "Wanted level -1"; keypad Enter picks it
    press(103);
    press(96);
    let t = text();
    assert!(t.contains("Wanted level -1: runs at the title's next update."), "{t}");
    assert_eq!(ran(), u32::MAX, "not before the title's update");
    frame();
    assert_eq!(ran(), 4);
    // Escape closes it; Page Down is a page key, not a pick, once open again
    press(1);
    assert!(!settings::is_open());
    press(68);
    assert!(text().contains("[Cheats]"), "the page stays where it was");
    forget_ran();
    press(109);
    let picture = format!("[{}]", larp_core::i18n::text("menu.page.picture"));
    assert!(text().contains(&picture), "{}", text());
    press(68);
    assert!(!settings::is_open());
    frame();
    assert_eq!(ran(), u32::MAX);
    // a focus loss lets every key go: a key down then up after it is no new press
    glue::on_key(KeyEvent::Key { code: 68, down: true });
    glue::on_key(KeyEvent::Focus(false));
    assert!(settings::is_open());
    press(68);
    assert!(!settings::is_open());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The table against the title's executable (version 1.0.2.1): the update's call of its reader,
/// each cheat function's first bytes and its slot in the title's cheat table (an address at the
/// image's preferred base), and the clock setter's first bytes. Nothing is written, nothing of
/// the file is kept. Passes without the file.
#[test]
#[ignore = "reads the title's executable: cargo test -- --ignored"]
fn the_table_is_the_titles() {
    let path = std::env::var_os("NATIV64_TITLE_EXE").unwrap_or_else(|| "/path/to/game/title.exe".into());
    let Ok(data) = std::fs::read(path) else {
        eprintln!("no title executable: nothing compared");
        return;
    };
    let pe = nativ64_loader::Pe::parse(&data).unwrap();
    assert_eq!(pe.size_of_image, common::BUILD.1);
    let at = |rva: usize, len: usize| -> &[u8] {
        let rva = rva as u32;
        let s = pe.sections.iter().find(|s| rva >= s.virtual_address && rva + len as u32 <= s.virtual_address + s.raw_size).unwrap();
        let o = (s.raw_offset + rva - s.virtual_address) as usize;
        &data[o..o + len]
    };
    const PREFERRED: u64 = 0x1_4000_0000;
    let t = table();
    assert_eq!(at(t.tick.rva, 5), t.tick.bytes);
    for f in t.cheats {
        assert_eq!(at(f.rva, f.entry.len()), f.entry, "cheat {}", f.index);
        let slot = u64::from_le_bytes(at(t.dispatch + 8 * f.index, 8).try_into().unwrap());
        assert_eq!(slot, PREFERRED + f.rva as u64, "cheat {}'s slot", f.index);
    }
    assert_eq!(at(t.clock_forward, t.clock_forward_entry.len()), t.clock_forward_entry);
    let m = t.money.unwrap();
    for c in [m.is_player, m.inventory_of, m.list_item, m.add, m.free] {
        assert_eq!(at(c.rva, c.entry.len()), c.entry, "money call at +{:#x}", c.rva);
    }
    for &(rva, bytes) in m.evidence {
        assert_eq!(at(rva, bytes.len()), bytes, "money reward at +{rva:#x}");
    }
    // the money item's hash is in the image only in the two money rewards' code
    let item = m.item.to_le_bytes();
    assert_eq!(data.windows(4).filter(|w| *w == item).count(), 2);
}

#[test]
fn money_goes_through_the_titles_money_pickup_path_once_per_pick() {
    let _l = lock();
    let m = table().money.unwrap();
    let adds = || unsafe { cell::<u32>(ADDS).read_volatile() };
    let before = adds();
    for key in ["cash_10k", "cash_1m"] {
        assert_eq!(hle_cheats::available(item(key)), Ok(()), "{key}");
    }
    frame();
    assert_eq!(adds(), before, "nothing unpicked");
    for (key, dollars) in [("cash_10k", 10_000f32), ("cash_1m", 1_000_000f32)] {
        unsafe { cell::<u64>(FREED).write_volatile(0) };
        hle_cheats::request(item(key)).unwrap();
        assert_eq!(adds(), before + u32::from(key == "cash_1m"), "not before the title's update");
        frame();
        let base = image();
        let seen = unsafe { cell::<[u32; 2]>(ITEM_SEEN).read_volatile() };
        assert_eq!(seen, [m.item, dollars.to_bits()], "{key}");
        assert_eq!(unsafe { cell::<u64>(INV_SEEN).read_volatile() }, base + u64::from(INVENTORY));
        assert_eq!(unsafe { cell::<u64>(VT_SEEN).read_volatile() }, base + m.transaction_vtable as u64);
        assert_eq!(unsafe { cell::<u32>(SRC_SEEN).read_volatile() }, m.source);
        assert_eq!(unsafe { cell::<u32>(KIND_SEEN).read_volatile() }, m.kind);
        assert_eq!(unsafe { cell::<u32>(FLAGS_SEEN).read_volatile() }, 0);
        assert_eq!(unsafe { cell::<u64>(FREED).read_volatile() }, base + u64::from(LIST), "the list freed");
    }
    assert_eq!(adds(), before + 2);
    // a ped whose handle is not a player's: nothing added
    let handle = cell::<u32>(PED + 0x9C);
    unsafe { handle.write_volatile(0x1FFFF) };
    hle_cheats::request(item("cash_10k")).unwrap();
    frame();
    assert_eq!(adds(), before + 2);
    unsafe { handle.write_volatile(5) };
    // no player: dropped
    let player = cell::<u64>(table().player as u32);
    let ped = unsafe { player.read_volatile() };
    unsafe { player.write_volatile(0) };
    hle_cheats::request(item("cash_1m")).unwrap();
    frame();
    unsafe { player.write_volatile(ped) };
    frame();
    assert_eq!(adds(), before + 2);
}
