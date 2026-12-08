use super::*;
use std::time::{Duration, Instant};

pub(super) const SAVED: &[Native] = &[Native::Vehicle, Native::Exists, Native::Coords, Native::Heading,
    Native::Collision, Native::SetCoords, Native::SetHeading];

pub(super) const WAYPOINT: &[Native] = &[Native::WaypointActive, Native::WaypointCoords, Native::Ground];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Entity(pub(super) [u64; 2]);
impl Entity {
    fn from(ret: [u64; 4]) -> Option<Self> {
        (ret[0] != 0 || ret[1] != 0).then_some(Self([ret[0], ret[1]]))
    }
}

fn pack([x,y,z]: [f32; 3]) -> [u64; 2] {
    [u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32), u64::from(z.to_bits())]
}
fn unpack([xy,z,..]: [u64; 4]) -> Option<[f32; 3]> {
    let xyz = [xy as u32, (xy >> 32) as u32, z as u32].map(f32::from_bits);
    xyz.iter().all(|v| v.is_finite()).then_some(xyz)
}

impl Bindings {
    pub(super) fn ped(&self) -> Option<Entity> { Entity::from(self.call(Native::Ped, &[])) }
    pub(super) fn vehicle(&self, Entity([a,b]): Entity) -> Option<Entity> {
        Entity::from(self.call(Native::Vehicle, &[a,b,0]))
    }
    pub(super) fn mover(&self) -> Option<Entity> {
        let me = self.ped()?;
        Some(self.vehicle(me).unwrap_or(me))
    }
    fn position(&self, mover: Entity) -> Option<Position> {
        let [a,b] = mover.0;
        if self.call(Native::Exists, &[a,b])[0] == 0 { return None; }
        let xyz = unpack(self.call(Native::Coords, &[a,b,0]))?.map(f64::from);
        let h = f32::from_bits(self.call(Native::Heading, &[a,b])[0] as u32);
        Some(Position { xyz, heading: h.is_finite().then(|| h.rem_euclid(std::f32::consts::TAU)) })
    }
    fn ground(&self, x: f32, y: f32) -> Option<f32> {
        #[repr(align(16))]
        struct Output([f32; 4]);
        let mut found = Output([0.; 4]);
        let mut normal = Output([0.; 4]);
        let [xy,z] = pack([x,y,1000.]);
        let ok = self.call(Native::Ground, &[xy,z,found.0.as_mut_ptr() as u64,normal.0.as_mut_ptr() as u64])[0];
        (ok != 0 && found.0[0].is_finite()).then_some(found.0[0])
    }
}

impl Turn<'_> {
    fn set_coords(&self, mover: Entity, xyz: [f32; 3]) -> Result<(), &'static str> {
        let [a,b] = mover.0;
        let [xy,z] = pack(xyz);
        self.mutate(mover, Native::SetCoords, &[a,b,xy,z,0,0,0,0,u64::from((-1f32).to_bits())])
    }
    fn set_heading(&self, mover: Entity, heading: Option<f32>) -> Result<(), &'static str> {
        let [a,b] = mover.0;
        if let Some(h) = heading { self.mutate(mover, Native::SetHeading, &[a,b,u64::from(h.to_bits())])?; }
        Ok(())
    }
}

enum Kind { Undo, Probe { origin: Option<Position> } }

struct Job {
    kind: Kind,
    mover: Entity, dest: Position, start: Instant, due: Instant, attempts: u8,
}
#[derive(Default)]
pub(super) struct Moves { undo: VecDeque<Position>, job: Option<Job> }

