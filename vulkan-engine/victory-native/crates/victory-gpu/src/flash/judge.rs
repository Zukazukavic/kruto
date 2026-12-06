//! Which frames are a flash, from the frames as grids of mean colours.
//!
//! A frame is cut into [`ACROSS`] x [`DOWN`] cells and each cell is its mean
//! colour. A cell flashed when it stood still, then moved away from what it
//! was in the frame before by more than [`Limits::change`] in one of its
//! channels (brighter, darker or another hue: a cell of sky near white has no
//! room to get brighter), was still away in the last frame of the flash, and
//! one to [`Limits::frames`] frames later is back where it was. "Stood
//! still" and "back" are the same measure: no further from the frame before
//! the flash than [`Limits::back`] percent of how far the cell went.
//! Frames are a flash when [`Limits::cells`] or more such cells touch each
//! other (a side or a corner): the whole picture, or a patch of it.
//!
//! What this leaves out, and why:
//! - a cut: every cell changes and none comes back;
//! - a fade: no cell moves far enough from one frame to the next, and the
//!   darkest frame of a quick one down and up again did not come out of a
//!   picture that stood still;
//! - a moving camera or a moving thing: a cell goes on changing the same way,
//!   so two frames on it is further from where it was, not back;
//! - noise: a cell's mean hardly moves, and lone cells are not a group.
//!
//! What it takes for a flash and is none of the renderer's: a shot one to
//! three frames long between two frames of another, a lamp of the scene that
//! blinks that fast, a thing that crosses the picture in a frame.

use std::collections::VecDeque;

/// Cells across and down.
pub(super) const ACROSS: usize = 32;
pub(super) const DOWN: usize = 18;
pub(super) const CELLS: usize = ACROSS * DOWN;

/// A frame: the mean colour (red, green, blue, each 0 to 255) of its cells,
/// row by row.
pub(super) type Grid = Vec<[f32; 3]>;

/// What counts as a flash (`VICTORY_FLASH_WATCH_*`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Limits {
    /// A cell changed: one of its channels' means moved by more (of 255).
    pub(super) change: f32,
    /// So many cells that changed and came back, touching each other.
    pub(super) cells: usize,
    /// A cell came back: it is no further from the frame before the flash
    /// than this many percent of how far it went.
    pub(super) back: f32,
    /// The longest flash, in frames.
    pub(super) frames: usize,
    /// Flashes told of in a run, at most.
    pub(super) most: u32,
    /// No flash is told of within this many frames of the one before.
    pub(super) apart: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { change: 16.0, cells: 4, back: 33.0, frames: 3, most: 40, apart: 30 }
    }
}

impl Limits {
    /// The limits as the variables say them: `get` gives a variable's text by
    /// the end of its name (`VICTORY_FLASH_WATCH_<name>`). What is unset or
    /// unreadable keeps its default.
    pub(super) fn from(get: impl Fn(&str) -> Option<String>) -> Limits {
        fn read<T: std::str::FromStr>(text: Option<String>, unset: T) -> T {
            text.and_then(|v| v.trim().parse().ok()).unwrap_or(unset)
        }
        let d = Limits::default();
        Limits {
            change: read(get("CHANGE"), d.change).clamp(1.0, 255.0),
            cells: read(get("CELLS"), d.cells).clamp(1, CELLS),
            back: read(get("BACK"), d.back).clamp(1.0, 90.0),
            frames: read(get("FRAMES"), d.frames).clamp(1, 4),
            most: read(get("MOST"), d.most),
            apart: read(get("APART"), d.apart),
        }
    }

    /// Frames kept to judge and to save: the one before a flash, the longest
    /// flash, the one after.
    pub(super) fn kept(&self) -> usize {
        self.frames + 2
    }
}

/// A flash found.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Flash {
    /// How many frames it lasted.
    pub(super) frames: usize,
    /// Cells that changed and came back, anywhere in the picture.
    pub(super) cells: usize,
    /// Of them, those of the largest group that touch each other.
    pub(super) group: usize,
    /// That group's box, in cells: left, top, right, bottom (the last two
    /// are the cells after it).
    pub(super) boxed: [usize; 4],
    /// How far that group's cells went (the channel that moved most, of
    /// 255): their mean and the largest.
    pub(super) mean: f32,
    pub(super) largest: f32,
    /// How much brighter the group was in the flash's first frame, as the
    /// mean of the three channels (negative: darker).
    pub(super) brighter: f32,
}

