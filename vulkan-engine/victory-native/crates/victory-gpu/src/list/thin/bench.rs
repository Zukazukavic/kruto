//! A frame's worth of title list calls translated by the code the threads
//! of `VICTORY_THIN=1` run ([`translate`]), with no title: pipelines of
//! synthetic translations, a view heap with tables, title buffers, and
//! streams written as the title's calls write them. The streams are written
//! once; each frame translates all of them on host lists, several threads at
//! a time, and hands the host lists back as the landing does.
//!
//! What a frame holds, after the world's frames (about 216 lists and 52,000
//! calls, 6,600 draws, 18,600 tables made in 121,000 dynamic slots): 170
//! lists of 26 indexed draws (two stages; a table made afresh per draw, a
//! material table and a table read in place every eight, root constants,
//! a root constant buffer and a root shader resource view, vertex and index
//! buffers) and 40 lists of 30 dispatches (a table with a constant buffer,
//! two buffer views and a buffer UAV, root constants, a root UAV, a UAV
//! barrier after each, a buffer copy every ten). Some root views are of
//! title memory outside buffers. Not in it: textures, render targets,
//! indirect executions.
//!
//! Run it alone, in release, with the diagnostics feature, on the
//! integrated Radeon (`radv-env.sh`):
//!
//! ```text
//! cargo --config linux-native.toml test --release -p victory-gpu \
//!     --features victory-gpu/diagnostics --lib list::thin::bench -- --ignored --nocapture
//! ```
//!
//! `VICTORY_CRUMBS=1` turns breadcrumbs and the stall's inputs on, as in a
//! run with them. `VICTORY_BENCH_THREADS` (8), `VICTORY_BENCH_FRAMES` (12).

use super::*;
use std::sync::atomic::AtomicUsize;

use victory_shader::emit::{HostShader, UserData};
use victory_shader::{HwStage, ResourceType, RootType, UsedResource};
use windows::core::PCSTR;

const HEAP_SLOTS: u32 = 65_536;
/// Tables made afresh per draw (8 slots each), material tables (12), tables
/// read in place (8) and compute tables (4).
const PER_DRAW: u32 = 512;
const MATERIALS: u32 = 16;
const IN_PLACE: u32 = 32;
const COMPUTE: u32 = 256;
const DRAW_LISTS: usize = 170;
const DRAWS: usize = 26;
const DISPATCH_LISTS: usize = 40;
const DISPATCHES: usize = 30;

/// The processor time this thread has run, in nanoseconds (the kernel's
/// account of it): unlike the clock it leaves out the time others ran on
/// its processor, which a desktop busy with other work makes large.
fn cpu_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn number(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn compile(source: &str, target: &std::ffi::CStr) -> Vec<u8> {
    crate::host::compile(source, PCSTR(c"main".as_ptr().cast()), PCSTR(target.as_ptr().cast())).expect("the bench's shader")
}

fn table_entry(kind: ResourceType, slot: u8, dword: u32, user: u8) -> UsedResource {
    UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: dword,
        lower_bound: dword / 8,
        stride: if kind == ResourceType::Srv { 16 } else { 0 },
        dwords: 8,
        user_data: user,
        slot,
    }
}

fn user(index: u32, slot: u8, root: RootType, dword: u32) -> UserData {
    UserData { index, slot, root, dword }
}

#[allow(clippy::too_many_arguments)]
fn translation(
    stage: HwStage,
    dxil: Vec<u8>,
    user_data: Vec<UserData>,
    used: Vec<UsedResource>,
    root_cbvs: Vec<u8>,
    root_srvs: Vec<u8>,
    root_uavs: Vec<u8>,
    stores: bool,
) -> crate::pipeline::Translated {
    crate::pipeline::Translated {
        host: HostShader {
            stage,
            dxil,
            user_data,
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs,
            root_srvs,
            root_uavs,
            root_indexed_views: Vec::new(),
            top_levels: Vec::new(),
        },
        threads: (stage == HwStage::Cs).then_some([64, 1, 1]),
        tables: crate::draw::TablePlan::new(&used, &[]),
        used,
        stores,
        writes: stores,
        stores_by_address: false,
        picks: std::sync::atomic::AtomicU8::new(0),
    }
}

