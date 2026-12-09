//! `LARP_HUD_PLACEMENT` and `LARP_HUD_SCALE` opt into experimental radar
//! layout when placement is set to screen edges. An indirect write or a mixed
//! overlay update can occasionally leave the displayed picture stretched incorrectly.
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

static EDGES: AtomicBool = AtomicBool::new(false);
static SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LIVE: AtomicBool = AtomicBool::new(false);
static ACTIVE_STAGE: AtomicU64 = AtomicU64::new(0);

/// Destination of a texture use, for HUD metadata only. Synchronization and
/// copyback still track the entire resource, including for non-base writes.
#[derive(Clone, Copy)]
pub(crate) enum HudWrite {
    ReadOnly,
    /// Synchronize a potential writer; its actual effect is reported after recording.
    AfterRecord,
    All,
    Subresource(u32),
    IncludesBase(bool),
}

impl HudWrite {
    pub(crate) fn includes_base(self) -> bool {
        matches!(self, Self::All | Self::Subresource(0) | Self::IncludesBase(true))
    }
}

/// Effect of a recorded command on the base picture. Guest lists replay
/// these at submission; the object-upload queue applies its own on send.
pub(crate) enum PictureWrite {
    Partial,
    CorrectedDraw,
    Replace(Option<Arc<crate::resource::HostTexture>>),
}

impl PictureWrite {
    pub(crate) fn apply(&self, plane: &PlaneContent) {
        match self {
            Self::Partial => plane.written(),
            Self::CorrectedDraw => plane.corrected_draw(),
            Self::Replace(source) => plane.replace_from(source.as_ref().map(|s| &s.hud_content)),
        }
    }
}

/// A whole-plane copy carries the corrected picture, not just its layout bit.
/// Presenting any copy marks that picture consumed. Each surface keeps the
/// pixels (and layout) until its own next write.
#[derive(Default)]
pub(crate) struct PlaneContent(Mutex<Option<Arc<AtomicBool>>>);

/// Identity captured with the layout. A delayed compositor must not consume
/// whatever has since replaced the pixels in the original title resource.
#[derive(Clone, Default)]
pub(crate) struct Picture(Option<Arc<AtomicBool>>);

impl Picture {
    pub(crate) fn corrected(&self) -> bool { self.0.is_some() }

    pub(crate) fn consume(&self) {
        if let Some(shown) = &self.0 { shown.store(true, Ordering::Release); }
    }
}

impl PlaneContent {
    pub(crate) fn written(&self) {
        let mut picture = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if picture.as_ref().is_some_and(|shown| shown.load(Ordering::Acquire)) {
            *picture = None;
        }
    }

    pub(crate) fn corrected_draw(&self) {
        let mut picture = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if picture.as_ref().is_none_or(|shown| shown.load(Ordering::Acquire)) {
            *picture = Some(Arc::default());
        }
    }