impl Flash {
    /// The group's box in pixels of a picture `width` x `height`: left, top,
    /// right, bottom.
    pub(super) fn pixels(&self, width: u32, height: u32) -> [u32; 4] {
        let [left, top, right, bottom] = self.boxed;
        let x = |cell: usize| (cell * width as usize / ACROSS) as u32;
        let y = |cell: usize| (cell * height as usize / DOWN) as u32;
        [x(left), y(top), x(right), y(bottom)]
    }
}

/// How far a cell is from another: the channel that differs most.
fn far(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0, f32::max)
}

/// Whether `flash` (one frame or more, in order) is a flash between
/// `before` and `after`. `earlier`: the frame before `before`, if it was
/// seen.
pub(super) fn judge(earlier: Option<&Grid>, before: &Grid, flash: &[&Grid], after: &Grid, limits: &Limits) -> Option<Flash> {
    let (first, last) = (flash.first()?, flash.last()?);
    if [before, after].iter().chain(flash.iter()).chain(earlier.iter()).any(|g| g.len() != CELLS) {
        return None;
    }
    // How far each cell went, for the cells that went and came back; 0 for
    // the others.
    let went: Vec<f32> = (0..CELLS)
        .map(|c| {
            let went = far(&before[c], &first[c]);
            let back = went * limits.back / 100.0;
            let flashed = went > limits.change
                && earlier.is_none_or(|earlier| far(&earlier[c], &before[c]) <= back)
                && far(&before[c], &last[c]) > back
                && far(&before[c], &after[c]) <= back;
            if flashed { went } else { 0.0 }
        })
        .collect();
    let cells = went.iter().filter(|&&w| w > 0.0).count();
    if cells < limits.cells {
        return None;
    }
    // The largest group of such cells that touch.
    let mut seen = [false; CELLS];
    let mut largest: Vec<usize> = Vec::new();
    for start in 0..CELLS {
        if seen[start] || went[start] == 0.0 {
            continue;
        }
        seen[start] = true;
        let mut group = vec![start];
        let mut next = 0;
        while let Some(&c) = group.get(next) {
            next += 1;
            let (x, y) = ((c % ACROSS) as i32, (c / ACROSS) as i32);
            for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= ACROSS as i32 || ny >= DOWN as i32 {
                    continue;
                }
                let n = ny as usize * ACROSS + nx as usize;
                if !seen[n] && went[n] > 0.0 {
                    seen[n] = true;
                    group.push(n);
                }
            }
        }
        if group.len() > largest.len() {
            largest = group;
        }
    }
    if largest.len() < limits.cells {
        return None;
    }
    let mut boxed = [usize::MAX, usize::MAX, 0, 0];
    let (mut sum, mut most, mut light) = (0.0f32, 0.0f32, 0.0f32);
    for &c in &largest {
        let (x, y) = (c % ACROSS, c / ACROSS);
        boxed = [boxed[0].min(x), boxed[1].min(y), boxed[2].max(x + 1), boxed[3].max(y + 1)];
        sum += went[c];
        most = most.max(went[c]);
        light += (0..3).map(|i| first[c][i] - before[c][i]).sum::<f32>() / 3.0;
    }
    let n = largest.len() as f32;
    Some(Flash {
        frames: flash.len(),
        cells,
        group: largest.len(),
        boxed,
        mean: sum / n,
        largest: most,
        brighter: light / n,
    })
}

/// The frames as they come, and the flashes told of so far.
pub(super) struct Watcher {
    limits: Limits,
    /// The last frames that followed each other, the oldest first.
    last: VecDeque<(u64, Grid)>,
    told: u32,
    /// The last frame of the flash told of last.
    last_flash: Option<u64>,
}

