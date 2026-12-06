//! Diagnostics: the flash watch (`VICTORY_FLASH_WATCH=1`; off). Frames that
//! show something else for one to three frames and then what they showed
//! before (fog gone bright, a patch of another texture) are found, told of
//! in the log and saved with the frames around them.
//!
//! Every presented frame, from the first one of the world on (500 draws or
//! more, as `crate::capture::frame_drew` counts them), is copied whole into
//! one of a ring of read-back buffers by the list that copies it to the back
//! buffer: one more copy command in that list, nothing waited for. A thread
//! of ours ("flash watch") takes each buffer when the submission that filled
//! it has finished (`crate::host::submissions`), reads a few thousand of its
//! pixels into a grid of mean colours ([`judge`]) and keeps the last
//! [`judge::Limits::kept`] buffers as they are: they are the frames before
//! and after a flash, still whole when the flash is known, a frame or two
//! after it was shown. That thread calls nothing of the title's and nothing
//! of the host's but `Map` and `Unmap` of its own buffers.
//!
//! Why whole, and not made small on the card: the pictures saved must be
//! whole anyway, so a small copy would come on top (a pipeline, a target and
//! views of our own, per present in the air) and the whole frame would still
//! have to be kept on the card and fetched by a later list of the
//! submitting thread. One copy command into memory the card writes by
//! itself is the least that thread can be asked for.
//!
//! What it costs, per frame: on the submitting thread, a lock nobody else
//! holds for longer than a few instructions, and the recording of one copy
//! (two barriers more when two planes are composed: then the back buffer is
//! what is read); on the card, the copy of the frame into the PC's memory
//! (14.7 MB at 2560x1440) at the end of the present's list; on the thread of
//! ours, 150,000 pixels read. The ring is `VICTORY_FLASH_WATCH_RING` buffers
//! of that size (8: 118 MB of the PC's memory). A frame that finds no free
//! buffer (the card more than three frames behind) is left out and counted,
//! and frames are only compared with the ones right before them.
//!
//! A flash: `flash-<n>-before.png`, `flash-<n>.png` (`flash-<n>-2.png`.. for
//! its later frames) and `flash-<n>-after.png` in the capture folder
//! (`VICTORY_CAPTURE`), at full size, written by a thread of their own; and
//! one line at WARN level. At most `VICTORY_FLASH_WATCH_MOST` (40) a run and
//! none within `VICTORY_FLASH_WATCH_APART` (30) frames of the last; then the
//! watch says so and takes no more frames.
//!
//! With the line of a flash: what the renderer did in its frame and in the
//! frames around it ([`record`]).

mod judge;
mod record;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, mpsc};

use windows::Win32::Graphics::Direct3D12::*;

use judge::{ACROSS, DOWN, Flash, Grid, Limits};

/// Whether frames are watched (`VICTORY_FLASH_WATCH`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FLASH_WATCH"))
}

/// What counts as a flash (`VICTORY_FLASH_WATCH_CHANGE`, `_CELLS`, `_BACK`,
/// `_FRAMES`, `_MOST`, `_APART`), read once.
fn limits() -> &'static Limits {
    static LIMITS: OnceLock<Limits> = OnceLock::new();
    LIMITS.get_or_init(|| Limits::from(|name| std::env::var(format!("VICTORY_FLASH_WATCH_{name}")).ok()))
}

/// How many read-back buffers there are (`VICTORY_FLASH_WATCH_RING`): the
/// frames kept and three on their way unless said, never fewer than the
/// frames kept and one.
fn ring_slots(limits: &Limits, said: Option<&str>) -> usize {
    let kept = limits.kept();
    said.and_then(|v| v.trim().parse().ok()).unwrap_or(kept + 3).clamp(kept + 1, 32)
}

