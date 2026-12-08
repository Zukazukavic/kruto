//! Runs synchronously inside a title VM handler, before forwarding. Nothing
//! here installs title TLS or retains a script pointer across calls.
mod moves;
use super::*;
use larp_game::cheats::script::{DISPLACED, HANDLERS, Native};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::AtomicUsize;

#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

type Handler = unsafe extern "win64" fn(*mut Context);
#[repr(align(16))]
struct Cells<const N: usize>([u64; N]);

struct Bindings { base: usize, mask: u32 }
static BINDINGS: OnceLock<Bindings> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

impl Bindings {
    fn has(&self, n: Native) -> bool { self.mask & (1 << n as usize) != 0 }

    /// Only typed feature wrappers in this module can construct a call. Even
    /// void handlers get fresh writable result space. Entities occupy two cells.
    fn call(&self, n: Native, input: &[u64]) -> [u64; 4] {
        let binding = &HANDLERS[n as usize];
        assert!(self.has(n) && input.len() == binding.argc);
        let mut args = Cells([0; 9]);
        args.0[..input.len()].copy_from_slice(input);
        let mut ret = Cells([0; 4]);
        let mut ctx = Context { args: args.0.as_mut_ptr(), ret: ret.0.as_mut_ptr(),
            argc: input.len() as i32, retc: if matches!(n, Native::Frame | Native::Thread) { 1 } else { 4 } };
        let addr = if n == Native::Ped { ORIGINAL.load(Ordering::Acquire) } else { self.base + binding.entry };
        unsafe { std::mem::transmute::<usize, Handler>(addr)(&mut ctx) };
        ret.0
    }
}

/// DISPATCH holds the session stable for this tick, not the player or their seat.
struct Turn<'a> { bindings: &'a Bindings, hooked: &'a Hooked, expected: Player }

impl Turn<'_> {
    fn check(&self, mover: moves::Entity) -> Result<(), &'static str> {
        let current = || self.hooked.player() == Some(self.expected);
        if !current() { return Err("Pick cancelled: player changed."); }
        if self.bindings.mover() != Some(mover) { return Err("Pick cancelled: mover changed."); }
        // Resolving the occupied vehicle itself calls into the title.
        if !current() { return Err("Pick cancelled: player changed."); }
        Ok(())
    }

    fn mutate(&self, mover: moves::Entity, n: Native, args: &[u64]) -> Result<(), &'static str> {
        self.check(mover)?;
        self.bindings.call(n, args);
        Ok(())
    }

    fn repair(&self) -> Result<Outcome, &'static str> {
        let b = self.bindings;
        let Some(vehicle) = b.ped().and_then(|ped| b.vehicle(ped)) else {
            return Ok(note("Get in a vehicle first"));
        };
        let [a,b] = vehicle.0;
        self.mutate(vehicle, Native::Fixed, &[a,b])?;
        for setter in [Native::Engine, Native::Body, Native::Tank] {
            self.mutate(vehicle, setter, &[a,b,u64::from(1000f32.to_bits())])?;
        }
        self.mutate(vehicle, Native::Dirt, &[a,b,0])?;
        Ok(note("Vehicle repaired."))
    }
}

impl Bindings {
    fn cash(&self) -> Option<u32> {
        let ped = self.ped()?;
        let inv = self.call(Native::Inventory, &ped.0)[0] as u32;
        if inv == u32::MAX { return None; }
        let mut zero = Cells([0u64; 8]);
        let mut guid = Cells([0u64; 8]);
        let mut record = Cells([0u64; 16]);
        let inv = u64::from(inv);
        if self.call(Native::Guid, &[inv, zero.0.as_mut_ptr() as u64, 0x7c407083, 0xf8248dc6, guid.0.as_mut_ptr() as u64])[0] == 0 { return None; }
        if self.call(Native::Item, &[inv, guid.0.as_mut_ptr() as u64, record.0.as_mut_ptr() as u64, 0])[0] == 0 { return None; }
        Some(record.0[0x30 / 8] as u32)
    }
}