impl Watcher {
    pub(super) fn new(limits: Limits) -> Watcher {
        Watcher { limits, last: VecDeque::new(), told: 0, last_flash: None }
    }

    /// Frame `frame` has come. If it ends a flash: the flash's first frame
    /// and what it was (the shortest that fits). Frames that do not follow
    /// the one before start afresh.
    pub(super) fn frame(&mut self, frame: u64, grid: Grid) -> Option<(u64, Flash)> {
        if self.last.back().is_some_and(|(before, _)| before + 1 != frame) {
            self.last.clear();
        }
        self.last.push_back((frame, grid));
        // (One more than is saved: the frame before the one before.)
        while self.last.len() > self.limits.kept() + 1 {
            self.last.pop_front();
        }
        if self.stopped() {
            return None;
        }
        let have = self.last.len();
        let grids: Vec<&Grid> = self.last.iter().map(|(_, g)| g).collect();
        for frames in 1..=self.limits.frames.min(have.saturating_sub(2)) {
            let before = have - 2 - frames;
            let earlier = before.checked_sub(1).map(|e| grids[e]);
            let first = frame - frames as u64;
            if self.last_flash.is_some_and(|told| first <= told + self.limits.apart) {
                continue;
            }
            if let Some(flash) = judge(earlier, grids[before], &grids[before + 1..have - 1], grids[have - 1], &self.limits) {
                self.told += 1;
                self.last_flash = Some(frame - 1);
                return Some((first, flash));
            }
        }
        None
    }

