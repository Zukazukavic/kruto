use super::*;
use larp_game::cheats::script::{HANDLERS, Native};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::SeqCst};

static FRAME: AtomicU32 = AtomicU32::new(0);
static THREAD: AtomicI32 = AtomicI32::new(7);
static REENTER: AtomicBool = AtomicBool::new(false);
static CALLS: Mutex<Vec<(Native, Vec<u64>)>> = Mutex::new(Vec::new());
static REPLACE_DURING_COORDS: AtomicBool = AtomicBool::new(false);
static REPLACE_AFTER_FIXED: AtomicBool = AtomicBool::new(false);
static EXIT_AFTER_SET_COORDS: AtomicBool = AtomicBool::new(false);
static EXIT_DURING_COLLISION: AtomicBool = AtomicBool::new(false);
static IN_CAR: AtomicBool = AtomicBool::new(false);
static CASH_STAGE: AtomicU32 = AtomicU32::new(0);
static QUANTITY: AtomicU32 = AtomicU32::new(0);
static GROUND: AtomicBool = AtomicBool::new(false);
static ALTITUDE: AtomicU32 = AtomicU32::new(0);
const CAR: [u64; 2] = [0, 0xabcdef0123456789];
const PED_REF: [u64; 2] = [0x1234, 0x5678];

#[repr(C)]
struct Context { args: *mut u64, ret: *mut u64, argc: i32, retc: i32 }

fn replace_player() {
    let slot = cell::<u32>(PED + table().player_handle_at as u32);
    unsafe { slot.write_volatile(slot.read_volatile() ^ (1 << 22)); }
}

extern "win64" fn fake(ctx: &mut Context, index: usize) {
    let n = HANDLERS[index].native;
    if n != Native::Ped {
        assert_eq!(ctx.argc as usize, HANDLERS[index].argc);
        assert_eq!(ctx.retc, if matches!(n, Native::Frame | Native::Thread) { 1 } else { 4 });
        assert_eq!(ctx.args as usize % 16, 0);
        assert_eq!(ctx.ret as usize % 16, 0);
    }
    let args = unsafe { std::slice::from_raw_parts(ctx.args, ctx.argc.max(0) as usize) };
    CALLS.lock().unwrap().push((n, args.to_vec()));
    match n {
        Native::Frame => {
            if REENTER.swap(false, SeqCst) { invoke(0); }
            unsafe { ctx.ret.write(FRAME.load(SeqCst) as u64) };
        }
        Native::Thread => unsafe { ctx.ret.write(THREAD.load(SeqCst) as u64) },
        Native::Ped => unsafe { ctx.ret.cast::<[u64; 2]>().write_unaligned(PED_REF) },
        Native::Vehicle => unsafe { ctx.ret.cast::<[u64; 2]>().write(if IN_CAR.load(SeqCst) { CAR } else { [0; 2] }) },
        Native::Inventory => {
            assert_eq!(args, PED_REF);
            unsafe { ctx.ret.write(if CASH_STAGE.load(SeqCst) == 1 { u64::MAX } else { 42 }) };
        }
        Native::Guid => {
            assert_eq!((args[0],args[2],args[3]), (42,0x7c407083,0xf8248dc6));
            assert_ne!(args[1],args[4]);
            for i in [1,4] {
                assert_eq!(args[i] % 16, 0);
                assert_eq!(unsafe { *(args[i] as *const [u64;8]) }, [0;8]);
            }
            unsafe { (args[4] as *mut u64).write(87); ctx.ret.write(u64::from(CASH_STAGE.load(SeqCst) != 2)); }
        }
        Native::Item => {
            assert_eq!((args[0],args[3]), (42,0)); assert_eq!(unsafe { *(args[1] as *const u64) }, 87);
            assert_eq!(args[2] % 16, 0);
            let buf = unsafe { &mut *(args[2] as *mut [u64;16]) }; assert_eq!(*buf, [0;16]);
            buf[6] = 0xdead_beef_0000_0000 | u64::from(QUANTITY.load(SeqCst));
            unsafe { ctx.ret.write(u64::from(CASH_STAGE.load(SeqCst) != 3)); }
        }
        Native::WaypointCoords => unsafe { ctx.ret.cast::<[f32; 4]>().write([17., 25., f32::from_bits(ALTITUDE.load(SeqCst)), 0.]) },
        Native::Ground => {
            assert_eq!(args[0], u64::from(17f32.to_bits()) | (u64::from(25f32.to_bits()) << 32));
            assert_eq!(args[1], u64::from(1000f32.to_bits()));
            assert_ne!(args[2], args[3]);
            for &ptr in &args[2..] {
                assert_eq!(ptr % 16, 0); let buf = unsafe { &mut *(ptr as *mut [f32;4]) };
                assert_eq!(*buf, [0.;4]); buf[0] = 77.;
            }
            unsafe { ctx.ret.write(u64::from(GROUND.load(SeqCst))) };
        }
        Native::WaypointActive | Native::Exists | Native::Loaded => unsafe { ctx.ret.write(1) },
        Native::Coords => unsafe {
            if REPLACE_DURING_COORDS.swap(false, SeqCst) {
                replace_player();
            }
            ctx.ret.cast::<[f32; 4]>().write([3.5, 4.5, 5.5, 0.0]);
        },
        Native::Heading => unsafe { ctx.ret.write(1.25f32.to_bits().into()) },
        Native::SetCoords if EXIT_AFTER_SET_COORDS.swap(false, SeqCst) => IN_CAR.store(false, SeqCst),
        Native::Collision if EXIT_DURING_COLLISION.swap(false, SeqCst) => IN_CAR.store(false, SeqCst),
        Native::Fixed if REPLACE_AFTER_FIXED.swap(false, SeqCst) => replace_player(),
        Native::Collision | Native::SetCoords | Native::SetHeading => (),
        Native::Fixed | Native::Engine | Native::Body | Native::Tank | Native::Dirt => (),
    }
}

