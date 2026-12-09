//! Bounded forensic history. Identities are values, never COM references. A
//! vkd3d NAMED-VA line joins a binding range to `gen` even after pointer reuse.
pub(crate) mod backing;
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, OnceLock};
use crate::d3d12::ID3D12Resource;
use windows::core::Interface;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_TRACE_LIFETIME").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy)]
struct Identity { host: usize, title: usize, gen_id: u64, placed: bool }

#[derive(Clone, Copy, Debug)]
pub(crate) enum Event {
    Create, Destroy, DestructionUnobservable, Admit, Refuse, Exit(crate::hold::Why), Retire(u64),
    Install { heap: usize, slot: u32, generation: u64 },
    Replace { heap: usize, slot: u32, generation: u64 },
    Lease { recording: u64 },
    SlotLease { recording: u64, heap: usize, slot: u32, generation: u64 },
    Alias { title: usize, generation: u64 },
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exit(why) => write!(f, "exit reason={why:?}"),
            Self::Retire(stamp) => write!(f, "retire stamp={stamp}"),
            Self::Install { heap, slot, generation } | Self::Replace { heap, slot, generation } =>
                write!(f, "{} heap={heap:#x} slot={slot} slot_gen={generation}", if matches!(self, Self::Install {..}) { "install" } else { "replace" }),
            Self::SlotLease { recording, heap, slot, generation } => write!(f, "lease recording={recording} heap={heap:#x} slot={slot} slot_gen={generation}"),
            Self::Alias { title, generation } => write!(f, "alias title={title:#x} title_gen={generation}"),
            Self::Lease { recording } => write!(f, "lease recording={recording}"),
            _ => write!(f, "{self:?}"),
        }
    }
}

#[derive(Default)]
struct Ring {
    live: HashMap<usize, Identity>, // removed on destruction, no historical keys
    slots: HashMap<(usize, u32), (Identity, u64)>, // only traced slots of live heaps
    entries: VecDeque<(f64, Identity, Event)>,
    seq: u64,
}
const CAP: usize = 131072;
static RING: LazyLock<Mutex<Ring>> = LazyLock::new(Default::default);
impl Ring {
    fn next(&mut self) -> u64 { self.seq += 1; self.seq }
    fn push(&mut self, id: Identity, what: Event) {
        if self.entries.len() == CAP { self.entries.pop_front(); }
        self.entries.push_back((crate::heaphold::now_s(), id, what));
    }
    fn event(&mut self, host: usize, what: Event) {
        if let Some(id) = self.live.get(&host).copied() { self.push(id, what); }
    }
    fn write_slot(&mut self, heap: usize, slot: u32, new: Option<usize>) {
        if let Some((old, generation)) = self.slots.remove(&(heap, slot)) {
            self.push(old, Event::Replace { heap, slot, generation });
        }
        if let Some(id) = new.and_then(|t| self.live.get(&t).copied()) {
            let generation = self.next();
            self.slots.insert((heap, slot), (id, generation));
            self.push(id, Event::Install { heap, slot, generation });
        }
    }
    fn slot_lease(&mut self, host: usize, recording: u64, heap: usize, slot: u32) {
        let Some(&id) = self.live.get(&host) else { return };
        let generation = self.slots.get(&(heap, slot)).filter(|(i, _)| i.gen_id == id.gen_id).map_or(0, |v| v.1);
        self.push(id, Event::SlotLease { recording, heap, slot, generation });
    }
    fn create(&mut self, host: usize, title: usize, placed: bool) -> Identity {
        let gen_id = self.next();
        self.create_id(host, title, placed, gen_id)
    }
    fn create_id(&mut self, host: usize, title: usize, placed: bool, gen_id: u64) -> Identity {
        let id = Identity { host, title, gen_id, placed };
        self.live.insert(host, id);
        self.push(id, Event::Create);
        id
    }
    fn end(&mut self, id: Identity, event: Event) {
        self.push(id, event);
        if self.live.get(&id.host).is_some_and(|i| i.gen_id == id.gen_id) { self.live.remove(&id.host); }
    }
}
fn ring() -> std::sync::MutexGuard<'static, Ring> { RING.lock().unwrap_or_else(|e| e.into_inner()) }