/// Four graphics pipelines (the same shaders, told apart by their hashes)
/// and four compute pipelines.
fn pipelines() -> (Vec<This>, Vec<This>) {
    let vs = compile("float4 main(float4 p : TEXCOORD0) : SV_Position { return p; }", c"vs_5_1");
    let ps = compile("void main() {}", c"ps_5_1");
    let cs = compile("[numthreads(64, 1, 1)] void main() {}", c"cs_5_1");
    let graphics = (0..4)
        .map(|k| {
            // Root parameters: 0 the table made per draw, 1 the material
            // table, 2 constants, 3 a root constant buffer, 4 a root shader
            // resource view, 5 a table read in place.
            let mut vs_used = vec![table_entry(ResourceType::Cbv, 0, 0, 0)];
            vs_used.extend((1..8).map(|e| table_entry(ResourceType::Srv, 0, e * 8, 0)));
            vs_used.push(table_entry(ResourceType::Cbv, 1, 0, 1));
            let vs_user = vec![
                user(0, 0, RootType::Table, 0),
                user(1, 1, RootType::Table, 0),
                user(2, 2, RootType::Constants, 0),
                user(3, 2, RootType::Constants, 1),
                user(4, 2, RootType::Constants, 2),
                user(5, 2, RootType::Constants, 3),
            ];
            let vertex = translation(HwStage::Vs, vs.clone(), vs_user, vs_used, vec![3], vec![4], Vec::new(), false);
            let mut ps_used = vec![table_entry(ResourceType::Cbv, 1, 0, 0)];
            ps_used.extend((1..12).map(|e| table_entry(ResourceType::Srv, 1, e * 8, 0)));
            ps_used.extend((0..8).map(|e| table_entry(ResourceType::Srv, 5, e * 8, 1)));
            let ps_user = vec![user(0, 1, RootType::Table, 0), user(1, 5, RootType::Table, 0)];
            let pixel = translation(HwStage::Ps, ps.clone(), ps_user, ps_used, Vec::new(), Vec::new(), Vec::new(), false);
            let shaders = vec![
                crate::pipeline::test_shader("vertex", &format!("b0000000000000{k:02x}"), vertex),
                crate::pipeline::test_shader("pixel", &format!("b0000000000001{k:02x}"), pixel),
            ];
            crate::pipeline::test_pipeline(shaders, Some(crate::pipeline::host::GraphicsState::for_tests_one_stream()))
                .expect("a host graphics pipeline")
        })
        .collect();
    let compute = (0..4)
        .map(|k| {
            // 0 the table, 1 constants, 2 a root UAV.
            let used = vec![
                table_entry(ResourceType::Cbv, 0, 0, 0),
                table_entry(ResourceType::Srv, 0, 8, 0),
                table_entry(ResourceType::Srv, 0, 16, 0),
                table_entry(ResourceType::Uav, 0, 24, 0),
            ];
            let user_data = vec![
                user(0, 0, RootType::Table, 0),
                user(1, 1, RootType::Constants, 0),
                user(2, 1, RootType::Constants, 1),
                user(3, 1, RootType::Constants, 2),
                user(4, 1, RootType::Constants, 3),
            ];
            let t = translation(HwStage::Cs, cs.clone(), user_data, used, Vec::new(), Vec::new(), vec![2], true);
            let shaders = vec![crate::pipeline::test_shader("compute", &format!("c0000000000000{k:02x}"), t)];
            crate::pipeline::test_pipeline(shaders, None).expect("a host compute pipeline")
        })
        .collect();
    (graphics, compute)
}

/// A title buffer and its address.
fn buffer(bytes: u64) -> (This, u64) {
    let b = crate::resource::test_buffer(bytes);
    let (at, _) = crate::resource::buffer_bytes(b).expect("a buffer");
    (b, at as u64)
}

/// Words of a buffer view's description (the host's layout): structured
/// elements of 16 bytes, or raw dwords.
fn srv_words(first: u64, elements: u32) -> [u32; 10] {
    [0, 1, 0x1688, 0, first as u32, (first >> 32) as u32, elements, 16, 0, 0]
}

fn uav_words(first: u64, elements: u32) -> [u32; 10] {
    [0, 1, first as u32, (first >> 32) as u32, elements, 16, 0, 0, 0, 0]
}

