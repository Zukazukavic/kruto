//! Three-slot fixture for testing closed recordings without a process-wide device heap.

use super::super::host::NullShape;
use super::*;
use windows::core::Interface;

thread_local! { pub(super) static LOCAL: std::cell::Cell<Option<&'static Heap>> = const { std::cell::Cell::new(None) }; }

fn kept(heap: &'static Heap, slot: u32, resource: Option<ID3D12Resource>) -> Arc<Kept> {
    Arc::new(Kept {
        staged: Staged {
            extent: None,
            pin: None,
            heap,
            slot,
            index: heap.base + slot,
            resource,
            null: NullShape::CLEAN,
            #[cfg(feature = "diagnostics")]
            why: 0,
        },
        view: View::Shader(0, None),
        key: 0,
        range: None,
        stamp: 0,
        met: AtomicBool::new(false),
        resolved: None,
        texture: None,
        used: AtomicU64::new(0),
    })
}

thread_local! { pub(crate) static AT_SWEEP: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) }; }

/// One invalidated lookup whose slot and image will be retired by the sweep.
#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
pub(crate) fn pending_sweep(resource: ID3D12Resource) -> Weak<Kept> {
    static HEAP: OnceLock<Heap> = OnceLock::new();
    let heap = HEAP.get_or_init(|| Heap {
        cpu: 0, step: 0, base: 0, slots: 1, shifts: None, next: Apart(AtomicU32::new(1)),
        free: Apart(Mutex::new(Vec::new())), owner: vec![AtomicU64::new(0)].into(),
        framed: vec![AtomicPtr::default()].into(),
    });
    let k = kept(heap, 0, Some(resource));
    let weak = Arc::downgrade(&k);
    let entry = TABLE.entry((PAGE * PAGES - 1) as u32).unwrap();
    assert!(entry.kept.lock().unwrap().replace(k).is_none());
    entry.used.store(1, Relaxed);
    weak
}

pub(crate) struct Pool {
    heap: &'static Heap,
    a: Weak<Kept>,
    frame: Weak<Framed>,
    resource: Option<usize>,
}

impl Pool {
    /// A kept slot, a carried slot, and an unrelated slot in the same set.
    pub(crate) fn record(state: &mut crate::draw::State, resource: Option<ID3D12Resource>) -> Self {
        static HEAP: OnceLock<Heap> = OnceLock::new();
        let heap = HEAP.get_or_init(|| Heap {
            cpu: 0,
            step: 0,
            base: 123,
            slots: 3,
            shifts: None,
            next: Apart(AtomicU32::new(3)),
            free: Apart(Mutex::new(vec![2, 1, 0])),
            owner: (0..3).map(|_| AtomicU64::new(0)).collect(),
            framed: (0..3)
                .map(|_| AtomicPtr::new(std::ptr::null_mut()))
                .collect(),
        });
        LOCAL.set(Some(heap));
        let mut free = heap.free.lock().unwrap();
        free.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(&*free, &[2, 1, 0]);
        let a = kept(heap, free.pop().unwrap(), resource.clone());
        let set = FrameSet::new();
        let mut add = || {
            let slot = free.pop().unwrap();
            set.add(
                Framed {
                    _extent: None,
                    pin: None,
                    heap,
                    resource: None,
                    view: View::Shader(0, None),
                    slot,
                    index: heap.base + slot,
                    null: NullShape::CLEAN,
                    range: (1, 2),
                    stamp: 0,
                    resolved: None,
                    #[cfg(feature = "diagnostics")]
                    why: 0,
                },
                resource.clone(),
            )
        };
        let (f, position) = add();
        // A single large frame set is a burst too. It must not hide an
        // arbitrary number of frame leases inside one zero-byte message.
        let burst = Ended::Set(SetInner { framed: vec![f.clone(); REAPED_FROM + 1], resources: vec![] });
        assert_eq!(burst.units(), REAPED_FROM + 1);
        let mut leaves = 0;
        burst.split(|leaf| { assert!(matches!(leaf, Leaf::Frame(_))); leaves += 1; });
        assert_eq!(leaves, REAPED_FROM + 1);
        drop(add()); // B, not named by this recording
        drop(free);
        let mut r = Record {
            i: 17,
            generation: PLACED << KIND_SHIFT,
            carried: [0; 5],
        };
        r.carried = carried_words(
            &r,
            &Carried {
                index: f.index,
                slot: f.slot,
                serial: set.serial,
                position,
            },
        );
        let pool = Self {
            heap,
            a: Arc::downgrade(&a),
            frame: Arc::downgrade(&f),
            resource: resource.as_ref().map(|r| r.as_raw() as usize),
        };
        state.test_bind_replay_slots(Taken::kept(&a, Found::Table, false), &r);
        retire(Ended::Kept(a));
        drop(f);
        drop(set);
        assert!(quick(&r).is_none()); // invalidated even while A is leased
        assert!(heap.free.lock().unwrap().is_empty()); // read epoch still open
        LOCAL.set(None);
        pool
    }