/// The first frame of the world (500 draws or more), `u64::MAX` before it.
static WORLD: AtomicU64 = AtomicU64::new(u64::MAX);
/// As many flashes were told of as a run tells of: no frame is taken any more.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Frames left out because every buffer was in use, since the start.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// At the title's present of `frame`: the draws run on the host since the
/// present before.
pub(crate) fn drew(frame: u64, draws: u64) {
    if on() && draws >= 500 && WORLD.compare_exchange(u64::MAX, frame, Relaxed, Relaxed).is_ok() {
        let limits = limits();
        tracing::info!(
            "flash watch: frames are watched from frame {frame} on (the first of 500 draws or more): a flash is {} or more cells of \
             {ACROSS}x{DOWN} that touch, each changed by more than {} of 255 in a channel and back within {} percent of that after 1 \
             to {} frames; at most {} are told of, none within {} frames of the last (VICTORY_FLASH_WATCH_CELLS, _CHANGE, _BACK, \
             _FRAMES, _MOST, _APART); pictures go to {}",
            limits.cells,
            limits.change,
            limits.back,
            limits.frames,
            limits.most,
            limits.apart,
            crate::capture::folder().map_or("no folder (VICTORY_CAPTURE is not set: none are saved)".to_owned(), |f| f.display().to_string())
        );
    }
}

/// Whether presented frame `frame` is to be read back.
pub(crate) fn watching(frame: u64) -> bool {
    on() && !STOPPED.load(Relaxed) && frame > WORLD.load(Relaxed)
}

/// Whether what the renderer does is noted for the frames' records: while
/// frames are watched.
fn noting() -> bool {
    on() && !STOPPED.load(Relaxed) && WORLD.load(Relaxed) != u64::MAX
}

/// Slot `slot` of a view heap shows the neutral texture until the texture of
/// `view` is uploaded.
pub(crate) fn neutral(slot: u32, view: &crate::descriptor::View) {
    if noting() {
        record::neutral(slot, view);
    }
}

/// A list bound a pipeline nothing had bound before; `shaders` says its
/// shaders.
pub(crate) fn first_bind(shaders: impl FnOnce() -> String) {
    if on() {
        record::first_bind(noting(), shaders);
    }
}

/// A draw or dispatch was dropped for `why`.
pub(crate) fn dropped(why: &str) {
    if noting() {
        record::dropped(why);
    }
}

/// How a format's pixels are read.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pixels {
    Rgba8,
    Bgra8,
    /// 10 bits each of red, green and blue, from the low bits up.
    Rgb10,
    /// Four half floats.
    Half,
    /// Four 16-bit numbers.
    Wide,
}

impl Pixels {
    /// Of a DXGI format's number, for the formats that are presented
    /// (`crate::host::swap_format`).
    fn of(format: i32) -> Option<Pixels> {
        Some(match format {
            27..=32 => Pixels::Rgba8,
            87 | 88 | 90..=93 => Pixels::Bgra8,
            23..=25 => Pixels::Rgb10,
            9 | 10 => Pixels::Half,
            11..=14 => Pixels::Wide,
            _ => return None,
        })
    }

    /// Bytes a pixel.
    fn bytes(self) -> usize {
        match self {
            Pixels::Half | Pixels::Wide => 8,
            _ => 4,
        }
    }

    /// The pixel at the start of `p` as 8-bit red, green and blue. (Floats
    /// above 1 are white: what a flash is measured in is what the screen
    /// shows of it.)
    #[inline]
    fn rgb(self, p: &[u8]) -> [u8; 3] {
        match self {
            Pixels::Rgba8 => [p[0], p[1], p[2]],
            Pixels::Bgra8 => [p[2], p[1], p[0]],
            Pixels::Rgb10 => {
                let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                [(v >> 2) as u8, (v >> 12) as u8, (v >> 22) as u8]
            }
            Pixels::Half => [0, 2, 4].map(|i| {
                let v = crate::capture::half(u16::from_le_bytes([p[i], p[i + 1]]));
                (v.clamp(0.0, 1.0) * 255.0) as u8
            }),
            Pixels::Wide => [p[1], p[3], p[5]],
        }
    }
}