    /// Whether as many flashes were told of as a run tells of.
    pub(super) fn stopped(&self) -> bool {
        self.told >= self.limits.most
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of one colour.
    fn flat(level: f32) -> Grid {
        vec![[level; 3]; CELLS]
    }

    /// A picture of stripes `wide` cells wide that stands `shift` cells to
    /// the right: a camera that pans.
    fn stripes(shift: usize, wide: usize) -> Grid {
        (0..CELLS).map(|c| if ((c % ACROSS) + shift) / wide % 2 == 0 { [40.0; 3] } else { [200.0, 180.0, 90.0] }).collect()
    }

    /// `grid` with the cells of a block set to `colour`.
    fn with_block(mut grid: Grid, [left, top, right, bottom]: [usize; 4], colour: [f32; 3]) -> Grid {
        for y in top..bottom {
            for x in left..right {
                grid[y * ACROSS + x] = colour;
            }
        }
        grid
    }

    /// The flashes a watcher with `limits` tells of in `frames`, numbered
    /// from 100: each as its first frame and what it was.
    fn told(limits: Limits, frames: &[Grid]) -> Vec<(u64, Flash)> {
        let mut watcher = Watcher::new(limits);
        frames.iter().enumerate().filter_map(|(i, g)| watcher.frame(100 + i as u64, g.clone())).collect()
    }

    fn firsts(frames: &[Grid]) -> Vec<(u64, usize)> {
        told(Limits::default(), frames).into_iter().map(|(first, flash)| (first, flash.frames)).collect()
    }

    /// The whole picture twice as bright for one frame: the fog that went
    /// bright in frame 1660.
    #[test]
    fn the_whole_picture_brighter_for_one_frame_is_a_flash() {
        let frames = [flat(50.0), flat(50.0), flat(100.0), flat(50.0), flat(50.0)];
        let found = told(Limits::default(), &frames);
        assert_eq!(found.len(), 1);
        let (first, flash) = &found[0];
        assert_eq!((*first, flash.frames, flash.cells, flash.group), (102, 1, CELLS, CELLS));
        assert_eq!(flash.boxed, [0, 0, ACROSS, DOWN]);
        assert_eq!((flash.mean, flash.largest, flash.brighter), (50.0, 50.0, 50.0));
        assert_eq!(flash.pixels(2560, 1440), [0, 0, 2560, 1440]);
    }

    /// Lightning that dies away over three frames is one flash of three,
    /// told of once.
    #[test]
    fn a_flash_of_three_frames_is_told_of_once() {
        let frames = [flat(60.0), flat(60.0), flat(200.0), flat(150.0), flat(110.0), flat(62.0), flat(60.0), flat(60.0)];
        assert_eq!(firsts(&frames), vec![(102, 3)]);
        // Two frames: the shortest that fits is told of.
        let frames = [flat(60.0), flat(200.0), flat(140.0), flat(60.0), flat(60.0)];
        assert_eq!(firsts(&frames), vec![(101, 2)]);
        // Longer than the longest flash: none.
        let frames = [flat(60.0), flat(200.0), flat(200.0), flat(200.0), flat(200.0), flat(60.0), flat(60.0)];
        assert_eq!(firsts(&frames), vec![]);
    }

    /// A patch in the middle of a bright picture that shows something else
    /// for a frame: the bad texture. Its box says where.
    #[test]
    fn a_block_of_cells_that_changes_for_a_frame_is_a_flash() {
        let sky = flat(120.0);
        let bad = with_block(sky.clone(), [14, 7, 18, 11], [30.0, 160.0, 30.0]);
        let found = told(Limits::default(), &[sky.clone(), sky.clone(), bad, sky.clone()]);
        assert_eq!(found.len(), 1);
        let (first, flash) = &found[0];
        assert_eq!((*first, flash.frames, flash.cells, flash.group), (102, 1, 16, 16));
        assert_eq!(flash.boxed, [14, 7, 18, 11]);
        assert_eq!(flash.pixels(2560, 1440), [1120, 560, 1440, 880]);
        assert_eq!(flash.largest, 90.0);
        // (Green went up by 40, red and blue down by 90.)
        assert!((flash.brighter + 140.0 / 3.0).abs() < 1e-3);
    }

    /// Sky at 225 has 30 levels left to get brighter by; a patch of it that
    /// goes white, goes darker or changes its hue for a frame all count.
    #[test]
    fn a_cell_near_white_can_still_flash() {
        let sky = vec![[225.0, 228.0, 235.0]; CELLS];
        for colour in [[255.0; 3], [200.0, 203.0, 210.0], [235.0, 228.0, 205.0]] {
            let lit = with_block(sky.clone(), [20, 1, 26, 4], colour);
            let found = told(Limits::default(), &[sky.clone(), lit, sky.clone()]);
            assert_eq!(found.len(), 1, "{colour:?}");
            assert_eq!((found[0].1.group, found[0].1.boxed), (18, [20, 1, 26, 4]), "{colour:?}");
        }
    }

    /// A camera cut changes every cell and does not come back.
    #[test]
    fn a_cut_is_no_flash() {
        let (a, b) = (stripes(0, 3), with_block(flat(150.0), [0, 9, ACROSS, DOWN], [20.0, 90.0, 60.0]));
        assert_eq!(firsts(&[a.clone(), a.clone(), b.clone(), b.clone(), b.clone(), b.clone(), b]), vec![]);
        // Nor does a cut to black and, later than a flash lasts, back.
        let frames = [a.clone(), a.clone(), flat(0.0), flat(0.0), flat(0.0), flat(0.0), a.clone(), a];
        assert_eq!(firsts(&frames), vec![]);
    }

    /// A fade to black and back moves no cell far enough in a frame; a quick
    /// one does, but its darkest frame comes out of a picture that was
    /// moving already.
    #[test]
    fn a_fade_is_no_flash() {
        let level = |i: usize| 120.0 - 120.0 * (1.0 - (i as f32 - 12.0).abs() / 12.0);
        let slow: Vec<Grid> = (0..25).map(|i| flat(level(i))).collect();
        assert_eq!(firsts(&slow), vec![]);
        // 40 levels a frame, down and up again at once.
        let fast: Vec<Grid> = [200.0, 160.0, 120.0, 80.0, 40.0, 0.0, 40.0, 80.0, 120.0, 160.0, 200.0].map(flat).to_vec();
        assert_eq!(firsts(&fast), vec![]);
    }

    /// A camera that pans moves the edges across cells: those cells change
    /// by a lot each frame and go on changing.
    #[test]
    fn steady_motion_is_no_flash() {
        let frames: Vec<Grid> = (0..24).map(|i| stripes(i, 6)).collect();
        assert_eq!(firsts(&frames), vec![]);
        // A flash over the pan is one all the same: the cells the edges
        // did not cross come back.
        let mut lit = frames.clone();
        lit[10] = lit[10].iter().map(|c| c.map(|v| (v + 50.0).min(255.0))).collect();
        assert_eq!(firsts(&lit), vec![(110, 1)]);
    }

    /// Grain: every cell a few levels off each frame. And lone cells that
    /// flash far apart are not a group.
    #[test]
    fn noise_is_no_flash() {
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 65536.0 * 12.0 - 6.0
        };
        let frames: Vec<Grid> = (0..40).map(|_| (0..CELLS).map(|_| [110.0 + noise(), 130.0 + noise(), 90.0 + noise()]).collect()).collect();
        assert_eq!(firsts(&frames), vec![]);
        let calm = flat(100.0);
        let mut sparks = calm.clone();
        for (x, y) in [(2, 2), (12, 5), (25, 3), (7, 14), (30, 16)] {
            sparks[y * ACROSS + x] = [250.0; 3];
        }
        assert_eq!(firsts(&[calm.clone(), sparks.clone(), calm.clone()]), vec![]);
        // Three in a row are fewer than four; four across a corner are a group.
        let three = with_block(calm.clone(), [5, 5, 8, 6], [250.0; 3]);
        assert_eq!(firsts(&[calm.clone(), three.clone(), calm.clone()]), vec![]);
        let four = with_block(three, [8, 6, 9, 7], [250.0; 3]);
        assert_eq!(firsts(&[calm.clone(), four, calm]), vec![(101, 1)]);
    }