/// What the streams name: the heap, its tables, the buffers.
struct World {
    heap: This,
    per_draw: Vec<u64>,
    materials: Vec<u64>,
    in_place: Vec<u64>,
    compute: Vec<u64>,
    constants: u64,
    loose: u64,
    big: u64,
    vertices: u64,
    indices: u64,
    uavs: Vec<(This, u64)>,
    data: Vec<(This, u64)>,
    _loose_memory: Vec<u8>,
}

fn world() -> World {
    let heap = crate::descriptor::test_view_heap(HEAP_SLOTS);
    let start = crate::descriptor::heap(heap).start;
    let at = |slot: u32| start + u64::from(slot) * 32;
    let (_, constants) = buffer(16 << 20);
    let data: Vec<(This, u64)> = (0..64).map(|_| buffer(256 << 10)).collect();
    let uavs: Vec<(This, u64)> = (0..8).map(|_| buffer(1 << 20)).collect();
    let (_, big) = buffer(32 << 20);
    let (_, vertices) = buffer(4 << 20);
    let (_, indices) = buffer(1 << 20);
    // Title memory outside any buffer: whole 4 MiB windows of it.
    let loose_memory = vec![0u8; 68 << 20];
    let loose = (loose_memory.as_ptr() as u64).next_multiple_of(4 << 20);
    let cbv = |slot: u32, address: u64| {
        let words = [address as u32, (address >> 32) as u32, 256, 0];
        crate::descriptor::create_cbv(std::ptr::null(), &words, at(slot));
    };
    let srv = |slot: u32, n: u32| {
        let (b, _) = data[(n % 64) as usize];
        let first = u64::from(n * 37 % 4096);
        crate::descriptor::create_srv(std::ptr::null(), b, &srv_words(first, 256), at(slot));
    };
    let mut slot = 0;
    let mut tables = |count: u32, len: u32, fill: &dyn Fn(u32, u32, u32)| -> Vec<u64> {
        (0..count)
            .map(|t| {
                let first = slot;
                for e in 0..len {
                    fill(t, e, first + e);
                }
                slot += len;
                at(first)
            })
            .collect()
    };
    let per_draw = tables(PER_DRAW, 8, &|t, e, s| if e == 0 { cbv(s, constants + u64::from(t) * 4096) } else { srv(s, t * 7 + e) });
    let materials = tables(MATERIALS, 12, &|t, e, s| if e == 0 { cbv(s, constants + (8 << 20) + u64::from(t) * 256) } else { srv(s, t * 11 + e) });
    let in_place = tables(IN_PLACE, 8, &|t, e, s| srv(s, t * 8 + e + 3));
    let compute = tables(COMPUTE, 4, &|t, e, s| match e {
        0 => cbv(s, loose + u64::from(t) * 1024),
        3 => {
            let (b, _) = uavs[(t % 8) as usize];
            crate::descriptor::create_uav(std::ptr::null(), b, std::ptr::null(), &uav_words(u64::from(t) * 64, 64), at(s));
        }
        _ => srv(s, t * 2 + e),
    });
    World {
        heap,
        per_draw,
        materials,
        in_place,
        compute,
        constants,
        loose,
        big,
        vertices,
        indices,
        uavs,
        data,
        _loose_memory: loose_memory,
    }
}

/// A stream written as [`Front`] writes one, cut into the pieces handed to
/// the threads (at [`CHUNK`] words).
#[derive(Default)]
struct Stream {
    pieces: Vec<Vec<u64>>,
    words: Vec<u64>,
    calls: u64,
}

impl Stream {
    fn put(&mut self, op: u64, args: &[u64]) {
        write(&mut self.words, op, args);
        self.cut();
    }

    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        write_with(&mut self.words, op, args, blobs);
        self.cut();
    }

    fn cut(&mut self) {
        self.calls += 1;
        if self.words.len() >= CHUNK {
            self.pieces.push(std::mem::take(&mut self.words));
        }
    }

    fn end(mut self) -> Stream {
        self.put(CLOSE, &[]);
        if !self.words.is_empty() {
            self.pieces.push(std::mem::take(&mut self.words));
        }
        self
    }
}

fn plain(op: Plain) -> u64 {
    op as u64
}