    /// None for a clear or a copy from untracked pixels. If the source has
    /// already been shown, the destination starts a fresh corrected picture.
    pub(crate) fn replace_from(&self, source: Option<&Self>) {
        let picture = source.and_then(|s| s.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .map(|shown| if shown.load(Ordering::Acquire) { Arc::default() } else { shown });
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = picture;
    }

    pub(crate) fn picture(&self) -> Picture {
        Picture(self.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    #[cfg(test)]
    pub(crate) fn presented(&self) -> bool {
        let picture = self.picture();
        picture.consume();
        picture.corrected()
    }
}

/// Does this copy replace the base plane rather than patching some texels?
/// With no box the API copies the selected source mip or placed footprint.
pub(crate) fn whole_region(
    subresource: u32, at: [u32; 3], dest: [u32; 2], source: [u32; 2], region: Option<[u32; 6]>,
) -> bool {
    if subresource != 0 || at != [0; 3] { return false; }
    match region {
        None => source == dest,
        Some([l, t, front, r, b, back]) => {
            back.saturating_sub(front) == 1 && [r.saturating_sub(l), b.saturating_sub(t)] == dest
        }
    }
}

/// Walk horizontal bands, not pixels. Once a row is covered it stays covered
/// until the first contributing rectangle ends.
pub(crate) fn whole_clear([width, height]: [i32; 2], rects: Option<&[windows::Win32::Foundation::RECT]>) -> bool {
    let Some(rects) = rects else { return true };
    if rects.iter().any(|r| r.left <= 0 && r.top <= 0 && r.right >= width && r.bottom >= height) { return true; }
    if rects.len() < 2 { return false; }
    let mut rects = rects.to_vec();
    rects.sort_unstable_by_key(|r| r.left);
    let mut y = 0;
    while y < height {
        let (mut x, mut bottom) = (0, height);
        for r in &rects {
            if r.top > y || r.bottom <= y || r.right <= x { continue; }
            if r.left > x { break; }
            x = r.right;
            bottom = bottom.min(r.bottom);
            if x >= width { break; }
        }
        if x < width { return false; }
        y = bottom;
    }
    true
}

pub fn enable_live(stage: (u32, u32)) {
    set_active_virtual_size(stage);
    LIVE.store(true, Ordering::Release);
}

pub fn live() -> bool {
    LIVE.load(Ordering::Acquire)
}

pub fn set_active_virtual_size(stage: (u32, u32)) {
    ACTIVE_STAGE.store(u64::from(stage.0) | u64::from(stage.1) << 32, Ordering::Release);
}

pub fn active_virtual_size() -> Option<(u32, u32)> {
    let value = ACTIVE_STAGE.load(Ordering::Acquire);
    (value != 0).then_some((value as u32, (value >> 32) as u32))
}

pub fn ask_placement(value: f64) {
    EDGES.store(value == 1.0, Ordering::Relaxed);
}

pub fn ask_scale(value: f64) {
    let value = if value.is_finite() { value.clamp(0.5, 1.5) as f32 } else { 1.0 };
    SCALE.store(value.to_bits(), Ordering::Relaxed);
}

/// `LARP_EXPERIMENTAL_VIRTUAL_HUD=1`: the experimental virtual HUD, read
/// once for the run. Every reader of the switch asks here, so all agree.
pub fn virtual_hud() -> bool {
    !FIXED.load(Ordering::Acquire) && virtual_hud_requested()
}

static FIXED: AtomicBool = AtomicBool::new(false);

/// Commit the fixed-layout profile without mutating the process environment.
/// True once if the host should report an overridden virtual-HUD request.
pub fn use_fixed_layout() -> bool {
    !FIXED.swap(true, Ordering::AcqRel) && virtual_hud_requested()
}

fn virtual_hud_requested() -> bool {
    static VIRTUAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VIRTUAL.get_or_init(|| {
        let value = std::env::var("LARP_EXPERIMENTAL_VIRTUAL_HUD").ok();
        virtual_hud_said(value.as_deref())
    })
}

fn virtual_hud_said(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// The fixed-layout correction is experimental. Only edge placement opts in;
/// a scale choice alone never tags a centered picture. Freeze before recording.
#[derive(Clone, Copy)]
struct Correction { output: (u32, u32), scale: f32 }

static CORRECTION: std::sync::OnceLock<Option<Correction>> = std::sync::OnceLock::new();

fn correction(output: Option<(u32, u32)>, edges: bool, virtual_layout: bool, scale: f32) -> Option<Correction> {
    let (w, h) = output?;
    (edges && !virtual_layout && h != 0 && u64::from(w) * 9 > u64::from(h) * 16)
        .then_some(Correction { output: (w, h), scale })
}

pub(crate) fn freeze() {
    CORRECTION.get_or_init(|| correction(larp_core::NATIVE_OUTPUT.get().copied(), selected_edges(),
        virtual_hud(), f32::from_bits(SCALE.load(Ordering::Relaxed))));
}

pub(crate) fn active() -> bool { CORRECTION.get().is_some_and(Option::is_some) }

/// Virtual dimensions used for layout. A larger virtual surface makes the
/// authored UI proportionally smaller when the title maps it to the output.
/// The centered mode uses the 16:9 authored stage, while the edge mode
/// spans the actual output aspect ratio.
pub(crate) fn virtual_size(output: (u32, u32), edges: bool, scale: f32) -> Option<(u32, u32)> {
    let (width, height) = output;
    if width == 0 || height == 0 || !scale.is_finite() || !(0.5..=1.5).contains(&scale) {
        return None;
    }
    let base_height = 2160.0_f64 / f64::from(scale);
    let base_width = if edges {
        base_height * f64::from(width) / f64::from(height)
    } else {
        base_height * 16.0 / 9.0
    };
    if base_width > 16384.0 || base_height > 16384.0 {
        return None;
    }
    Some((base_width.round() as u32, base_height.round() as u32))
}

/// Whether the screen-edge layout was selected for this run.
pub fn selected_edges() -> bool {
    EDGES.load(Ordering::Relaxed)
}

/// Read the choices fixed for this run before title initialization.
pub fn selected_virtual_size(output: (u32, u32)) -> Option<(u32, u32)> {
    virtual_size(
        output,
        EDGES.load(Ordering::Relaxed),
        f32::from_bits(SCALE.load(Ordering::Relaxed)),
    )
}

pub(crate) fn viewport(
    original: crate::d3d12::D3D12_VIEWPORT,
    minimap: bool,
) -> Option<crate::d3d12::D3D12_VIEWPORT> {
    let &Correction { output: (width, height), scale } = CORRECTION.get()?.as_ref()?;
    let (stage_width, stage_height) = virtual_size((width, height), false, 1.0)?;
    let ratio = (height as f32 * stage_width as f32) / (width as f32 * stage_height as f32);
    let scale = if minimap { scale } else { 1.0 };
    let edges = minimap;
    virtual_size((width, height), edges, scale)?;
    let left = if edges { 0.0 } else { 1920.0 * (1.0 - ratio) };
    Some(crate::d3d12::D3D12_VIEWPORT {
        TopLeftX: left,
        TopLeftY: 2160.0 * (1.0 - scale),
        Width: 3840.0 * ratio * scale,
        Height: 2160.0 * scale,
        ..original
    })
}


#[cfg(test)]
mod tests {
    use super::{virtual_hud_said, virtual_size};

    #[test]
    fn only_native_wide_fixed_layout_edges_enable_tracking() {
        let active = |output, edges, virt, scale| super::correction(output, edges, virt, scale).is_some();
        assert!(active(Some((3440,1440)), true, false, 1.0));
        assert!(!active(Some((3440,1440)), false, false, 0.75));
        assert!(!active(Some((3440,1440)), true, true, 1.0));
        for output in [None, Some((2560,1440)), Some((1920,1200)), Some((3440,0))] {
            assert!(!active(output, true, false, 1.0));
        }
    }

    #[test]
    fn reusing_a_presented_surface_does_not_inherit_its_prior_frames_correction() {
        let content = super::PlaneContent::default();
        content.corrected_draw(); // submitted HUD draw
        content.written(); // another draw in the same HUD pass
        assert!(content.presented());
        assert!(content.presented()); // no intervening write
        content.written(); // the target is reused, without a corrected draw
        assert!(!content.presented());
    }

    #[test]
    fn rewriting_the_producer_after_its_copy_was_presented_starts_a_picture() {
        let a = super::PlaneContent::default();
        let b = super::PlaneContent::default();
        a.corrected_draw();
        b.replace_from(Some(&a)); // CopyResource A -> B
        a.written(); // still building the same picture
        assert!(b.presented());
        a.written(); // ordinary draw, no clear
        b.replace_from(Some(&a));
        assert!(!b.presented());
    }

    #[test]
    fn a_full_region_of_plain_pixels_replaces_the_unpresented_hud() {
        let a = super::PlaneContent::default();
        a.corrected_draw();
        let plane = [3840, 2160];
        let plain = super::PlaneContent::default();
        let copy = |index, at, extent, region, source| {
            a.written();
            if super::whole_region(index, at, plane, extent, region) { a.replace_from(source); }
        };
        // Partial writes and a copy to a different subresource are not replacements.
        copy(1, [0; 3], plane, None, None);
        copy(0, [0; 3], plane, Some([0, 0, 0, 3840, 2160, 0]), None);
        copy(0, [1, 0, 0], [3839, 2160], None, None);
        copy(0, [0; 3], plane, Some([0, 0, 0, 100, 100, 1]), None);
        let snapshot = super::PlaneContent::default();
        snapshot.replace_from(Some(&a));
        // A box from a larger plain texture covers the whole plane, before first present.
        copy(0, [0; 3], [4096, 2304], Some([1, 2, 0, 3841, 2162, 1]), Some(&plain));
        assert!(!a.presented());
        assert!(snapshot.presented());
        // A boxless full texture copy transfers layout; a full buffer footprint clears it.
        copy(0, [0; 3], plane, None, Some(&snapshot));
        a.written();
        assert!(a.presented());
        copy(0, [0; 3], plane, None, None);
        assert!(!a.presented());
    }

    #[test]
    fn clear_rectangles_must_cover_the_plane_without_holes() {
        use windows::Win32::Foundation::RECT;
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let size = [3840, 2160];
        assert!(super::whole_clear(size, None));
        assert!(super::whole_clear(size, Some(&[rect(0, 0, 3840, 2160)])));
        let mut tiles = [rect(0, 0, 2000, 1300), rect(1999, 0, 3840, 2160), rect(0, 1300, 1999, 2160)];
        assert!(super::whole_clear(size, Some(&tiles)));
        tiles[2].top += 1;
        assert!(!super::whole_clear(size, Some(&tiles)));
    }

    /// cmd keeps the space in `set LARP_EXPERIMENTAL_VIRTUAL_HUD=1 && larp ...`.
    #[test]
    fn the_virtual_hud_switch_ignores_surrounding_whitespace() {
        for on in ["1", "1 ", " 1", "1\r\n"] {
            assert!(virtual_hud_said(Some(on)), "{on:?} turns it on");
        }
        for off in ["0", "", " ", "10", "on"] {
            assert!(!virtual_hud_said(Some(off)), "{off:?} leaves it off");
        }
        assert!(!virtual_hud_said(None));
    }

    #[test]
    fn virtual_dimensions_preserve_layout_across_aspects_and_scales() {
        assert_eq!(virtual_size((3440, 1440), false, 1.0), Some((3840, 2160)));
        assert_eq!(virtual_size((3440, 1440), true, 1.0), Some((5160, 2160)));
        assert_eq!(virtual_size((3440, 1440), true, 0.75), Some((6880, 2880)));
        assert_eq!(virtual_size((5120, 1440), true, 1.0), Some((7680, 2160)));
        assert_eq!(virtual_size((2560, 1440), true, 1.0), Some((3840, 2160)));
        assert_eq!(virtual_size((0, 1440), true, 1.0), None);
        assert_eq!(virtual_size((3440, 1440), true, f32::NAN), None);
        assert_eq!(virtual_size((16384, 360), true, 0.5), None);
    }
}