    pub(crate) fn churn(&self) {
        let mut serial = 0;
        let mut cache = Vec::new();
        let full = FULL_DIRECT.load(Relaxed);
        for _ in 0..(2 * self.heap.slots + 1) {
            let mut live = Live::default();
            let next = live.begin();
            let slot = self
                .heap
                .take_slot(&mut cache)
                .expect("staging-full fallback for unrelated B");
            assert_eq!(slot, 2);
            assert!(next > serial);
            // The exact oldest-live description used by the release minute report.
            let line = pressure_line();
            eprintln!("{line}");
            assert_eq!(
                line,
                format!(
                    "  descriptor staging: oldest live serial {next} (open list, age_lists=0); ended queue 0; staging-full fallbacks to Direct {full} so far"
                )
            );
            serial = next;
            retire(Ended::Kept(kept(self.heap, slot, None)));
            live.end();
        }
    }

    #[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    pub(crate) fn wait_returned(&self) {
        // Fence settlement wakes waiters before the lander recycles the
        // detached lists. Wait for *that* observable, not an arbitrary sleep.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.heap.free.lock().unwrap().len() != 3 {
            assert!(std::time::Instant::now() < deadline, "settled recordings never released their slots");
            std::thread::yield_now();
        }
        self.check(true);
    }

    pub(crate) fn check(&self, finished: bool) {
        let mut free = self.heap.free.lock().unwrap().clone();
        free.sort_unstable();
        if finished {
            assert_eq!(free, [0, 1, 2]); // each returned exactly once
            assert!(self.a.upgrade().is_none() && self.frame.upgrade().is_none());
        } else {
            assert_eq!(free, [2]);
            let a = self.a.upgrade().expect("kept slot lost");
            let f = self.frame.upgrade().expect("frame slot lost");
            assert_eq!(
                (a.staged.index, f.index),
                (self.heap.base, self.heap.base + 1)
            );
            assert_eq!(
                self.heap.framed[1].load(Acquire).cast_const(),
                Arc::as_ptr(&f)
            );
            assert_eq!(
                a.staged.resource.as_ref().map(|r| r.as_raw() as usize),
                self.resource
            );
            assert_eq!(
                f.resource.as_ref().map(|r| r.as_raw() as usize),
                self.resource
            );
        }
    }
}

thread_local! { pub(super) static AFTER_UPGRADE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) }; }

/// Arrange for a recording thread's set rotation at the instant a lookup
/// has borrowed the set. Its temporary strong reference is the last one.
#[cfg(all(larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
pub(crate) fn rotate_during_lookup(address: u64, buffer: ID3D12Resource) {
    static HEAP: OnceLock<Heap> = OnceLock::new();
    let heap = HEAP.get_or_init(|| Heap {
        cpu: 0, step: 0, base: 0, slots: 1, shifts: None, next: Apart(AtomicU32::new(1)),
        free: Apart(Mutex::new(vec![0])), owner: vec![AtomicU64::new(0)].into(),
        framed: vec![AtomicPtr::default()].into(),
    });
    assert_eq!(heap.free.lock().unwrap().pop(), Some(0));
    LOCAL.set(Some(heap));
    with_mine(|mine| {
        mine.set.add(Framed {
            _extent: None, pin: None, heap, resource: None, view: View::Shader(0, None),
            slot: 0, index: 0, null: NullShape::CLEAN, range: (address, address + 1),
            stamp: 0, resolved: None, #[cfg(feature = "diagnostics")] why: 0,
        }, Some(buffer));
        mine.made += 1;
    });
    AFTER_UPGRADE.set(Some(Box::new(|| {
        with_mine(|mine| mine.next_set(mine.framed_in + 1));
        LOCAL.set(None);
    })));
}