/// Only called during loading, for the digest-checked mapped image, after
/// the session and reader hooks have succeeded. Feature subsets fail closed.
pub(crate) unsafe fn install(base: usize) {
    if !HOOKED.get().is_some_and(|h| h.verified_slot && h.transitions) { return; }
    let mask = HANDLERS.iter().filter(|b| b.matches(|r, bytes| unsafe { holds(base, r, bytes) }))
        .fold(0, |mask, b| mask | (1 << b.native as usize));
    let bindings = Bindings { base, mask };
    if ![Native::Ped, Native::Frame, Native::Thread].into_iter().all(|n| bindings.has(n)) { return; }
    let addr = base + HANDLERS[Native::Ped as usize].entry;
    match unsafe { crate::loader::detour(addr, DISPLACED, &[], hook as *const () as usize, &ORIGINAL) } {
        Ok(()) => { let _ = BINDINGS.set(bindings); }
        Err(e) => tracing::warn!("cheats: script-context hook not placed: {e}"),
    }
}

#[derive(Default)]
struct Election {
    last: Option<u32>, start: Option<u32>, votes: BTreeMap<i32, (u32, u32)>,
    elected: Option<(i32, u32)>, serviced: Option<u32>,
}

impl Election {
    fn discontinuity(&self, frame: u32) -> bool {
        self.last.is_some_and(|last| frame < last || frame - last > 90)
    }
    fn missing(&self, frame: u32) -> bool {
        self.elected.is_some_and(|(_, seen)| frame.saturating_sub(seen) > 90)
    }
    fn admits(&mut self, frame: u32, id: i32) -> bool {
        self.last = Some(frame);
        if id <= 0 || self.serviced == Some(frame) { return false; }
        if self.elected.is_none() {
            if frame - *self.start.get_or_insert(frame) < 60 {
                let vote = self.votes.entry(id).or_insert((0, frame));
                if vote.0 == 0 || vote.1 != frame { *vote = (vote.0 + 1, frame); }
                return false;
            }
            // Iteration is ascending by ID; preserve the first maximum.
            let (&winner, &(_, last)) = self.votes.iter().max_by_key(|&(id, (count, _))| (*count, std::cmp::Reverse(*id))).unwrap();
            self.elected = Some((winner, last));
            self.votes.clear();
        }
        if self.elected.map(|e| e.0) != Some(id) { return false; }
        self.elected = Some((id, frame));
        self.serviced = Some(frame);
        true
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Move { Save, Saved(Position), Undo, Waypoint }
#[derive(Clone, Copy)]
pub(crate) enum Pick { Move(Move), Cash, Repair }
impl Pick {
    pub(super) fn catalog(action: Action) -> Option<Self> {
        match action { Action::SavePosition => Some(Self::Move(Move::Save)), Action::ReadCash => Some(Self::Cash), Action::RepairVehicle => Some(Self::Repair), _ => None }
    }
    pub(crate) fn verified(self) -> bool {
        BINDINGS.get().is_some_and(|b| match self {
            Self::Move(m) => moves::SAVED.iter().all(|&n| b.has(n)) && match m {
                Move::Undo => b.has(Native::Loaded), Move::Waypoint => moves::WAYPOINT.iter().all(|&n| b.has(n)), _ => true,
            },
            Self::Repair => [Native::Vehicle, Native::Fixed, Native::Engine, Native::Body, Native::Tank, Native::Dirt].into_iter().all(|n| b.has(n)),
            Self::Cash => [Native::Inventory, Native::Guid, Native::Item].into_iter().all(|n| b.has(n)),
        })
    }
}
pub(crate) fn request(pick: Pick) -> Result<(), Refusal> {
    if !PLACED.load(Ordering::Acquire) || !pick.verified() { return Err(Refusal::Unavailable); }
    let mut w = world();
    let generation = w.ready()?;
    if w.script.len() >= larp_game::cheats::Queue::LIMIT { return Err(Refusal::Busy); }
    w.script.push_back((generation, pick));
    Ok(())
}

pub(crate) enum Outcome { Position(Option<Position>), Note(String) }
fn note(s: &str) -> Outcome { Outcome::Note(s.into()) }
type Queue = VecDeque<(u64, Pick)>;
pub(super) const fn queue() -> Queue { VecDeque::new() }

#[derive(Default)]
struct Script { generation: Option<u64>, election: Election, moves: moves::Moves }
static SCRIPT: Mutex<Option<Script>> = Mutex::new(None);

/// Publish after releasing both dispatch locks; the menu never sees title storage.
enum Publication { Done(u64, Outcome), PlayerChanged(u64) }
impl Publication {
    fn publish(self) {
        use super::super::settings;
        match self {
            Self::Done(generation, outcome) => settings::script_done(generation, outcome),
            Self::PlayerChanged(old) => settings::world_invalidated(old, true),
        }
    }
}

impl Script {
    /// DISPATCH excludes session changes and the input reader's publication.
    /// It does not pin the player during native calls. Expire the same world
    /// as the reader would if a replacement is observed on either side.
    fn tick(&mut self, bindings: &Bindings, h: &Hooked) -> Option<Publication> {
        let (generation, expected) = { let w = world(); (w.generation, w.player?) };
        if self.generation != Some(generation) {
            *self = Self { generation: Some(generation), ..Self::default() };
        }
        let frame = bindings.call(Native::Frame, &[])[0] as u32;
        let id = bindings.call(Native::Thread, &[])[0] as i32;
        if self.election.discontinuity(frame) || self.election.missing(frame) {
            let dropped = { let mut w = world(); let dropped = !w.script.is_empty(); w.script.clear(); dropped };
            let cancelled = self.moves.cancel(); // completed undo points belong to the world, not the script
            self.election = Election::default();
            self.election.admits(frame, id);
            return (dropped || cancelled).then(|| Publication::Done(generation, note("Pick cancelled: script context changed.")));
        }
        if !self.election.admits(frame, id) { return None; }
        let pick = if self.moves.active() { None } else {
            let (epoch, pick) = world().script.pop_front()?;
            if epoch != generation { return None; }
            Some(pick)
        };
        let changed = || Publication::PlayerChanged(world().invalidate().0);
        if h.player() != Some(expected) { return Some(changed()); }
        let now = std::time::Instant::now();
        let turn = Turn { bindings, hooked: h, expected };
        let outcome = match pick {
            None => self.moves.step(&turn, now),
            Some(Pick::Move(m)) => self.moves.start(m, &turn, now),
            Some(Pick::Repair) => turn.repair().map(Some),
            Some(Pick::Cash) => Ok(Some(Outcome::Note(bindings.cash().map_or_else(|| "Cash: n/a".into(), |q| format!("Cash: ${q}"))))),
        };
        if h.player() != Some(expected) { return Some(changed()); }
        outcome.unwrap_or_else(|reason| Some(note(reason))).map(|o| Publication::Done(generation, o))
    }
}

unsafe extern "win64" fn hook(ctx: *mut Context) {
    let forward = || unsafe { std::mem::transmute::<usize, Handler>(ORIGINAL.load(Ordering::Acquire))(ctx) };
    if unsafe { (*ctx).argc } >= 0 && let Ok(mut state) = SCRIPT.try_lock() {
        let outcome = if let (Ok(_dispatch), Some(bindings), Some(h)) = (DISPATCH.try_lock(), BINDINGS.get(), HOOKED.get()) {
            state.get_or_insert_with(Script::default).tick(bindings, h)
        } else { None };
        // Keep the nonblocking reentrancy guard through the original handler.
        forward();
        drop(state);
        if let Some(result) = outcome { result.publish(); }
    } else { forward(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn elects_by_distinct_frame_then_smaller_id() {
        let mut e = Election::default();
        for frame in 0..60 {
            for id in [5, 5, 5, 3, 0, -1] { assert!(!e.admits(frame, id)); }
        }
        assert!(!e.admits(60, 5)); assert!(e.admits(60, 3)); assert!(!e.admits(60, 3));
        assert!(e.discontinuity(0)); assert!(e.missing(151));
    }
}
