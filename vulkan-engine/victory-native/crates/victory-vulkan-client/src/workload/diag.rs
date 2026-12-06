//! Two cases for the direct host's diagnostics, which tell work left out apart from a stopped
//! queue. Both present a 16x16 target offscreen and read the composed frame back through the
//! caller's `presented`, which answers the presents completed so far and the frame's RGBA bytes.
//!
//! - [`omitted_then_drawn`]: a draw whose vertex buffer the host cannot read is left out at
//!   capture; the valid draw after it in the same list changes the colour, and that colour must
//!   be presented.
//! - [`fatal_then_no_frame`]: a buffer copy past its resource stops the queue at
//!   ExecuteCommandLists; a later frame with a valid draw must not present.
//!
//! The caller checks the host's counters.
use super::{
    raster::{attachment, buffer, heap, pso, upload},
    *,
};

/// Presents completed so far and the composed frame's RGBA bytes.
pub type Presented<'a> = &'a mut dyn FnMut() -> Result<(u64, Vec<u8>)>;

/// The address of the vertex buffer of the draw left out: in the first page, which no process
/// maps, so the capture cannot read it (`execute/unreadable title memory`).
pub const UNREADABLE: u64 = 0x10;
pub const BLUE: [u8; 4] = [0, 0, 255, 255];
/// [`crate::graphics_shader`]'s pixel output.
pub const RED: [u8; 4] = [255, 0, 0, 128];
pub const GREEN: [u8; 4] = [0, 255, 0, 255];

struct Scene {
    dev: Object,
    target: Com,
    _rtvs: Com,
    rtv: u64,
    vertices: Com,
    pipeline: Com,
    queue: Com,
    allocator: Com,
    fence: Com,
    signaled: u64,
}
impl Scene {
    fn new(dev: Object) -> Result<Self> {
        let target = attachment(dev, DXGI_FORMAT_R8G8B8A8_UNORM, 1, false)?;
        let (rtvs, rtv) = heap(dev, 2, 1)?;
        method!(dev,20,Object,*const c_void,u64=>())(dev, target.0, ptr::null(), rtv);
        let positions = [-1., -1., 0.5f32, 1., -1., 3., 0.5, 1., 3., -1., 0.5, 1.];
        let vertices = upload(
            dev,
            &positions
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        )?;
        let pipeline = pso(dev, &State::default(), 3)?;
        let queue = made(|o| {
            method!(dev,8,*const [u32;4],*const Guid,*mut Object=>i32)(dev, &[0; 4], &IUNK, o)
        })?;
        let allocator =
            made(|o| method!(dev,9,u32,*const Guid,*mut Object=>i32)(dev, 0, &IUNK, o))?;
        let fence =
            made(|o| method!(dev,36,u64,u32,*const Guid,*mut Object=>i32)(dev, 0, 0, &IUNK, o))?;
        Ok(Self {
            dev,
            target,
            _rtvs: rtvs,
            rtv,
            vertices,
            pipeline,
            queue,
            allocator,
            fence,
            signaled: 0,
        })
    }
    fn list(&self) -> Result<Com> {
        let dev = self.dev;
        made(|o| {
            method!(dev,12,u32,u32,Object,Object,*const Guid,*mut Object=>i32)(
                dev,
                0,
                0,
                self.allocator.0,
                ptr::null(),
                &IUNK,
                o,
            )
        })
    }
    fn clear(&self, l: Object, rgba: [u8; 4]) {
        let color = rgba.map(|c| f32::from(c) / 255.);
        method!(l,52,u64,*const [f32;4],u32,*const c_void=>())(l, self.rtv, &color, 0, ptr::null());
    }
    /// The draw state of [`crate::workload::raster::render`], and one draw of the full-target
    /// triangle from the vertex buffer at `at`.
    fn draw(&self, l: Object, at: u64) {
        method!(l,50,u32,*const u64,i32,*const u64=>())(l, 1, &self.rtv, 0, ptr::null());
        method!(l,20,u32=>())(l, 4);
        method!(l,21,u32,*const [f32;6]=>())(l, 1, &[0., 0., 16., 16., 0., 1.]);
        method!(l,22,u32,*const [i32;4]=>())(l, 1, &[0, 0, 16, 16]);
        method!(l,25,Object=>())(l, self.pipeline.0);
        let stream = Vertex {
            at,
            size: 48,
            stride: 16,
        };
        method!(l,48,u32,u32,*const Vertex=>())(l, 0, 1, &stream);
        method!(l,12,u32,u32,u32,u32=>())(l, 3, 1, 0, 0);
    }
    fn vertex_address(&self) -> u64 {
        method!(self.vertices.0,11,=>u64)(self.vertices.0)
    }
    /// Closes and executes `l`; with `wait`, signals the fence after it and waits for it.
    fn execute(&mut self, l: &Com, wait: bool) -> Result<()> {
        succeeded(method!(l.0,9,=>i32)(l.0))?;
        let q = self.queue.0;
        method!(q,10,u32,*const Object=>())(q, 1, &l.0);
        if wait {
            self.signaled += 1;
            succeeded(method!(q,14,Object,u64=>i32)(
                q,
                self.fence.0,
                self.signaled,
            ))?;
            fence_wait(self.fence.0, self.signaled)?;
        }
        Ok(())
    }
    /// PresentX of the target alone; its HRESULT.
    fn present(&self) -> i32 {
        let plane = Plane {
            token: 0,
            count: 1,
            resources: &self.target.0,
            source_rects: 0,
            destination: 0,
            color_space: 0,
            options: [0; 7],
        };
        let q = self.queue.0;
        method!(q,30,u32,*const Plane,*const c_void=>i32)(q, 1, &plane, ptr::null())
    }
}
fn all(pixels: &[u8], rgba: [u8; 4]) -> bool {
    !pixels.is_empty()
        && pixels
            .chunks_exact(4)
            .all(|p| p.iter().zip(rgba).all(|(&a, b)| a.abs_diff(b) <= 1))
}
fn first(pixels: &[u8]) -> &[u8] {
    &pixels[..pixels.len().min(4)]
}