/// Rows of pixels (`pitch` bytes apart) as a grid of mean colours: of each
/// cell every `step`th pixel across and down, 16 x 16 of them at most.
fn grid_of(rows: &[u8], width: usize, height: usize, pitch: usize, pixels: Pixels) -> Grid {
    let mut grid = Vec::with_capacity(judge::CELLS);
    let bytes = pixels.bytes();
    for cy in 0..DOWN {
        let (top, bottom) = span(cy, DOWN, height);
        let down = ((bottom - top) / 16).max(1);
        for cx in 0..ACROSS {
            let (left, right) = span(cx, ACROSS, width);
            let across = ((right - left) / 16).max(1);
            let (mut sum, mut n) = ([0u32; 3], 0u32);
            for y in (top + down / 2..bottom).step_by(down) {
                let row = &rows[y * pitch..];
                for x in (left + across / 2..right).step_by(across) {
                    let c = pixels.rgb(&row[x * bytes..x * bytes + bytes]);
                    for (s, v) in sum.iter_mut().zip(c) {
                        *s += u32::from(v);
                    }
                    n += 1;
                }
            }
            grid.push(sum.map(|s| s as f32 / n.max(1) as f32));
        }
    }
    grid
}

/// The pixels of cell `cell` of `cells` along a side `size` pixels long:
/// from, and to (after the last); one pixel at least.
fn span(cell: usize, cells: usize, size: usize) -> (usize, usize) {
    let from = (cell * size / cells).min(size.saturating_sub(1));
    (from, ((cell + 1) * size / cells).clamp(from + 1, size.max(from + 1)))
}

/// Rows of pixels as 8-bit red, green and blue, without gaps.
fn rgb_of(rows: &[u8], width: usize, height: usize, pitch: usize, pixels: Pixels) -> Vec<u8> {
    let bytes = pixels.bytes();
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let row = &rows[y * pitch..y * pitch + width * bytes];
        for p in row.chunks_exact(bytes) {
            rgb.extend(pixels.rgb(p));
        }
    }
    rgb
}

/// A frame in a buffer of the ring: on its way back, or back.
pub(crate) struct Taken {
    slot: usize,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pixels: Pixels,
}

impl Taken {
    fn size(&self) -> (usize, usize, usize) {
        let f = self.footprint.Footprint;
        (f.Width as usize, f.Height as usize, f.RowPitch as usize)
    }

    /// What `read` makes of the frame's rows, once the copy has run. `None`
    /// if the buffer cannot be mapped.
    fn read<T>(&self, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let (width, height, pitch) = self.size();
        if width == 0 || height == 0 {
            return None;
        }
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours whose copy has run; the mapping
        // spans the footprint's rows, the last one without its padding.
        unsafe {
            self.buffer.Map(0, None, Some(&mut data)).ok()?;
            let from = data.cast::<u8>().add(self.footprint.Offset as usize);
            let rows = std::slice::from_raw_parts(from, pitch * (height - 1) + width * self.pixels.bytes());
            let out = read(rows);
            self.buffer.Unmap(0, None);
            Some(out)
        }
    }

    fn grid(&self) -> Option<Grid> {
        let (width, height, pitch) = self.size();
        self.read(|rows| grid_of(rows, width, height, pitch, self.pixels))
    }
}

/// A buffer of the ring and the texture it was made for: width, height,
/// format.
struct Slot {
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    of: (u64, u32, i32),
}

/// The read-back buffers: made when first used and again when the picture's
/// size or format changes; in use from the list that fills one until the
/// thread of ours lets it go.
struct Ring {
    slots: Vec<Option<Slot>>,
    used: Vec<bool>,
}

impl Ring {
    fn new(slots: usize) -> Ring {
        Ring { slots: (0..slots).map(|_| None).collect(), used: vec![false; slots] }
    }