/// Retain the checked prefix (including its stack adjustment). Tail-call
/// the fake Win64 handler after undoing those pushes. No guest code copied.
pub(super) fn seed(code: &mut Vec<(u32, Vec<u8>)>) {
    for (i, b) in HANDLERS.iter().enumerate() {
        let at = b.entry as u32;
        let hot = at + b.prefix.len() as u32;
        let stub = 0x10000 + 64 * i as u32;
        let mut tail = vec![0xe9]; tail.extend(rel32(hot + 5, stub));
        code.push((hot, tail));
        if b.native == Native::Ped {
            let cold = hot + u32::from(*b.prefix.last().unwrap());
            code.push((cold, vec![0xeb, (hot as i32 - cold as i32 - 2) as u8]));
        }
        let pushes = b.prefix.iter().position(|&x| x == 0x48).unwrap();
        let mut c = vec![0x48, 0x83, 0xc4, b.prefix[pushes + 3]];
        c.extend(b.prefix[..pushes].iter().rev().map(|x| x + 8)); // pop in reverse order
        c.push(0xba); c.extend((i as u32).to_le_bytes());
        c.extend([0x48, 0xb8]); c.extend((fake as *const () as usize).to_le_bytes()); c.extend([0xff, 0xe0]);
        code.push((stub, c));
        let mut id = vec![0x48, 0xb9]; id.extend(b.id.to_le_bytes());
        for (r, bytes) in [(at, b.prefix.to_vec()), (at + b.id_offset as u32 - 2, id)] {
            if let Some((_, existing)) = code.iter().find(|(a, _)| *a == r) {
                assert!(existing.starts_with(&bytes));
            } else { code.push((r, bytes)); }
        }
        let mut bounds = at.to_le_bytes().to_vec(); bounds.extend(b.end.to_le_bytes());
        code.push((b.pdata as u32, bounds));
    }
}