fn draw_list(w: &World, graphics: &[This], i: usize) -> Stream {
    let mut s = Stream::default();
    s.put(RESET, &[graphics[i % 4] as u64]);
    let heaps = [w.heap];
    s.put_with(HEAPS, &[1], &[bytes_of(heaps.as_ptr(), 1)]);
    s.put(plain(Plain::TOPOLOGY), &[4]);
    let viewport = [D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 1920.0, Height: 1080.0, MinDepth: 0.0, MaxDepth: 1.0 }];
    s.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 1)]);
    let scissor = [RECT { left: 0, top: 0, right: 1920, bottom: 1080 }];
    s.put_with(SCISSORS, &[1], &[bytes_of(scissor.as_ptr(), 1)]);
    for d in 0..DRAWS {
        let n = i * DRAWS + d;
        if d % 4 == 0 {
            s.put(plain(Plain::SET_PIPELINE), &[graphics[(i + d / 4) % 4] as u64]);
        }
        s.put(plain(Plain::GRAPHICS_TABLE), &[0, w.per_draw[n % w.per_draw.len()]]);
        if d % 8 == 0 {
            s.put(plain(Plain::GRAPHICS_TABLE), &[1, w.materials[(i + d / 8) % w.materials.len()]]);
            s.put(plain(Plain::GRAPHICS_TABLE), &[5, w.in_place[(i + d / 8) % w.in_place.len()]]);
        }
        let values = [n as u32, 1, 2, 3];
        s.put_with(GRAPHICS_CONSTANTS, &[2, 4], &[bytes_of(values.as_ptr(), 4)]);
        // Root constant buffers: in a title buffer, and one in eight outside buffers.
        let root_cbv = if n % 8 == 0 { w.loose + (16 << 20) + (n as u64 % 4096) * 256 } else { w.constants + (12 << 20) + (n as u64 % 8192) * 256 };
        s.put(plain(Plain::GRAPHICS_VIEW), &[3, root_cbv]);
        s.put(plain(Plain::GRAPHICS_VIEW), &[4, w.big + (n as u64 % 2048) * 4096]);
        let vertex = [w.vertices + (n as u64 % 1024) * 4096, 4096 | 16 << 32];
        s.put_with(VERTEX_BUFFERS, &[1 << 32, 1], &[bytes_of(vertex.as_ptr(), 2)]);
        // Indices: 16-bit (DXGI_FORMAT_R16_UINT, 57).
        let index = [w.indices + (n as u64 % 512) * 2048, 2048 | 57 << 32];
        s.put_with(INDEX_BUFFER, &[1], &[bytes_of(index.as_ptr(), 2)]);
        s.put(plain(Plain::DRAW_INDEXED), &[36, 1, 0, 0, 0]);
    }
    s.end()
}

fn dispatch_list(w: &World, compute: &[This], i: usize) -> Stream {
    let mut s = Stream::default();
    s.put(RESET, &[compute[i % 4] as u64]);
    let heaps = [w.heap];
    s.put_with(HEAPS, &[1], &[bytes_of(heaps.as_ptr(), 1)]);
    for k in 0..DISPATCHES {
        let n = i * DISPATCHES + k;
        if k % 3 == 0 {
            s.put(plain(Plain::SET_PIPELINE), &[compute[(i + k / 3) % 4] as u64]);
        }
        s.put(plain(Plain::COMPUTE_TABLE), &[0, w.compute[n % w.compute.len()]]);
        let values = [n as u32, 64, 1, 0];
        s.put_with(COMPUTE_CONSTANTS, &[1, 4], &[bytes_of(values.as_ptr(), 4)]);
        let (_, uav) = w.uavs[n % w.uavs.len()];
        s.put(plain(Plain::COMPUTE_VIEW), &[2, uav + (n as u64 % 64) * 4096]);
        s.put(plain(Plain::DISPATCH), &[4, 1, 1]);
        // A UAV barrier on every resource (type 2, no resource).
        let barrier = [2u64, 0, 0, 0];
        s.put_with(BARRIER, &[1], &[bytes_of(barrier.as_ptr(), 4)]);
        if k % 10 == 9 {
            let (dst, _) = w.uavs[(n + 1) % w.uavs.len()];
            let (src, _) = w.data[n % w.data.len()];
            s.put(plain(Plain::COPY_BUFFER), &[dst as u64, (n as u64 % 128) * 4096, src as u64, 0, 4096]);
        }
    }
    s.end()
}

/// A list of ours to translate into, as [`back_list`] makes them.
struct Back(This);
// SAFETY: a list of ours, used by one thread at a time.
unsafe impl Send for Back {}
unsafe impl Sync for Back {}