    /// Records the copy of `texture` (in the copy-source state) into a
    /// buffer nobody uses. `None`: there is none, or the texture is not one
    /// whose pixels are read here.
    fn take(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource) -> Option<Taken> {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        let pixels = Pixels::of(d.Format.0).filter(|_| d.SampleDesc.Count == 1 && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D)?;
        let slot = self.used.iter().position(|used| !used)?;
        let of = (d.Width, d.Height, d.Format.0);
        if let Some(have) = self.slots[slot].as_ref().filter(|have| have.of == of) {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(&have.buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: have.footprint },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            // SAFETY: an open list, live resources; the buffer's last copy
            // has run (nobody uses it).
            unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        } else {
            let (buffer, footprint) = crate::capture::read_back(device, list, texture)?;
            // (The one before was filled by a submission that has finished;
            // let go the way everything a list may name is.)
            if let Some(old) = self.slots[slot].replace(Slot { buffer, footprint, of }) {
                crate::host::retire_resource(old.buffer);
            }
        }
        let have = self.slots[slot].as_ref()?;
        self.used[slot] = true;
        Some(Taken { slot, buffer: have.buffer.clone(), footprint: have.footprint, pixels })
    }

    fn free(&mut self, slot: usize) {
        self.used[slot] = false;
    }
}

static RING: Mutex<Option<Ring>> = Mutex::new(None);

fn free(taken: Taken) {
    if let Some(ring) = RING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        ring.free(taken.slot);
    }
}

/// Records the read-back of `texture` (in the copy-source state), the
/// picture of a frame [`watching`] says is watched.
pub(crate) fn take(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource) -> Option<Taken> {
    let taken = {
        let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        let ring = ring.get_or_insert_with(|| {
            let said = std::env::var("VICTORY_FLASH_WATCH_RING").ok();
            Ring::new(ring_slots(limits(), said.as_deref()))
        });
        ring.take(device, list, texture)
    };
    if taken.is_none() {
        let n = LEFT_OUT.fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            // SAFETY: a live resource.
            let d = unsafe { texture.GetDesc() };
            tracing::info!(
                "flash watch: {n} frames left out so far: no read-back buffer was free (the frames before were not back from the \
                 card yet; VICTORY_FLASH_WATCH_RING for more), or the picture is none whose pixels are read (now {}x{}, format {}, \
                 {} samples)",
                d.Width,
                d.Height,
                d.Format.0,
                d.SampleDesc.Count
            );
        }
    }
    taken
}

struct Job {
    frame: u64,
    taken: Taken,
    /// The submission that copies it (0: it has run).
    flown: u64,
    /// What the renderer did for the frame.
    record: record::Record,
}

/// The list with `taken` went to the card as submission `flown` (0: it has
/// run). `frame`: the frame it shows.
pub(crate) fn sent(taken: Taken, flown: u64, frame: u64) {
    static THREAD: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();
    let to = THREAD.get_or_init(|| {
        let (to, from) = mpsc::channel::<Job>();
        std::thread::Builder::new().name("flash watch".into()).spawn(move || watch(&from)).ok().map(|_| to)
    });
    let job = Job { frame, taken, flown, record: record::take(frame) };
    match to.as_ref().map(|to| to.send(job)) {
        Some(Ok(())) => {}
        Some(Err(mpsc::SendError(job))) => free(job.taken),
        // (No thread: the buffer stays in use, and soon they all are.)
        None => {}
    }
}