fn invoke(argc: i32) {
    let mut args = [0; 9]; let mut out = [0; 4];
    let mut ctx = Context { args: args.as_mut_ptr(), ret: out.as_mut_ptr(), argc, retc: 4 };
    let f: extern "win64" fn(&mut Context) = unsafe { std::mem::transmute(image() + HANDLERS[0].entry as u64) };
    f(&mut ctx);
    assert_eq!(&out[..2], &PED_REF);
    assert_eq!((ctx.args, ctx.ret, ctx.argc, ctx.retc), (args.as_mut_ptr(), out.as_mut_ptr(), argc, 4));
}

#[test]
fn forwards_negative_argc_and_reentry_without_another_tick() {
    let _l = lock(); CALLS.lock().unwrap().clear();
    invoke(-1);
    REENTER.store(true, SeqCst); invoke(0);
    let calls = std::mem::take(&mut *CALLS.lock().unwrap());
    assert_eq!(calls.into_iter().map(|c| c.0).collect::<Vec<_>>(),
        [Native::Ped, Native::Frame, Native::Ped, Native::Thread, Native::Ped]);
}

fn next_frame() { FRAME.fetch_add(1, SeqCst); invoke(0); }
fn elect() {
    FRAME.store(1, SeqCst); invoke(0);
    for _ in 0..60 { next_frame(); }
    CALLS.lock().unwrap().clear();
}
fn calls(n: Native) -> Vec<Vec<u64>> {
    CALLS.lock().unwrap().iter().filter(|(native,_)| *native == n).map(|(_,args)| args.clone()).collect()
}
fn bookmarks(name: &str) -> std::path::PathBuf {
    bookmarks_with(name, "next=10\n9=1,2,-45.5\n")
}
fn bookmarks_with(name: &str, contents: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cheats-bookmarks.ini"), contents).unwrap();
    settings::load(dir.join("settings.ini"));
    press(68); press(105); press(103); press(28);
    assert!(text().contains("Save current position"));
    dir
}