pub(crate) fn create(texture: &ID3D12Resource, title: usize, placed: bool) {
    if !enabled() { return; }
    let Some(b) = backing::get(texture) else { return };
    let id = ring().create_id(texture.as_raw() as usize, title, placed, b.id);
    // D3D12 images have no GetGPUVirtualAddress. Ask vkd3d's binding
    // tracker for the real range, never substitute a guest address.
    let mut name = format!("larp lifetime gen={} title={title:#x} class={}", id.gen_id, class(id));
    if b.block != 0 { use std::fmt::Write; let _ = write!(name, " offset={:#x} piece={:#x} block_bytes={:#x}", b.offset, b.bytes, b.block_bytes); }
    let _ = unsafe { texture.SetName(&windows::core::HSTRING::from(name)) };
    if !backing::observe(texture, move || ring().end(id, Event::Destroy)) {
        ring().end(id, Event::DestructionUnobservable);
    }
}
fn class(id: Identity) -> &'static str { if id.placed { "placed" } else { "title_copy" } }

pub(crate) fn event(object: &impl Interface, what: Event) {
    if enabled() { ring().event(object.as_raw() as usize, what); }
}
pub(crate) fn slot(heap: usize, slot: u32, new: Option<&ID3D12Resource>) {
    if enabled() { ring().write_slot(heap, slot, new.map(|t| t.as_raw() as usize)); }
}

pub(crate) fn slot_lease(texture: &ID3D12Resource, recording: u64, heap: usize, slot: u32) {
    if enabled() { ring().slot_lease(texture.as_raw() as usize, recording, heap, slot); }
}

pub(crate) fn end_heap(heap: usize) {
    if enabled() { ring().slots.retain(|(h, _), _| *h != heap); }
}

pub(crate) fn alias(texture: &ID3D12Resource, title: usize) {
    if enabled() {
        let mut r = ring();
        let generation = r.next();
        r.event(texture.as_raw() as usize, Event::Alias { title, generation });
    }
}

pub(crate) fn dump() {
    if !enabled() { return; }
    static DUMP: std::sync::Once = std::sync::Once::new();
    DUMP.call_once(|| {
        let entries = ring().entries.clone();
        tracing::error!("lifetime dump: {} events; use lifetime-va.py with this log and the fault VA", entries.len());
        for (t, id, event) in entries {
            tracing::error!("lifetime t={t:.6} gen={} host={:#x} title={:#x} class={} event={event}",
                id.gen_id, id.host, id.title, class(id));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lease_and_overwrite_name_the_original_physical_slot_generation() {
        let mut r = Ring::default();
        let a = r.create(1, 123, false);
        r.write_slot(42, 3, Some(1));
        let generation = r.slots[&(42, 3)].1;
        r.slot_lease(1, 77, 42, 3);
        assert!(matches!(r.entries.back().unwrap().2, Event::SlotLease { recording: 77, generation: g, .. } if g == generation));
        r.end(a, Event::Destroy); // stale slot still names a, even after address reuse
        let b = r.create(1, 123, true);
        r.write_slot(42, 3, Some(1));
        let (_, old, event) = r.entries[r.entries.len() - 2];
        assert_eq!(old.gen_id, a.gen_id);
        assert!(matches!(event, Event::Replace { generation: g, .. } if g == generation));
        assert_eq!(r.slots[&(42, 3)].0.gen_id, b.gen_id);
        r.write_slot(42, 3, None);
        assert!(r.slots.is_empty());
    }

    #[test]
    fn history_wraps_without_confusing_reused_addresses() {
        let mut r = Ring::default();
        let first = r.create(1, 2, true);
        let second = r.create(1, 2, false);
        r.end(first, Event::Destroy);
        for i in 0..CAP { r.event(1, Event::Lease { recording: i as u64 }); }
        assert_eq!(r.entries.len(), CAP);
        assert!(r.entries.iter().all(|(_, id, _)| id.gen_id == second.gen_id && !id.placed));
        r.end(second, Event::Destroy);
        assert!(r.live.is_empty());
    }
}
