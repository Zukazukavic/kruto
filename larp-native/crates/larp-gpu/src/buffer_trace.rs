//! Streaming buffer provenance. Private data contains only a serial, never a resource owner.
//! Producers enqueue values; only the writer calls the logging subscriber. Sequence numbers
//! order concurrent producers (not necessarily FIFO at the receiver). A full queue loses
//! diagnostics, never stalls the allocator or extends the lifetime of an extent.
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{SystemTime, UNIX_EPOCH};
use crate::d3d12::*;
use windows::core::{GUID, Interface};

pub(crate) use crate::host::notes_on as enabled;
const KEY: GUID = GUID::from_u128(0xa6723801_3845_403a_afc7_93bd25d446d4);
static NEXT: AtomicU64 = AtomicU64::new(1);
static SEQ: AtomicU64 = AtomicU64::new(1);
static DROPS: AtomicU64 = AtomicU64::new(0);
enum Packet {
    Record(u64, u64, u32, String),
    #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
    Drain(std::sync::mpsc::Sender<()>),
}
struct Stream {
    tx: SyncSender<Packet>,
}

fn stream() -> &'static Stream {
    static STREAM: OnceLock<Stream> = OnceLock::new();
    STREAM.get_or_init(|| {
        let start_us = clock_us();
        let utc = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let (tx, rx) = sync_channel(8192);
        std::thread::Builder::new()
            .name("buffer-trace".into())
            .spawn(move || {
                let run = format!("{}-{utc}", std::process::id());
                // Identify the executable, including uncommitted builds with the same crate version.
                let build = std::env::current_exe()
                    .ok()
                    .and_then(|p| {
                        let mut h = blake3::Hasher::new();
                        std::io::copy(&mut std::fs::File::open(p).ok()?, &mut h).ok()?;
                        Some(h.finalize().to_hex().to_string())
                    })
                    .unwrap_or_else(|| "unknown".into());
                tracing::info!(
                    "BVA run={run} seq=0 us={start_us} drop=0 op=start build={build} utc_ns={utc}"
                );
                for packet in rx {
                    let (seq, us, thread, fields) = match packet {
                        Packet::Record(seq, us, thread, fields) => (seq, us, thread, fields),
                        #[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
                        Packet::Drain(reply) => {
                            let _ = reply.send(());
                            continue;
                        }
                    };
                    let drop = DROPS.load(Relaxed);
                    tracing::info!(
                        "BVA run={run} seq={seq} us={us} drop={drop} thread={thread:?} {fields}"
                    );
                }
            })
            .ok();
        Stream { tx }
    })
}

// Same monotonic clock as vkd3d address_binding_tracker, in microseconds.
fn clock_us() -> u64 {
    (crate::heaphold::now_s() * 1e6) as u64
}

pub(crate) fn rewind(r: &ID3D12Resource, reason: &str) {
    if enabled() {
        emit(format_args!("op=rewind id={} reason={reason}", id(r)));
    }
}

pub(crate) fn emit(fields: fmt::Arguments<'_>) {
    let s = stream();
    let seq = SEQ.fetch_add(1, Relaxed);
    if s.tx
        .try_send(Packet::Record(
            seq,
            clock_us(),
            crate::host::thread_id(),
            fields.to_string(),
        ))
        .is_err()
    {
        DROPS.fetch_add(1, Relaxed);
    }
}

pub(crate) fn serial() -> u64 {
    NEXT.fetch_add(1, Relaxed)
}

const MAPPING: GUID = GUID::from_u128(0xa6723801_3845_403a_afc7_93bd25d446d5);

pub(crate) fn mapping_epoch(r: &ID3D12Resource) -> u64 {
    read_tag(r, &MAPPING)
}

pub(crate) fn mapped(r: &ID3D12Resource, epoch: u64) {
    if unsafe { r.SetPrivateData(&MAPPING, 8, Some((&raw const epoch).cast())) }.is_err() {
        emit(format_args!(
            "op=missing id={} reason=mapping-tag-refused",
            id(r)
        ));
    }
}