/// The thread of ours: frames as they come back.
fn watch(from: &mpsc::Receiver<Job>) {
    let limits = *limits();
    let mut watcher = judge::Watcher::new(limits);
    // The last frames back, the oldest first, in their buffers.
    let mut kept: VecDeque<(u64, Taken)> = VecDeque::new();
    let mut records: VecDeque<record::Record> = VecDeque::new();
    while let Ok(job) = from.recv() {
        while crate::host::submissions().1 < job.flown {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        records.push_back(job.record);
        if records.len() > record::KEPT {
            records.pop_front();
        }
        let Some(grid) = job.taken.grid().filter(|_| !STOPPED.load(Relaxed)) else {
            free(job.taken);
            continue;
        };
        kept.push_back((job.frame, job.taken));
        while kept.len() > limits.kept() {
            if let Some((_, taken)) = kept.pop_front() {
                free(taken);
            }
        }
        if let Some((first, flash)) = watcher.frame(job.frame, grid) {
            let (width, height, _) = kept.back().map_or((0, 0, 0), |(_, taken)| taken.size());
            let folder = crate::capture::folder();
            tracing::warn!("{}", line(first, &flash, (width as u32, height as u32), folder.map(|f| f.as_path())));
            for line in record::lines(&records, first, flash.frames as u64, flash.pixels(width as u32, height as u32)) {
                tracing::warn!("{line}");
            }
            if let Some(folder) = folder {
                save(folder, pictures(first, &flash, &kept));
            }
        }
        if watcher.stopped() {
            STOPPED.store(true, Relaxed);
            tracing::warn!(
                "flash watch: {} flashes were told of: it has stopped, and no more frames are read back (VICTORY_FLASH_WATCH_MOST); \
                 {} frames were left out for want of a free buffer",
                limits.most,
                LEFT_OUT.load(Relaxed)
            );
            kept.drain(..).for_each(|(_, taken)| free(taken));
        }
    }
}

/// The line of a flash whose first frame is `first`, in a picture of `size`.
fn line(first: u64, flash: &Flash, size: (u32, u32), folder: Option<&Path>) -> String {
    let frames = flash.frames as u64;
    let [left, top, right, bottom] = flash.boxed;
    let [x0, y0, x1, y1] = flash.pixels(size.0, size.1);
    let lasted = match frames {
        1 => format!("frame {first} is a flash"),
        _ => format!("frames {first} to {} are a flash", first + frames - 1),
    };
    let pictures = match folder {
        Some(folder) => format!(
            "pictures flash-{first}-before.png, flash-{first}.png{} and flash-{first}-after.png in {}",
            (2..=frames).map(|k| format!(", flash-{first}-{k}.png")).collect::<String>(),
            folder.display()
        ),
        None => "no pictures (VICTORY_CAPTURE is not set)".to_owned(),
    };
    format!(
        "flash watch: {lasted} between frames {} and {}: {} of the {ACROSS}x{DOWN} cells changed and were back, {} of them in one \
         block at cells x {left}..{right}, y {top}..{bottom} (pixels x {x0}..{x1}, y {y0}..{y1} of {}x{}); the block's cells \
         changed by {:.0} of 255 on average and {:.0} at most, and were {:.0} {}; {pictures}",
        first - 1,
        first + frames,
        flash.cells,
        flash.group,
        size.0,
        size.1,
        flash.mean,
        flash.largest,
        flash.brighter.abs(),
        if flash.brighter < 0.0 { "darker" } else { "brighter" },
    )
}

/// A picture to save: its name, size, row pitch, pixels and rows.
type Picture = (String, usize, usize, usize, Pixels, Vec<u8>);

/// The frames around the flash whose first frame is `first`, copied out of
/// their buffers as they are (the buffers go on being used).
fn pictures(first: u64, flash: &Flash, kept: &VecDeque<(u64, Taken)>) -> Vec<Picture> {
    let frames = flash.frames as u64;
    kept.iter()
        .filter_map(|(frame, taken)| {
            let name = match *frame {
                f if f + 1 == first => format!("flash-{first}-before"),
                f if f == first => format!("flash-{first}"),
                f if f > first && f < first + frames => format!("flash-{first}-{}", f - first + 1),
                f if f == first + frames => format!("flash-{first}-after"),
                _ => return None,
            };
            let (width, height, pitch) = taken.size();
            Some((name, width, height, pitch, taken.pixels, taken.read(<[u8]>::to_vec)?))
        })
        .collect()
}

/// Writes `pictures` into `folder` as PNG files, on a thread of their own.
fn save(folder: &Path, pictures: Vec<Picture>) {
    let folder = folder.to_owned();
    let _ = std::thread::Builder::new().name("flash save".into()).spawn(move || write(&folder, pictures));
}

fn write(folder: &Path, pictures: Vec<Picture>) {
    for (name, width, height, pitch, pixels, rows) in pictures {
        let png = crate::capture::png(width as u32, height as u32, &rgb_of(&rows, width, height, pitch, pixels));
        let path = folder.join(format!("{name}.png"));
        if let Err(e) = std::fs::write(&path, png) {
            tracing::warn!(error = %e, path = %path.display(), "flash watch: a picture was not saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn the_ring_holds_the_frames_kept_and_some_on_their_way() {
        let limits = Limits::default();
        assert_eq!(ring_slots(&limits, None), 8);
        assert_eq!(ring_slots(&limits, Some("junk")), 8);
        assert_eq!(ring_slots(&limits, Some(" 12 ")), 12);
        // Never fewer than the frames kept and one, nor more than 32.
        assert_eq!((ring_slots(&limits, Some("2")), ring_slots(&limits, Some("500"))), (6, 32));
    }

    #[test]
    fn pixels_of_every_presented_format_are_read() {
        assert_eq!(Pixels::Rgba8.rgb(&[1, 2, 3, 4]), [1, 2, 3]);
        assert_eq!(Pixels::Bgra8.rgb(&[1, 2, 3, 4]), [3, 2, 1]);
        // Red 0x3ff, green 0x200, blue 0x004, alpha 3.
        let ten = (0x3ffu32 | 0x200 << 10 | 0x004 << 20 | 3 << 30).to_le_bytes();
        assert_eq!(Pixels::Rgb10.rgb(&ten), [255, 128, 1]);
        // Halves: 1.0, 0.5, 4.0 (white on the screen), alpha 1.0.
        let half = [0x00, 0x3c, 0x00, 0x38, 0x00, 0x44, 0x00, 0x3c];
        assert_eq!(Pixels::Half.rgb(&half), [255, 127, 255]);
        assert_eq!(Pixels::Wide.rgb(&[0, 0xff, 0, 0x80, 0, 0x01, 0, 0]), [255, 128, 1]);
        for format in [9, 10, 11, 24, 27, 28, 29, 87, 91] {
            assert!(Pixels::of(format).is_some() && crate::host::swap_format(DXGI_FORMAT(format)).is_some(), "{format}");
        }
        assert_eq!((Pixels::of(0), Pixels::of(26), Pixels::of(71)), (None, None, None));
        assert_eq!((Pixels::of(10).map(Pixels::bytes), Pixels::of(87).map(Pixels::bytes)), (Some(8), Some(4)));
    }

    /// A picture with a row pitch wider than its rows: each cell's mean is its
    /// own colour, and the picture comes out without the gaps. (1280x18: cells
    /// 40 pixels wide, read at every other pixel, in less memory than the
    /// allocator maps on its own. The tests of the write watch, which run
    /// beside this one, failed more often with a picture of 14 MB here.)
    #[test]
    fn a_picture_becomes_a_grid_of_its_cells_means() {
        // The cells of a whole frame.
        assert_eq!((span(0, ACROSS, 2560), span(31, ACROSS, 2560), span(17, DOWN, 1440)), ((0, 80), (2480, 2560), (1360, 1440)));
        let (width, height, pitch) = (1280usize, 18usize, 1280 * 4 + 256);
        let colour = |x: usize, y: usize| [(x * ACROSS / width * 8) as u8, (y * DOWN / height * 14) as u8, 77u8];
        let mut rows = vec![0xeeu8; pitch * (height - 1) + width * 4];
        for y in 0..height {
            for x in 0..width {
                let c = colour(x, y);
                rows[y * pitch + x * 4..][..4].copy_from_slice(&[c[2], c[1], c[0], 255]);
            }
        }
        let grid = grid_of(&rows, width, height, pitch, Pixels::Bgra8);
        assert_eq!(grid.len(), judge::CELLS);
        for (cell, mean) in grid.iter().enumerate() {
            let c = colour(cell % ACROSS * 40, cell / ACROSS);
            assert_eq!(*mean, c.map(f32::from), "cell {cell}");
        }
        let rgb = rgb_of(&rows, width, height, pitch, Pixels::Bgra8);
        assert_eq!(rgb.len(), width * height * 3);
        assert_eq!(&rgb[(11 * width + 700) * 3..][..3], &colour(700, 11));
        // A picture smaller than the grid has a pixel for every cell.
        let small = grid_of(&[9, 8, 7, 0, 3, 2, 1, 0], 2, 1, 8, Pixels::Rgba8);
        assert_eq!((small[0], small[ACROSS - 1], small[judge::CELLS - 1]), ([9.0, 8.0, 7.0], [3.0, 2.0, 1.0], [3.0, 2.0, 1.0]));
    }

    #[test]
    fn a_flash_line_says_when_where_and_how_much() {
        let flash = Flash { frames: 1, cells: 21, group: 16, boxed: [14, 7, 18, 11], mean: 71.4, largest: 90.2, brighter: -46.7 };
        assert_eq!(
            line(1660, &flash, (2560, 1440), Some(Path::new("/shots"))),
            "flash watch: frame 1660 is a flash between frames 1659 and 1661: 21 of the 32x18 cells changed and were back, 16 of \
             them in one block at cells x 14..18, y 7..11 (pixels x 1120..1440, y 560..880 of 2560x1440); the block's cells changed \
             by 71 of 255 on average and 90 at most, and were 47 darker; pictures flash-1660-before.png, flash-1660.png and \
             flash-1660-after.png in /shots"
        );
        let flash = Flash { frames: 3, cells: 576, group: 576, boxed: [0, 0, 32, 18], mean: 50.0, largest: 64.0, brighter: 50.0 };
        assert_eq!(
            line(200, &flash, (1920, 1080), None),
            "flash watch: frames 200 to 202 are a flash between frames 199 and 203: 576 of the 32x18 cells changed and were back, \
             576 of them in one block at cells x 0..32, y 0..18 (pixels x 0..1920, y 0..1080 of 1920x1080); the block's cells \
             changed by 50 of 255 on average and 64 at most, and were 50 brighter; no pictures (VICTORY_CAPTURE is not set)"
        );
        let with = line(200, &flash, (1920, 1080), Some(Path::new("/shots")));
        assert!(with.ends_with("pictures flash-200-before.png, flash-200.png, flash-200-2.png, flash-200-3.png and flash-200-after.png in /shots"));
    }

    /// On a card: frames drawn into a texture are read back through the
    /// ring as the thread of ours takes them (the last five kept in their
    /// buffers, the buffers used again), one of them is seen as a flash, and
    /// the pictures around it come out of the buffers as PNG files.
    #[test]
    fn frames_read_back_through_the_ring_are_seen_as_a_flash_and_saved() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping the flash watch's read-back: no D3D12 device");
            return;
        };
        // (Small: see `a_picture_becomes_a_grid_of_its_cells_means`.)
        let (width, height) = (64u32, 36u32);
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(width),
                        Height: height,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut made,
                )
                .unwrap();
        }
        let texture = made.unwrap();
        let (target, source) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        // Sky all over; in frame 16 a patch in the middle is green.
        let sky = [0.5f32, 0.625, 0.75, 1.0];
        let patch = windows::Win32::Foundation::RECT { left: 24, top: 12, right: 40, bottom: 24 };
        let limits = Limits::default();
        let mut ring = Ring::new(limits.kept() + 1);
        let mut watcher = judge::Watcher::new(limits);
        let mut kept: VecDeque<(u64, Taken)> = VecDeque::new();
        let mut found = Vec::new();
        let mut buffers = std::collections::HashSet::new();
        for frame in 10..22u64 {
            let list = host.new_list().unwrap();
            // SAFETY: an open list of ours, a live texture.
            let taken = unsafe {
                let rtv = host.rtv(Some(&texture), None);
                list.list.ClearRenderTargetView(rtv, &sky, None);
                if frame == 16 {
                    list.list.ClearRenderTargetView(rtv, &[0.125, 0.75, 0.125, 1.0], Some(&[patch]));
                }
                list.list.ResourceBarrier(&[crate::host::transition(&texture, target, source)]);
                let taken = ring.take(&host.device, &list.list, &texture);
                list.list.ResourceBarrier(&[crate::host::transition(&texture, source, target)]);
                taken
            };
            list.close();
            host.execute(&[&list]);
            // SAFETY: a plain query.
            unsafe { host.device.GetDeviceRemovedReason().unwrap() };
            let taken = taken.expect("one buffer more than the frames kept: one is free");
            buffers.insert(windows::core::Interface::as_raw(&taken.buffer) as usize);
            let grid = taken.grid().unwrap();
            kept.push_back((frame, taken));
            while kept.len() > limits.kept() {
                ring.free(kept.pop_front().unwrap().1.slot);
            }
            found.extend(watcher.frame(frame, grid).map(|(first, flash)| (first, flash.clone(), pictures(first, &flash, &kept))));
        }
        // Twelve frames went through six buffers.
        assert_eq!(buffers.len(), 6);
        // With every buffer in use nothing is recorded.
        let list = host.new_list().unwrap();
        ring.used.fill(true);
        assert!(ring.take(&host.device, &list.list, &texture).is_none());
        list.close();

        assert_eq!(found.len(), 1);
        let (first, flash, pictures) = found.remove(0);
        // 16x12 pixels of cells 2x2: 8x6 cells, where the patch is.
        assert_eq!((first, flash.frames, flash.cells, flash.group, flash.boxed), (16, 1, 48, 48, [12, 6, 20, 12]));
        assert_eq!(flash.pixels(width, height), [24, 12, 40, 24]);
        // (Blue went from 191 to 32, red from 128 to 32, green up from 159 to 191.)
        assert!((flash.largest - 159.0).abs() <= 2.0 && (flash.brighter + 74.3).abs() <= 2.0, "{flash:?}");
        assert_eq!(pictures.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["flash-16-before", "flash-16", "flash-16-after"]);
        let middle = |p: &Picture| {
            let rgb = rgb_of(&p.5, p.1, p.2, p.3, p.4);
            assert_eq!(rgb.len(), 64 * 36 * 3);
            [rgb[(18 * 64 + 32) * 3], rgb[(18 * 64 + 32) * 3 + 1], rgb[(18 * 64 + 32) * 3 + 2]]
        };
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1);
        assert!(near(middle(&pictures[0]), [128, 159, 191]) && near(middle(&pictures[2]), [128, 159, 191]));
        assert!(near(middle(&pictures[1]), [32, 191, 32]), "{:?}", middle(&pictures[1]));
        // And as files.
        let folder = std::env::temp_dir().join(format!("victory-flash-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        write(&folder, pictures);
        for name in ["flash-16-before.png", "flash-16.png", "flash-16-after.png"] {
            let png = std::fs::read(folder.join(name)).unwrap();
            // The signature, and the header's width and height.
            assert_eq!((&png[..8], &png[16..24]), (&b"\x89PNG\r\n\x1a\n"[..], &[0, 0, 0, 64, 0, 0, 0, 36][..]), "{name}");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
}
