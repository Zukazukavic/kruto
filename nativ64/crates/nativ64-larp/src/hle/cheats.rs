//! A copy of larp-hle's `cheats.rs` (GPL-3.0-or-later) with rule R1 (`extern "win64"` for the
//! title's functions). The hook is this crate's `hooks::cheats`.
//!
//! The settings menu's Cheats page runs the title's own cheats
//! (`larp_game::cheats`, where what each does and how it was found is
//! written down): the menu queues an item ([`request`]) and the title
//! thread runs it at the next call of the title's cheat input update
//! ([`tick`], from the hook `apps/larp` `hooks.rs` `cheats`), right after
//! the title's own reader, which is where the title runs a cheat whose code
//! matched. Nothing runs unless an item is picked.
//!
//! The page and the hook are off unless the host turns them on
//! ([`switch_on`], before the hook set runs): larp asks `LARP_CHEATS=1`,
//! nativ64 `NATIV64_CHEATS=1`. Off, the menu has no Cheats page and the
//! title's code is not touched.
//!
//! Before anything is called, [`hooked`] compares every function's first
//! instructions with the table and checks that the title's own cheat table
//! names the same function for each index; an item whose code differs is
//! not offered.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use larp_game::cheats::{Action, ITEMS, Money, Queue, Table};

/// The build's table, the image's base and which items passed the check.
struct Hooked {
    table: &'static Table,
    base: usize,
    usable: Vec<bool>,
}

static HOOKED: OnceLock<Hooked> = OnceLock::new();
static QUEUE: Queue = Queue::new();
/// The host's switch: the page is shown and the hook may be placed.
static ON: AtomicBool = AtomicBool::new(false);
/// Set once the hook that calls [`tick`] is in place.
static PLACED: AtomicBool = AtomicBool::new(false);
/// Items run since the start (for the log and the tests).
static RUN: AtomicU32 = AtomicU32::new(0);

/// Why an item was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The hook is not placed (another build, or its code differed).
    NotHooked,
    /// This item's code in the title is not what the table says.
    Unavailable,
    /// Too many requests wait already.
    Busy,
}

impl Refusal {
    /// A line for the menu.
    pub fn text(self) -> &'static str {
        match self {
            Refusal::NotHooked => "Not available: the cheat hook is not placed for this build.",
            Refusal::Unavailable => "Not available: the title's code for it is not what was expected.",
            Refusal::Busy => "Wait: the cheats picked before have not run yet.",
        }
    }
}

/// Whether the title's code at `base + rva` is `entry`.
///
/// # Safety
/// `base` is the mapped title image `table` is for.
unsafe fn holds(base: usize, rva: usize, entry: &[u8]) -> bool {
    // SAFETY: code of the mapped image (the caller), read only.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, entry.len()) == entry }
}

/// The page's items checked against the image at `base`, which `table` is
/// for; the hook is about to be placed. Returns how many items can run.
/// Call before the title runs.
///
/// # Safety
/// `base` is the mapped title image, with its relocations applied.
pub unsafe fn hooked(table: &'static Table, base: usize) -> usize {
    let usable: Vec<bool> = ITEMS
        .iter()
        .map(|item| match item.action {
            Action::Title(index) => table.cheat(index).is_some_and(|c| {
                // SAFETY: the image's code and its cheat table (the caller).
                let slot = unsafe { ((base + table.dispatch + 8 * index) as *const usize).read_unaligned() };
                // SAFETY: as above.
                slot == base + c.rva && unsafe { holds(base, c.rva, c.entry) }
            }),
            // SAFETY: as above.
            Action::HoursForward(_) | Action::ClockTo(_) => unsafe { holds(base, table.clock_forward, table.clock_forward_entry) },
            Action::Money(_) => table.money.is_some_and(|m| {
                let calls = [m.is_player, m.inventory_of, m.list_item, m.add, m.free];
                // SAFETY: as above.
                calls.iter().all(|c| unsafe { holds(base, c.rva, c.entry) })
                    && m.evidence.iter().all(|&(rva, bytes)| unsafe { holds(base, rva, bytes) })
            }),
        })
        .collect();
    let n = usable.iter().filter(|&&u| u).count();
    for (item, ok) in ITEMS.iter().zip(&usable) {
        if !ok {
            tracing::warn!("cheats: {} not offered: the title's code differs from the table", item.key);
        }
    }
    let _ = HOOKED.set(Hooked { table, base, usable });
    n
}

/// The host's switch is on: the menu shows the Cheats page and the hook set
/// may be placed. Call before the hook set.
pub fn switch_on() {
    ON.store(true, Ordering::Release);
}

/// Whether the host's switch is on (the menu shows the Cheats page).
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// The hook that calls [`tick`] is in place (after [`hooked`]): the page's
/// items can be picked from now on.
pub fn placed() {
    PLACED.store(on() && HOOKED.get().is_some(), Ordering::Release);
}

/// Whether item `item` of `larp_game::cheats::ITEMS` can run in this
/// process.
pub fn available(item: usize) -> Result<(), Refusal> {
    if !PLACED.load(Ordering::Acquire) {
        return Err(Refusal::NotHooked);
    }
    let h = HOOKED.get().ok_or(Refusal::NotHooked)?;
    if h.usable.get(item).copied().unwrap_or(false) { Ok(()) } else { Err(Refusal::Unavailable) }
}