pub(crate) fn id(obj: &ID3D12Object) -> u64 {
    read_tag(obj, &KEY)
}

fn read_tag(obj: &ID3D12Object, key: &GUID) -> u64 {
    let mut value = 0u64;
    let mut size = 8;
    // SAFETY: KEY is our private u64 and the destination has exactly eight bytes.
    if unsafe { obj.GetPrivateData(key, &mut size, Some((&raw mut value).cast())) }.is_ok()
        && size == 8
    {
        value
    } else {
        0
    }
}

fn tag(obj: &ID3D12Object) -> u64 {
    let value = serial();
    if unsafe { obj.SetPrivateData(&KEY, 8, Some((&raw const value).cast())) }.is_err() {
        emit(format_args!("op=missing id={value} reason=tag-refused"));
    }
    value
}

pub(crate) fn heap(heap: &ID3D12Heap, class: &str) {
    if !enabled() {
        return;
    }
    let gen_id = tag(heap);
    let size = unsafe { heap.GetDesc() }.SizeInBytes;
    emit(format_args!(
        "op=heap id={gen_id} allocator={class} reserved={size}"
    ));
    observe(heap, gen_id);
}

fn observe(obj: &ID3D12Object, gen_id: u64) {
    if !crate::host::on_destroy(obj, move || {
        emit(format_args!("op=destroy id={gen_id} reason=private-store"))
    }) {
        emit(format_args!(
            "op=missing id={gen_id} reason=no-destruction-observer"
        ));
    }
}

pub(crate) fn resource(
    r: &ID3D12Resource,
    class: &str,
    role: &str,
    placement: Option<(&ID3D12Heap, u64)>,
    logical: u64,
    reserved: u64,
) {
    if !enabled() {
        return;
    }
    let gen_id = tag(r);
    let host = unsafe { r.GetGPUVirtualAddress() };
    let (parent, offset) = placement.map_or((0, 0), |(h, o)| (id(h), o));
    let mut dev: Option<ID3D12Device> = None;
    let _ = unsafe { r.GetDevice(&mut dev) };
    let device = dev.as_ref().map_or(0, |d| d.as_raw() as usize);
    emit(format_args!(
        "op=alloc id={gen_id} parent={parent} allocator={class} role={} device={device:#x} host={host:#x} guest=- logical={logical} reserved={reserved} offset={offset}",
        label(role)
    ));
    observe(r, gen_id);
}

fn label(role: &str) -> String {
    role.split_ascii_whitespace().collect::<Vec<_>>().join("-")
}

pub(crate) fn role(r: &ID3D12Resource, role: &str, size: u64) {
    if !enabled() {
        return;
    }
    let gen_id = id(r);
    if gen_id == 0 {
        resource(r, "unknown", role, None, size, size);
    } else {
        emit(format_args!("op=role id={gen_id} role={}", label(role)));
    }
}

pub(crate) fn cut(
    r: &ID3D12Resource,
    class: &str,
    role: &str,
    guest: Option<u64>,
    offset: u64,
    logical: u64,
    reserved: u64,
) -> u64 {
    if !enabled() {
        return 0;
    }
    let gen_id = serial();
    let parent = id(r);
    let guest = guest.map_or_else(|| "-".into(), |g| format!("{g:#x}"));
    if let Some(host) = unsafe { r.GetGPUVirtualAddress() }.checked_add(offset) {
        emit(format_args!(
            "op=cut id={gen_id} parent={parent} allocator={class} role={} host={host:#x} guest={guest} logical={logical} reserved={reserved} offset={offset}",
            label(role)
        ));
    } else {
        emit(format_args!(
            "op=missing id={gen_id} reason=address-overflow"
        ));
    }
    gen_id
}