const INTERVAL: Duration = Duration::from_millis(50);
impl Moves {
    pub(super) fn active(&self) -> bool { self.job.is_some() }
    pub(super) fn cancel(&mut self) -> bool { self.job.take().is_some() }
    fn remember(&mut self, origin: Position) {
        if self.undo.len() == 10 { self.undo.pop_front(); }
        self.undo.push_back(origin);
    }
    pub(super) fn start(&mut self, pick: Move, turn: &Turn<'_>, now: Instant) -> Result<Option<Outcome>, &'static str> {
        let b = turn.bindings;
        let Some(mover) = b.mover() else { return Err("Player not available.") };
        match pick {
            Move::Save => Ok(Some(Outcome::Position(b.position(mover)))),
            Move::Saved(dest) => {
                let xyz = dest.xyz.map(|v| v as f32);
                if !xyz.iter().all(|v| v.is_finite()) || dest.heading.is_some_and(|h| !h.is_finite()) {
                    return Err("Invalid bookmark coordinates.");
                }
                let Some(origin) = b.position(mover) else { return Err("Origin not available.") };
                turn.mutate(mover, Native::Collision, &pack(xyz))?;
                turn.set_coords(mover, xyz)?;
                self.remember(origin);
                turn.set_heading(mover, dest.heading)?;
                Ok(Some(note("Moved to bookmark.")))
            }
            Move::Undo => {
                let Some(&dest) = self.undo.back() else { return Err("No teleport to undo.") };
                self.advance(Job { kind: Kind::Undo, mover, dest, start: now, due: now, attempts: 0 }, turn, now)
            }
            Move::Waypoint => {
                if b.call(Native::WaypointActive, &[])[0] == 0 { return Err("No active waypoint."); }
                let Some(origin) = b.position(mover) else { return Err("Origin not available.") };
                let Some(xyz) = unpack(b.call(Native::WaypointCoords, &[])) else { return Err("Invalid waypoint.") };
                let dest = Position { xyz: xyz.map(f64::from), heading: None };
                self.advance(Job { kind: Kind::Probe { origin: Some(origin) }, mover, dest, start: now, due: now, attempts: 0 }, turn, now)
            }
        }
    }
    pub(super) fn step(&mut self, turn: &Turn<'_>, now: Instant) -> Result<Option<Outcome>, &'static str> {
        let Some(job) = self.job.take() else { return Ok(None) };
        turn.check(job.mover)?;
        self.advance(job, turn, now)
    }
    fn advance(&mut self, mut job: Job, turn: &Turn<'_>, now: Instant) -> Result<Option<Outcome>, &'static str> {
        let b = turn.bindings;
        let elapsed = now.duration_since(job.start);
        let [x,y,z] = job.dest.xyz.map(|v| v as f32);
        match &mut job.kind {
            Kind::Undo => {
                if elapsed >= Duration::from_secs(3) { return Err("Undo timed out."); }
                if now >= job.due {
                    turn.mutate(job.mover, Native::Collision, &pack([x,y,z]))?;
                    turn.set_coords(job.mover, [x,y,z])?;
                    // While a job is active, no new pick can change the stack.
                    if job.attempts == 0 { self.undo.pop_back(); }
                    turn.set_heading(job.mover, job.dest.heading)?;
                    if elapsed >= Duration::from_millis(200) && b.call(Native::Loaded, &job.mover.0)[0] != 0 {
                        return Ok(Some(note("Teleport undone.")));
                    }
                    job.attempts += 1;
                    if job.attempts == 60 { return Err("Undo timed out."); }
                    job.due = now + INTERVAL;
                }
            }
            Kind::Probe { origin } => {
                let expired = elapsed >= Duration::from_secs(4) || job.attempts == 80;
                if expired {
                    if z > 1.0 {
                        turn.set_coords(job.mover, [x,y,z+1.])?;
                        return Ok(Some(note("Ground not found; used waypoint height.")));
                    }
                    return Err("Ground not found; no final placement.");
                }
                if now >= job.due {
                    turn.mutate(job.mover, Native::Collision, &pack([x,y,800.]))?;
                    let ground = b.ground(x,y);
                    turn.set_coords(job.mover, [x,y,ground.map_or(800., |h| h+1.)])?;
                    if let Some(p) = origin.take() { self.remember(p); }
                    if ground.is_some() { return Ok(Some(note("Moved to waypoint ground."))); }
                    job.attempts += 1;
                    job.due = now + INTERVAL;
                }
            }
        }
        self.job = Some(job);
        Ok(None)
    }
}