/// Frame 1 clears to blue and presents. Frame 2 records a draw from an unreadable vertex buffer
/// (left out at capture), then the same draw from a valid one, which paints the target red: the
/// present must show red. Returns the two frames' bytes.
///
/// # Safety
/// The device must implement the base console ABI on the direct host, with an offscreen
/// present output installed.
pub unsafe fn omitted_then_drawn(dev: Object, presented: Presented<'_>) -> Result<Vec<u8>> {
    let mut s = Scene::new(dev)?;
    let l = s.list()?;
    s.clear(l.0, BLUE);
    s.execute(&l, true)?;
    succeeded(s.present())?;
    let (before, blue) = presented()?;
    ensure!(
        all(&blue, BLUE),
        "first frame {:?}, expected {BLUE:?}",
        first(&blue)
    );
    let l = s.list()?;
    s.draw(l.0, UNREADABLE);
    s.draw(l.0, s.vertex_address());
    s.execute(&l, true)?;
    succeeded(s.present())?;
    let (after, red) = presented()?;
    ensure!(after == before + 1, "presents {before} then {after}");
    ensure!(
        all(&red, RED),
        "frame after the left-out draw {:?}, expected {RED:?}",
        first(&red)
    );
    Ok([blue, red].concat())
}

/// Frame 1 clears to green and presents. Then a list copies a buffer past its end (the capture
/// refuses it and the queue stops) before a red draw. A third list draws red again and its
/// present must fail, leaving the last presented frame green. Returns the presented bytes.
///
/// # Safety
/// As [`omitted_then_drawn`]; the queue does not recover.
pub unsafe fn fatal_then_no_frame(dev: Object, presented: Presented<'_>) -> Result<Vec<u8>> {
    let mut s = Scene::new(dev)?;
    let l = s.list()?;
    s.clear(l.0, GREEN);
    s.execute(&l, true)?;
    succeeded(s.present())?;
    let (before, green) = presented()?;
    ensure!(
        all(&green, GREEN),
        "first frame {:?}, expected {GREEN:?}",
        first(&green)
    );
    let (small, large) = (buffer(dev, 256)?, buffer(dev, 4096)?);
    let l = s.list()?;
    // 4096 bytes out of a buffer of 256.
    method!(l.0,15,Object,u64,Object,u64,u64=>())(l.0, large.0, 0, small.0, 0, 4096);
    s.draw(l.0, s.vertex_address());
    s.execute(&l, false)?;
    let l = s.list()?;
    s.draw(l.0, s.vertex_address());
    s.execute(&l, false)?;
    let hr = s.present();
    ensure!(
        hr < 0,
        "a frame presented after the queue stopped ({hr:#x})"
    );
    let (after, last) = presented()?;
    ensure!(after == before, "presents {before} then {after}");
    ensure!(
        all(&last, GREEN),
        "the last presented frame changed: {:?}",
        first(&last)
    );
    Ok(last)
}