#[test]
#[ignore = "a timing, not a check: run it alone, in release"]
fn translating_a_frame_of_list_calls() {
    let Some(_host) = crate::host::host() else {
        eprintln!("no host device: skipped");
        return;
    };
    let threads = number("VICTORY_BENCH_THREADS", 8).clamp(1, 32);
    let frames = number("VICTORY_BENCH_FRAMES", 12).max(2);
    let (graphics, compute) = pipelines();
    let w = world();
    let mut streams: Vec<Stream> = (0..DRAW_LISTS).map(|i| draw_list(&w, &graphics, i)).collect();
    streams.extend((0..DISPATCH_LISTS).map(|i| dispatch_list(&w, &compute, i)));
    // Lists of each kind spread over the frame, as the title records them.
    let order: Vec<usize> = {
        let mut o: Vec<usize> = (0..streams.len()).collect();
        o.sort_by_key(|&i| (i * 7919) % streams.len());
        o
    };
    let calls_per_frame: u64 = streams.iter().map(|s| s.calls).sum();
    let backs: Vec<Back> = (0..threads).map(|_| Back(back_list(0))).collect();
    let crumbs = crate::crumbs::on();
    eprintln!(
        "list bench: {} lists, {calls_per_frame} calls a frame, {threads} threads, breadcrumbs {}",
        streams.len(),
        if crumbs { "on" } else { "off" }
    );
    let mut per_call = Vec::new();
    for frame in 0..frames {
        let next = AtomicUsize::new(0);
        let busy = AtomicU64::new(0);
        let cpu = AtomicU64::new(0);
        let began = std::time::Instant::now();
        std::thread::scope(|scope| {
            for back in &backs {
                let (next, busy, cpu, streams, order) = (&next, &busy, &cpu, &streams, &order);
                scope.spawn(move || {
                    let (mut mine, mut ran) = (0u64, 0u64);
                    loop {
                        let k = next.fetch_add(1, Relaxed);
                        let Some(&i) = order.get(k) else { break };
                        let on_cpu = cpu_ns();
                        let took = std::time::Instant::now();
                        let mut closed = false;
                        for piece in &streams[i].pieces {
                            closed |= translate(back.0, piece, || false).1;
                        }
                        mine += took.elapsed().as_nanos() as u64;
                        ran += cpu_ns().saturating_sub(on_cpu);
                        assert!(closed, "the stream closed its list");
                        // Landed as a submission's lists are: the host list
                        // taken, then reset and kept for the next.
                        let (taken, _) = super::super::detach(&[back.0]);
                        let ran: Vec<usize> = (0..taken.len()).collect();
                        super::super::recycle(taken, &ran);
                    }
                    busy.fetch_add(mine, Relaxed);
                    cpu.fetch_add(ran, Relaxed);
                });
            }
        });
        let wall = began.elapsed().as_nanos() as f64;
        let ns = busy.load(Relaxed) as f64 / calls_per_frame as f64;
        let on_cpu = cpu.load(Relaxed) as f64 / calls_per_frame as f64;
        eprintln!(
            "list bench frame {frame}: {on_cpu:.0} ns of processor time a call, {ns:.0} ns by the clock (all threads' time in \
             translation), {:.1} ms of translation, {:.1} ms wall",
            busy.load(Relaxed) as f64 / 1e6,
            wall / 1e6
        );
        if frame >= 2 {
            per_call.push((on_cpu, ns));
        }
    }
    let median = |pick: fn(&(f64, f64)) -> f64| {
        let mut v: Vec<f64> = per_call.iter().map(pick).collect();
        v.sort_by(f64::total_cmp);
        (v[v.len() / 2], v[0], v[v.len() - 1])
    };
    let ((cpu, cpu_lo, cpu_hi), (clock, ..)) = (median(|p| p.0), median(|p| p.1));
    eprintln!(
        "list bench: median {cpu:.0} ns of processor time a call over {} frames (breadcrumbs {}; fewest {cpu_lo:.0}, most \
         {cpu_hi:.0}), {clock:.0} ns by the clock",
        per_call.len(),
        if crumbs { "on" } else { "off" },
    );
    let (drawn, dropped) = (crate::draw::drawn(), crate::draw::take_dropped());
    eprintln!("list bench: {drawn} draws and dispatches recorded, {dropped} dropped");
    assert!(dropped == 0, "every draw and dispatch was recorded");
}