/// Item `item` to be run once by the title thread, at the cheat input's
/// next update.
pub fn request(item: usize) -> Result<(), Refusal> {
    available(item)?;
    QUEUE.push(item).map_err(|_| Refusal::Busy)
}

/// How many items have run since the start.
pub fn runs() -> u32 {
    RUN.load(Ordering::Relaxed)
}

/// The transaction the title's money reward builds on its stack (0x40
/// bytes: the vtable, then fields; the lists at +0x20 and +0x30 are the
/// title's own, filled by its calls).
#[repr(C, align(16))]
struct Transaction([u8; 0x40]);

/// An item of a transaction: the item's hash, how many, a byte (0).
#[repr(C)]
struct ItemCount {
    hash: u32,
    count: f32,
    flag: u8,
    _pad: [u8; 3],
}

/// Gives the player `dollars` as the title's money pickup does
/// (`larp_game::cheats::Money`). False if the handle is not a player's or
/// the player has no inventory.
///
/// # Safety
/// On the title thread; `base` is the image `m` was compared against and
/// `player` the title's player ped.
unsafe fn give_money(base: usize, m: &Money, player: usize, dollars: u32) -> bool {
    // SAFETY: the ped's handle, a u32 of the player ped (the caller).
    let handle = unsafe { ((player + m.handle_at) as *const u32).read_volatile() };
    // SAFETY (the transmutes below): the title's functions of this build, their code compared
    // at `hooked`, called with the arguments the title's money reward gives them.
    let is_player: extern "win64" fn(u32) -> u8 = unsafe { std::mem::transmute(base + m.is_player.rva) };
    if is_player(handle) & 1 == 0 {
        return false;
    }
    let inventory_of: extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(base + m.inventory_of.rva) };
    let inventory = inventory_of(handle);
    if inventory == 0 {
        return false;
    }
    let mut t = Transaction([0; 0x40]);
    t.0[..8].copy_from_slice(&((base + m.transaction_vtable) as u64).to_le_bytes());
    t.0[0x10..0x14].copy_from_slice(&m.source.to_le_bytes());
    t.0[0x18..0x1c].copy_from_slice(&m.kind.to_le_bytes());
    let mut item = ItemCount { hash: m.item, count: dollars as f32, flag: 0, _pad: [0; 3] };
    let mut flags = 0u8;
    let list_item: extern "win64" fn(*mut Transaction, *mut ItemCount) = unsafe { std::mem::transmute(base + m.list_item.rva) };
    list_item(&mut t, &mut item);
    let add: extern "win64" fn(usize, *mut ItemCount, *mut Transaction, *mut u8) = unsafe { std::mem::transmute(base + m.add.rva) };
    add(inventory, &mut item, &mut t, &mut flags);
    // What the title's calls allocated for the transaction's lists, freed as the reward does.
    let free: extern "win64" fn(usize) = unsafe { std::mem::transmute(base + m.free.rva) };
    for at in m.lists_at {
        let list = u64::from_le_bytes(t.0[at..at + 8].try_into().unwrap()) as usize;
        if list != 0 {
            free(list);
        }
    }
    true
}

/// The title thread, in its cheat input update after the reader: the
/// oldest request is run (one per update). A title cheat or money picked
/// while the title has no player (its menus, a load) is dropped.
pub fn tick() {
    let Some(h) = HOOKED.get() else { return };
    let Some(i) = QUEUE.pop() else { return };
    let item = &ITEMS[i];
    if !h.usable[i] {
        return;
    }
    // SAFETY: a pointer-sized global of the title's data (the table's build).
    let player = unsafe { ((h.base + h.table.player) as *const usize).read_volatile() };
    if player == 0 && matches!(item.action, Action::Title(_) | Action::Money(_)) {
        tracing::info!("cheats: {} not run: the title has no player now", item.key);
        return;
    }
    match item.action {
        Action::Money(dollars) => {
            let Some(m) = h.table.money.as_ref() else { return };
            // SAFETY: on the title thread, the image compared at `hooked`, its player.
            if !unsafe { give_money(h.base, m, player, dollars) } {
                tracing::info!("cheats: {} not run: the player ped has no inventory now", item.key);
                return;
            }
        }
        Action::Title(index) => {
            let Some(c) = h.table.cheat(index) else { return };
            // SAFETY: the title's cheat function of this index, its code compared at
            // `hooked`; it takes nothing and returns nothing, and runs on the title thread
            // where the title's own dispatch calls it.
            let f: extern "win64" fn() = unsafe { std::mem::transmute(h.base + c.rva) };
            f();
        }
        action @ (Action::HoursForward(_) | Action::ClockTo(_)) => {
            // SAFETY: the clock's three i32 in the title's data (the table's build), read
            // on the thread that moves it.
            let now = unsafe {
                let p = (h.base + h.table.clock) as *const i32;
                (p.read_volatile(), p.add(1).read_volatile(), p.add(2).read_volatile())
            };
            let Some((hour, minute, second)) = larp_game::cheats::clock_after(now, action) else { return };
            // SAFETY: the title's clock setter, its code compared at `hooked`, with its
            // three arguments in range.
            let f: extern "win64" fn(i32, i32, i32) = unsafe { std::mem::transmute(h.base + h.table.clock_forward) };
            f(hour, minute, second);
        }
    }
    RUN.fetch_add(1, Ordering::Relaxed);
    tracing::info!("cheats: ran {} ({})", item.key, item.label);
}