    /// Frames that were not all seen are not compared across the gap.
    #[test]
    fn a_missing_frame_starts_afresh() {
        let mut watcher = Watcher::new(Limits::default());
        assert!(watcher.frame(10, flat(50.0)).is_none());
        assert!(watcher.frame(11, flat(100.0)).is_none());
        // (12 was not seen: 13 is not "the frame after the flash".)
        assert!(watcher.frame(13, flat(50.0)).is_none());
        assert!(watcher.frame(14, flat(100.0)).is_none());
        assert_eq!(watcher.frame(15, flat(50.0)).map(|f| f.0), Some(14));
    }

    /// None within `apart` frames of the last one, `most` in a run, and
    /// then it says it has stopped.
    #[test]
    fn flashes_are_told_of_apart_and_not_for_ever() {
        // A flash every fourth frame.
        let frames: Vec<Grid> = (0..200).map(|i| flat(if i % 4 == 2 { 180.0 } else { 60.0 })).collect();
        let limits = Limits { most: 3, apart: 30, ..Limits::default() };
        let mut watcher = Watcher::new(limits);
        let mut found = Vec::new();
        let mut stopped_at = None;
        for (i, g) in frames.iter().enumerate() {
            found.extend(watcher.frame(i as u64, g.clone()).map(|f| f.0));
            if watcher.stopped() && stopped_at.is_none() {
                stopped_at = Some(i);
            }
        }
        // (The first after 2 that is more than 30 frames behind it is 34.)
        assert_eq!(found, vec![2, 34, 66]);
        assert_eq!(stopped_at, Some(67));
        // Without the distance every one is told of, once.
        let limits = Limits { most: 1000, apart: 0, ..Limits::default() };
        assert_eq!(told(limits, &frames).len(), 50);
    }

    #[test]
    fn limits_are_read_from_their_variables() {
        assert_eq!(Limits::from(|_| None), Limits::default());
        assert_eq!(
            Limits::default(),
            Limits { change: 16.0, cells: 4, back: 33.0, frames: 3, most: 40, apart: 30 }
        );
        let said = Limits::from(|name| {
            Some(match name { "CHANGE" => " 24.5 ", "CELLS" => "9", "BACK" => "junk", "FRAMES" => "9", "MOST" => "5", _ => "0" }.to_owned())
        });
        assert_eq!(said, Limits { change: 24.5, cells: 9, back: 33.0, frames: 4, most: 5, apart: 0 });
        assert_eq!((Limits::default().kept(), said.kept()), (5, 6));
    }
}
