//! The pooled-target checker (`LARP_POOL_CHECK=1`): reports reads of the
//! alias pool's textures that the console would answer with other content
//! than larp does ([`check`] has the rules).
//!
//! The members are the title's texture objects in the pool
//! (`crate::poolheap` `member`, `gone`). A list notes its uses of them as
//! it is recorded: the title's barrier entries that take one into use or
//! give it up (`crate::barriers` `title_groups`), and every command's use
//! of it as a target, depth target, shader read, unordered access, copy or
//! resolve side (`crate::host::HostList::uses`, which the draw's view
//! tables, targets, clears and copies all go through), with the program
//! bound then (`crate::host::HostList::used_pipeline`). The uses are
//! applied when the list is submitted, in the title's order
//! (`crate::host::HostList::layouts_submitted`), and a list submitted again
//! applies them again.
//!
//! Not seen: the pool's buffers (a buffer's bytes have no one host
//! resource, `crate::barriers`), and a read through a view the title placed
//! in another texture's memory (`crate::texture::alias`). A target with
//! blending and an unordered access view count as writes, although both
//! also read.
//!
//! Off, each hook is one load of a cached flag ([`enabled`]).

mod check;

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub(crate) use check::{ListEvents, Use, barrier_use};
use check::{Checker, Finding, Shape, Since};

/// Frames between two count lines.
const SUMMARY_FRAMES: u64 = 600;
/// The most findings logged in full in a run.
const MOST_TOLD: u64 = 400;

static ON: OnceLock<bool> = OnceLock::new();

/// `LARP_POOL_CHECK=1` (read once).
#[inline]
pub(crate) fn enabled() -> bool {
    *ON.get_or_init(|| {
        let on = check::switch_on(std::env::var("LARP_POOL_CHECK").ok().as_deref());
        if on {
            tracing::info!("larp: pool check: on: reads of alias pool textures with no write since they were taken into use, and reads after a write by a texture on the same physical page, are logged");
        }
        on
    })
}

static CHECKER: Mutex<Option<Checker>> = Mutex::new(None);
static TOLD: AtomicU64 = AtomicU64::new(0);
static LAST_SUMMARY: Mutex<(u64, u64, u64)> = Mutex::new((0, 0, 0));

fn with<R>(f: impl FnOnce(&mut Checker) -> R) -> R {
    let mut g = CHECKER.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Checker::default))
}

/// A texture object of the title's made at `[address, end)` in the pool,
/// of host description `desc`.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: &crate::d3d12::D3D12_RESOURCE_DESC) {
    if !enabled() || desc.Dimension == crate::d3d12::D3D12_RESOURCE_DIMENSION_BUFFER {
        return;
    }
    let shape = Shape {
        address,
        end,
        width: desc.Width,
        height: desc.Height,
        depth: desc.DepthOrArraySize,
        format: desc.Format.0 as u32,
    };
    with(|c| c.member(object, shape));
}

/// `object` ended.
pub(crate) fn gone(object: usize) {
    if enabled() {
        with(|c| c.gone(object));
    }
}

/// Whether `object` is a member (with the check on).
pub(crate) fn is_member(object: usize) -> bool {
    enabled() && with(|c| c.is_member(object))
}

/// A list's noted uses are applied: it was submitted, in the title's order.
pub(crate) fn submitted(events: &ListEvents) {
    if events.events.is_empty() {
        return;
    }
    let mut found = Vec::new();
    let counts = with(|c| {
        let mut pages = |from: usize, to: usize| {
            crate::regions::pool_pages(from, to).map(|p| p.into_iter().map(|(_, name)| name).collect())
        };
        for e in &events.events {
            if let Some((f, true)) = c.apply(e, &mut pages) {
                found.push(f);
            }
        }
        (c.unwritten, c.peer_wrote, c.pages_unknown, c.members_found())
    });
    for f in &found {
        tell(f);
    }
    summary(counts);
}

fn tell(f: &Finding) {
    if TOLD.fetch_add(1, Relaxed) >= MOST_TOLD {
        return;
    }
    let shape = |s: &Shape| {
        format!(
            "{}x{}x{} format {} at {:#x} ({:.1} MiB)",
            s.width,
            s.height,
            s.depth,
            s.format,
            s.address,
            (s.end - s.address) as f64 / (1 << 20) as f64
        )
    };
    match f {
        Finding::Unwritten { object, shape: s, since, state, pipeline } => {
            let since = match since {
                Since::Made => "made",
                Since::Taken => "taken into use",
                Since::GivenUp => "given up",
            };
            tracing::warn!(
                "larp: pool check: read with no write since it was {since}: texture {object:#x} {}, as state {state:#x}, program {}",
                shape(s),
                pipeline.as_deref().unwrap_or("(none bound)")
            );
        }
        Finding::PeerWrote { object, shape: s, peer, peer_shape, state, pipeline } => {
            tracing::warn!(
                "larp: pool check: read after a texture on the same physical page wrote: texture {object:#x} {}, written over by {peer:#x} {}, as state {state:#x}, program {}",
                shape(s),
                shape(peer_shape),
                pipeline.as_deref().unwrap_or("(none bound)")
            );
        }
    }
}

/// Every [`SUMMARY_FRAMES`] presented frames, the counts, when they grew.
fn summary((unwritten, peer, unknown, (members, all)): (u64, u64, u64, (usize, u64))) {
    let frame = crate::queue::presented();
    let mut last = LAST_SUMMARY.lock().unwrap_or_else(|e| e.into_inner());
    if frame < last.0 + SUMMARY_FRAMES || (unwritten, peer) == (last.1, last.2) {
        return;
    }
    tracing::info!(
        "larp: pool check: frame {frame}: {} reads with no write and {} reads after a peer's write since frame {} ({unwritten} and {peer} in all, of {members} textures, {all} findings; {unknown} uses whose physical pages could not be asked)",
        unwritten - last.1,
        peer - last.2,
        last.0
    );
    *last = (frame, unwritten, peer);
}