#[test]
fn saves_vehicle_and_teleports_once_across_workers_preserving_saved_z() {
    let _l = lock(); elect();
    IN_CAR.store(true, SeqCst);
    let dir = bookmarks("script-bookmark");
    press(28); frame(); // the legacy reader must not pop Save
    assert!(calls(Native::Coords).is_empty());
    std::thread::spawn(next_frame).join().unwrap();
    assert_eq!(calls(Native::Coords), [vec![CAR[0],CAR[1],0]]);
    assert!(std::fs::read_to_string(dir.join("cheats-bookmarks.ini")).unwrap().contains("10=3.5e0,4.5e0,5.5e0,1.25e0"));
    for _ in 0..3 { press(108); }
    press(28); std::thread::spawn(|| invoke(0)).join().unwrap();
    assert!(calls(Native::SetCoords).is_empty(), "another worker in the same frame");
    next_frame();
    let xy = u64::from(1f32.to_bits()) | (u64::from(2f32.to_bits()) << 32);
    assert_eq!(calls(Native::Collision), [vec![xy,u64::from((-45.5f32).to_bits())]]);
    assert_eq!(calls(Native::SetCoords), [vec![CAR[0],CAR[1],xy,(-45.5f32).to_bits().into(),0,0,0,0,(-1f32).to_bits().into()]]);
    assert!(calls(Native::SetHeading).is_empty()); // optional field absent
    press(103); press(28); next_frame(); // undo, includes captured heading
    assert_eq!(calls(Native::SetHeading), [vec![CAR[0],CAR[1],1.25f32.to_bits().into()]]);
    IN_CAR.store(false, SeqCst); next_frame();
    assert!(text().contains("mover changed")); assert_eq!(calls(Native::SetCoords).len(), 2);
    press(108); press(108); // delete #9; #10 is the just-sampled position
    let path = dir.join("cheats-bookmarks.ini"); let both = std::fs::read_to_string(&path).unwrap();
    press(28); press(1); assert_eq!(std::fs::read_to_string(&path).unwrap(), both);
    press(28); press(28);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "next=11\n10=3.5e0,4.5e0,5.5e0,1.25e0\n");
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn waypoint_probes_once_per_due_frame_and_expires_before_another_probe() {
    let _l = lock(); elect();
    let dir = bookmarks("script-waypoint"); press(108);
    for (ground, z) in [(true,12f32), (false,12.), (false,0.)] {
        CALLS.lock().unwrap().clear();
        GROUND.store(ground, SeqCst); ALTITUDE.store(z.to_bits(), SeqCst);
        press(28); next_frame();
        assert_eq!(calls(Native::WaypointCoords).len(), 1);
        assert_eq!(calls(Native::Ground).len(), 1);
        let first = calls(Native::SetCoords);
        assert_eq!(first.len(), 1); assert_eq!(first[0][3], u64::from(if ground {78f32} else {800f32}.to_bits()));
        if ground { assert!(text().contains("waypoint ground")); continue; }
        invoke(0); // another invocation on the same frame cannot advance
        std::thread::sleep(std::time::Duration::from_millis(4050));
        next_frame();
        let moves = calls(Native::SetCoords);
        if z > 1. {
            assert_eq!(moves.len(), 2); assert_eq!(moves[1][3], u64::from((z+1.).to_bits()));
            assert!(text().contains("used waypoint height"));
        } else { assert_eq!(moves.len(), 1); assert!(text().contains("no final placement")); }
        assert_eq!(calls(Native::Ground).len(), 1);
        assert_eq!(calls(Native::WaypointCoords).len(), 1);
    }
    // Continuing a job after the session creation hook is forbidden, even
    // when the new world republishes the same ped and script ID.
    press(28); next_frame();
    let count = calls(Native::SetCoords).len();
    let phases = larp_game::hooks::hooks(HASH).unwrap().render_phases_create.unwrap();
    let restart: extern "win64" fn() -> u64 = unsafe { std::mem::transmute(image()+phases.rva as u64) };
    restart(); frame(); for _ in 0..62 { next_frame(); }
    assert_eq!(calls(Native::SetCoords).len(), count);
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn one_inventory_sample_per_cash_pick_distinguishes_failure_from_zero() {
    let _l = lock(); elect();
    let dir = std::env::temp_dir().join(format!("cash-display-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap(); settings::load(dir.join("settings.ini"));
    press(68); press(105); for _ in 0..item("pocket_cash") { press(108); }
    for (stage, quantity, expected) in [(1,0,"n/a"), (2,0,"n/a"), (3,0,"n/a"), (0,0,"$0"), (0,u32::MAX,"$4294967295")] {
        CALLS.lock().unwrap().clear(); CASH_STAGE.store(stage, SeqCst); QUANTITY.store(quantity, SeqCst);
        press(28); frame(); assert!(calls(Native::Inventory).is_empty());
        next_frame(); next_frame();
        assert_eq!(calls(Native::Inventory).len(), 1);
        assert_eq!(calls(Native::Guid).len(), usize::from(stage != 1));
        assert_eq!(calls(Native::Item).len(), usize::from(stage != 1 && stage != 2));
        assert!(text().contains(&format!("Cash: {expected}")));
    }
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn instant_repair_calls_five_setters_in_order_only_in_a_vehicle() {
    let _l = lock(); elect();
    let dir = std::env::temp_dir().join(format!("script-repair-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap(); settings::load(dir.join("settings.ini"));
    press(68); press(105); for _ in 0..item("repair_vehicle") { press(108); }
    let setters = [Native::Fixed, Native::Engine, Native::Body, Native::Tank, Native::Dirt];
    for seated in [false,true] {
        CALLS.lock().unwrap().clear(); IN_CAR.store(seated, SeqCst);
        press(28); frame(); assert!(calls(Native::Vehicle).is_empty());
        next_frame(); next_frame();
        assert_eq!(calls(Native::Vehicle), vec![vec![PED_REF[0], PED_REF[1], 0]; if seated { 6 } else { 1 }]);
        let order: Vec<_> = CALLS.lock().unwrap().iter().filter_map(|(n,_)| setters.contains(n).then_some(*n)).collect();
        if seated {
            assert_eq!(order, setters); assert_eq!(calls(Native::Fixed), [CAR.to_vec()]);
            for n in [Native::Engine, Native::Body, Native::Tank] { assert_eq!(calls(n), [vec![CAR[0],CAR[1],1000f32.to_bits().into()]]); }
            assert_eq!(calls(Native::Dirt), [vec![CAR[0],CAR[1],0]]);
            assert!(text().contains("Vehicle repaired."));
        } else { assert!(order.is_empty()); assert!(text().contains("Get in a vehicle first")); }
    }
    IN_CAR.store(false, SeqCst); press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_replaced_player_cannot_publish_a_stale_bookmark() {
    let _l = lock(); elect();
    let dir = bookmarks("script-stale"); let path = dir.join("cheats-bookmarks.ini");
    let saved = std::fs::read(&path).unwrap();
    let handle = cell::<u32>(PED + table().player_handle_at as u32); let before = unsafe { handle.read_volatile() };
    press(28); REPLACE_DURING_COORDS.store(true, SeqCst); next_frame();
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(hle_cheats::request(item("bookmarks")), Err(hle_cheats::Refusal::WorldChanged));
    unsafe { handle.write_volatile(before) }; frame();
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn script_loss_discards_pending_picks_but_not_completed_undo_points() {
    let _l = lock(); elect();
    let dir = bookmarks("script-loss");
    for _ in 0..3 { press(108); } press(28); next_frame();
    assert_eq!(calls(Native::SetCoords).len(), 1);
    press(28); THREAD.store(9, SeqCst); // pending second teleport cannot transfer to another script
    for _ in 0..155 { next_frame(); }
    assert_eq!(calls(Native::SetCoords).len(), 1); assert!(text().contains("script context changed"));
    press(103); press(28); next_frame();
    assert_eq!(calls(Native::SetCoords).len(), 2, "new script can undo an already completed move");
    THREAD.store(7, SeqCst); FRAME.store(1, SeqCst); invoke(0); // backwards frame expires undo continuation
    CALLS.lock().unwrap().clear(); for _ in 0..62 { next_frame(); }
    assert!(calls(Native::SetCoords).is_empty());
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn teleport_stops_before_writing_if_the_player_changed_during_coords() {
    let _l = lock(); elect();
    let dir = bookmarks("script-stale-teleport");
    for _ in 0..3 { press(108); }
    press(28); REPLACE_DURING_COORDS.store(true, SeqCst); next_frame();
    replace_player(); frame();
    assert!(text().contains("discarded"));
    assert!(calls(Native::Collision).is_empty());
    assert!(calls(Native::SetCoords).is_empty());
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repair_stops_after_the_setter_that_replaced_the_player() {
    let _l = lock(); elect();
    let dir = std::env::temp_dir().join(format!("script-stale-repair-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap(); settings::load(dir.join("settings.ini"));
    press(68); press(105); for _ in 0..item("repair_vehicle") { press(108); }
    IN_CAR.store(true, SeqCst); REPLACE_AFTER_FIXED.store(true, SeqCst);
    press(28); next_frame(); replace_player(); frame(); IN_CAR.store(false, SeqCst);
    assert!(text().contains("discarded"));
    assert_eq!(calls(Native::Fixed), [CAR.to_vec()]);
    for n in [Native::Engine, Native::Body, Native::Tank, Native::Dirt] { assert!(calls(n).is_empty()); }
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn undo_skips_heading_if_the_player_exits_between_setters() {
    let _l = lock(); elect();
    let dir = bookmarks("script-stale-heading"); IN_CAR.store(true, SeqCst);
    for _ in 0..3 { press(108); } press(28); next_frame();
    press(103); press(28); EXIT_AFTER_SET_COORDS.store(true, SeqCst); next_frame();
    assert_eq!(calls(Native::SetCoords).len(), 2);
    assert!(calls(Native::SetHeading).is_empty()); assert!(text().contains("mover changed"));
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

// Start with an empty undo history even when another fixture moved the same car.
fn history_fixture(name: &str) -> std::path::PathBuf {
    let phases = larp_game::hooks::hooks(HASH).unwrap().render_phases_create.unwrap();
    let restart: extern "win64" fn() -> u64 = unsafe { std::mem::transmute(image()+phases.rva as u64) };
    restart(); frame(); elect();
    let dir = bookmarks_with(name, "next=10\n9=1,2,-45.5,0.5\n");
    IN_CAR.store(true, SeqCst);
    for _ in 0..3 { press(108); }
    dir
}

fn assert_undo_restored_origin(dir: std::path::PathBuf) {
    IN_CAR.store(true, SeqCst); press(28); next_frame();
    let writes = calls(Native::SetCoords);
    assert_eq!(writes.len(), 2, "Undo must still have the origin");
    let xy = u64::from(3.5f32.to_bits()) | (u64::from(4.5f32.to_bits()) << 32);
    assert_eq!(&writes[1][..4], &[CAR[0], CAR[1], xy, 5.5f32.to_bits().into()]);
    IN_CAR.store(false, SeqCst); next_frame(); // cancel any remaining placement retries
    press(28); next_frame(); assert!(text().contains("No teleport to undo"));
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn history_remembers_a_move_whose_heading_was_cancelled() {
    let _l = lock(); let dir = history_fixture("script-partial-move");
    EXIT_AFTER_SET_COORDS.store(true, SeqCst); press(28); next_frame();
    assert_eq!(calls(Native::SetCoords).len(), 1);
    assert!(calls(Native::SetHeading).is_empty()); assert!(text().contains("mover changed"));
    press(103); // Undo
    assert_undo_restored_origin(dir);
}

#[test]
fn history_keeps_an_undo_point_when_collision_preparation_aborts() {
    let _l = lock(); let dir = history_fixture("script-unstarted-undo");
    press(28); next_frame(); press(103); // forward move, then select Undo
    EXIT_DURING_COLLISION.store(true, SeqCst); press(28); next_frame();
    assert_eq!(calls(Native::Collision).len(), 2); assert!(text().contains("mover changed"));
    assert_eq!(calls(Native::SetCoords).len(), 1, "only the forward move ran");
    assert_undo_restored_origin(dir);
}

fn bookmark_conflict(delete: bool, external: &str) {
    let _l = lock(); elect();
    let dir = bookmarks("script-book-conflict");
    let path = dir.join("cheats-bookmarks.ini");
    if delete { for _ in 0..4 { press(108); } press(28); }
    std::fs::write(&path, external).unwrap();
    press(28); next_frame();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
    let panel = text();
    assert!(panel.contains(if delete { "Not deleted" } else { "Not saved" }));
    assert!(panel.contains("conflict"));
    assert!(panel.contains("Delete #9")); assert!(!panel.contains("Delete #10"));
    press(68); std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn save_preserves_a_book_corrupted_after_open() { bookmark_conflict(false, "incomplete"); }
#[test]
fn delete_preserves_a_book_corrupted_after_open() { bookmark_conflict(true, "incomplete"); }
// Different bytes, identical parsed coordinates and counter.
const EDITED: &str = "next=10\n9=1,2,-45.50\n";
#[test]
fn save_preserves_a_valid_external_edit() { bookmark_conflict(false, EDITED); }
#[test]
fn delete_preserves_a_valid_external_edit() { bookmark_conflict(true, EDITED); }