pub(crate) fn view(
    r: &ID3D12Resource,
    role: &str,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    guest: u64,
    offset: u64,
    bytes: u64,
) {
    let gen_id = id(r);
    if let Some(host) = unsafe { r.GetGPUVirtualAddress() }.checked_add(offset) {
        emit(format_args!(
            "op=publish id={gen_id} role={role} handle={:#x} slot_gen={} host={host:#x} guest={guest:#x} offset={offset} reserved={bytes}",
            at.ptr,
            serial()
        ));
    }
}

pub(crate) fn slot(
    r: &ID3D12Resource,
    op: &str,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    index: u32,
    recording: u64,
) {
    if enabled()
        && let gen_id = id(r)
        && gen_id != 0
    {
        emit(format_args!(
            "op={op} id={gen_id} handle={:#x} slot={index} recording={recording}",
            at.ptr
        ));
    }
}

pub(crate) fn flight(op: &str, recording: u64, execution: u64, queue: usize, fence: u64) {
    if enabled() {
        emit(format_args!(
            "op={op} recording={recording} execution={execution} queue={queue} fence={fence}"
        ));
    }
}

#[cfg(all(test, larp_linux_d3d12, not(feature = "linux-dxgi-forward")))]
#[test]
#[ignore = "needs the card: capture the lifecycle stream of a sub-MiB placement and committed fallback"]
fn device_buffer_generation_stream() {
    // Use a fresh process: the switches and logger are initialized once per run. Capture the
    // real writer, not a synchronous mock or a query of the tag that bypasses destruction.
    if std::env::var_os("LARP_BVA_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env("LARP_BVA_CHILD", "1")
            .env("LARP_NOTE_BUFFERS", "1")
            .env("LARP_OWNED_SLAB", "1")
            .env("LARP_LOG", "info")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let events: Vec<_> = log
            .lines()
            .filter_map(|line| line.split_once("BVA ").map(|(_, tail)| tail))
            .collect();
        for path in [
            "allocator=ownedslab",
            "allocator=owned-placement",
            "allocator=committed",
            "op=destroy",
            "allocator=staging role=trace-staging",
            "op=rewind",
        ] {
            assert!(
                events.iter().any(|e| e.contains(path)),
                "missing {path}: {events:?}"
            );
        }
        let id_of = |e: &str| {
            e.split_whitespace()
                .find_map(|f| f.strip_prefix("id="))
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        let slab = id_of(
            events
                .iter()
                .find(|e| e.contains("allocator=ownedslab"))
                .unwrap(),
        );
        let placed = events
            .iter()
            .find(|e| e.contains("allocator=owned-placement"))
            .unwrap();
        assert!(
            placed.contains(&format!("parent={slab} "))
                && placed.contains("logical=123 reserved=65536")
        );
        for gen_id in [
            id_of(placed),
            id_of(
                events
                    .iter()
                    .find(|e| e.contains("allocator=committed") && e.contains("logical=234 "))
                    .unwrap(),
            ),
        ] {
            assert!(
                events
                    .iter()
                    .any(|e| e.contains(&format!("op=destroy id={gen_id} ")))
            );
        }
        return;
    }
    larp_core::logging::init();
    let gpu = crate::gputest::gpu();
    drop(crate::ownedslab::buffer(123).unwrap());
    drop(gpu.host.owned_title_buffer(234, None).unwrap());
    let mut staging = crate::staging::Staging::new("trace-staging", |_, _| {});
    // Four 4 MiB tickets fill the arena; an unaligned cut then rewinds it and reserves 32 bytes.
    let size = 4 << 20;
    let made = staging.cut(size).err().unwrap().make().unwrap();
    let first = staging.cut_with(size, made).ok().unwrap();
    staging.taken(first.arena, 0);
    for _ in 1..4 {
        let piece = staging.cut(size).ok().unwrap();
        staging.taken(piece.arena, 0);
    }
    let cut = staging.cut(17).ok().unwrap();
    assert_eq!(cut.offset, 0);
    assert_eq!(cut.buffer, first.buffer);
    crate::gputest::check("small-buffer lifecycle");
    let (tx, rx) = std::sync::mpsc::channel();
    stream().tx.send(Packet::Drain(tx)).unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
}
