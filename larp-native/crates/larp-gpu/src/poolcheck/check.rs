//! The pooled-target checker's rules, apart from the layer
//! (`crate::poolcheck` feeds them): no D3D12 here, so they are tested on
//! the CPU.
//!
//! A member of the alias pool holds what its last write left only until
//! the title takes it into use again (a barrier from the undefined layout,
//! or one with the discard flag) or gives it up (a barrier to the undefined
//! layout). On the console a member also loses its content when another
//! member mapped on one of its physical pages is written. larp may give
//! each member memory of its own, so a read the console would answer with
//! garbage reads old content here instead. These are the reads reported:
//! - a read of a member with no write since it was taken into use, given
//!   up, or made ([`Finding::Unwritten`]);
//! - a read of a member after another member that shares a physical page
//!   with it was written, later than its own last write
//!   ([`Finding::PeerWrote`]).

use std::collections::HashMap;

/// A physical page's name, as `crate::regions::pool_pages` gives it.
pub(crate) type Page = [usize; 2];

/// What a command or barrier does to a member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    /// A barrier from the undefined layout or with the discard flag.
    Take,
    /// A barrier to the undefined layout.
    GiveUp,
    /// A target, depth write, unordered access, copy or resolve destination.
    Write,
    /// A shader read, a depth read, a copy or resolve source.
    Read,
}

/// One use, in a list's recording order. `state`: the legacy state the
/// command asked (0 for a barrier); `pipeline`: the program bound when it
/// was recorded, if any.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub(crate) object: usize,
    pub(crate) what: Use,
    pub(crate) state: u32,
    pub(crate) pipeline: Option<std::sync::Arc<str>>,
}

/// A list's uses of members, kept while it is recorded and replayed at
/// each submission. A use the same as the list's last of that member is
/// left out: it changes nothing.
#[derive(Default)]
pub(crate) struct ListEvents {
    pub(crate) events: Vec<Event>,
    last: HashMap<usize, Use>,
    pub(crate) pipeline: Option<std::sync::Arc<str>>,
}

impl ListEvents {
    /// Notes `what` of `object`; whether it was kept.
    pub(crate) fn note(&mut self, object: usize, what: Use, state: u32) -> bool {
        if self.last.insert(object, what) == Some(what) {
            return false;
        }
        self.events.push(Event { object, what, state, pipeline: self.pipeline.clone() });
        true
    }

    pub(crate) fn clear(&mut self) {
        self.events.clear();
        self.last.clear();
        self.pipeline = None;
    }
}

/// A member as made: its title memory and its host copy's shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(crate) address: usize,
    pub(crate) end: usize,
    pub(crate) width: u64,
    pub(crate) height: u32,
    pub(crate) depth: u16,
    pub(crate) format: u32,
}

#[derive(Default)]
struct Member {
    shape: Shape,
    /// Written since it was taken into use, given up or made.
    written: bool,
    /// What made it unwritten last.
    since: Since,
    /// The order number of its last write.
    last_write: u64,
    /// Its physical pages, asked at its first use after a take (`None`:
    /// not known).
    pages: Option<Vec<Page>>,
    /// Findings of it, all and logged.
    found: u64,
    told: u32,
}

/// What a member's content was last made void by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Since {
    #[default]
    Made,
    Taken,
    GivenUp,
}

/// A read the console would answer with other content than larp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Finding {
    Unwritten { object: usize, shape: Shape, since: Since, state: u32, pipeline: Option<std::sync::Arc<str>> },
    PeerWrote { object: usize, shape: Shape, peer: usize, peer_shape: Shape, state: u32, pipeline: Option<std::sync::Arc<str>> },
}

/// The members and what was last written on each physical page.
#[derive(Default)]
pub(crate) struct Checker {
    members: HashMap<usize, Member>,
    /// Per page: the member that wrote it last, and the order number.
    writers: HashMap<Page, (usize, u64)>,
    order: u64,
    /// Since the start: reads before a write, reads after a peer's write,
    /// uses of members whose pages could not be asked.
    pub(crate) unwritten: u64,
    pub(crate) peer_wrote: u64,
    pub(crate) pages_unknown: u64,
}

/// The most findings of one member logged in full.
pub(crate) const TOLD_PER_MEMBER: u32 = 4;

impl Checker {
    pub(crate) fn member(&mut self, object: usize, shape: Shape) {
        self.members.insert(object, Member { shape, ..Default::default() });
    }

    pub(crate) fn gone(&mut self, object: usize) {
        self.members.remove(&object);
    }

    pub(crate) fn is_member(&self, object: usize) -> bool {
        self.members.contains_key(&object)
    }

    /// Applies `e`, in the order the lists run. `pages` asks a member's
    /// physical pages (`None`: cannot be said now). A finding, and whether
    /// it is one to log in full (the first [`TOLD_PER_MEMBER`] of its
    /// member).
    pub(crate) fn apply(
        &mut self, e: &Event, pages: &mut dyn FnMut(usize, usize) -> Option<Vec<Page>>,
    ) -> Option<(Finding, bool)> {
        let m = self.members.get_mut(&e.object)?;
        match e.what {
            Use::Take | Use::GiveUp => {
                m.written = false;
                m.since = if e.what == Use::Take { Since::Taken } else { Since::GivenUp };
                // The title maps pages again at a frame reset: asked anew.
                m.pages = None;
                None
            }
            Use::Write => {
                self.order += 1;
                m.written = true;
                m.last_write = self.order;
                let order = self.order;
                if m.pages.is_none() {
                    m.pages = pages(m.shape.address, m.shape.end);
                }
                match &m.pages {
                    Some(list) => {
                        for &p in list {
                            self.writers.insert(p, (e.object, order));
                        }
                    }
                    None => self.pages_unknown += 1,
                }
                None
            }
            Use::Read => {
                if !m.written {
                    m.found += 1;
                    let tell = m.told < TOLD_PER_MEMBER;
                    m.told += u32::from(tell);
                    self.unwritten += 1;
                    let f = Finding::Unwritten {
                        object: e.object,
                        shape: m.shape,
                        since: m.since,
                        state: e.state,
                        pipeline: e.pipeline.clone(),
                    };
                    return Some((f, tell));
                }
                if m.pages.is_none() {
                    m.pages = pages(m.shape.address, m.shape.end);
                }
                let Some(list) = &m.pages else {
                    self.pages_unknown += 1;
                    return None;
                };
                let last = m.last_write;
                let peer = list.iter().filter_map(|p| self.writers.get(p)).filter(|w| w.0 != e.object && w.1 > last).max_by_key(|w| w.1)?.0;
                let peer_shape = self.members.get(&peer).map(|p| p.shape).unwrap_or_default();
                let m = self.members.get_mut(&e.object)?;
                m.found += 1;
                let tell = m.told < TOLD_PER_MEMBER;
                m.told += u32::from(tell);
                self.peer_wrote += 1;
                // Reported once per peer write: the member reads its own
                // content from here on, as far as the checker goes.
                m.last_write = self.order;
                let f = Finding::PeerWrote { object: e.object, shape: m.shape, peer, peer_shape, state: e.state, pipeline: e.pipeline.clone() };
                Some((f, tell))
            }
        }
    }

    /// Members found at least once, and the findings of all of them.
    pub(crate) fn members_found(&self) -> (usize, u64) {
        self.members.values().filter(|m| m.found > 0).fold((0, 0), |(n, all), m| (n + 1, all + m.found))
    }
}

/// The undefined layout (`crate::barriers::LAYOUT_UNDEFINED`).
const LAYOUT_UNDEFINED: u32 = u32::MAX;

/// A title barrier entry from layout `before` to `after` (`flags`: the
/// entry's; bit 0 discards): the use it stands for, if any.
pub(crate) fn barrier_use(before: u32, after: u32, flags: u32) -> Option<Use> {
    if after == LAYOUT_UNDEFINED {
        Some(Use::GiveUp)
    } else if before == LAYOUT_UNDEFINED || flags & 1 != 0 {
        Some(Use::Take)
    } else {
        None
    }
}

/// `LARP_POOL_CHECK`'s value: on for `1`.
pub(crate) fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: usize = 0x1000;
    const B: usize = 0x2000;
    const SHARED: Page = [7, 7];

    fn shape(address: usize) -> Shape {
        Shape { address, end: address + 0x10000, width: 64, height: 64, depth: 1, format: 28 }
    }

    /// Two members on one physical page, as the title maps them.
    fn two() -> Checker {
        let mut c = Checker::default();
        c.member(A, shape(A));
        c.member(B, shape(B));
        c
    }

    fn pages(address: usize, _end: usize) -> Option<Vec<Page>> {
        Some(vec![SHARED, [address, 0]])
    }

    fn run(c: &mut Checker, list: &ListEvents) -> Vec<Finding> {
        list.events.iter().filter_map(|e| c.apply(e, &mut pages)).map(|f| f.0).collect()
    }

    #[test]
    fn read_after_take_without_write_is_found() {
        let mut c = two();
        let mut l = ListEvents::default();
        l.pipeline = Some("cs:taa".into());
        l.note(A, Use::Take, 0);
        l.note(A, Use::Read, 0xc0);
        let found = run(&mut c, &l);
        assert_eq!(found.len(), 1);
        match &found[0] {
            Finding::Unwritten { object, since, state, pipeline, .. } => {
                assert_eq!((*object, *since, *state), (A, Since::Taken, 0xc0));
                assert_eq!(pipeline.as_deref(), Some("cs:taa"));
            }
            f => panic!("{f:?}"),
        }
        assert_eq!(c.unwritten, 1);
    }

    #[test]
    fn write_then_read_is_clean() {
        let mut c = two();
        let mut l = ListEvents::default();
        l.note(A, Use::Take, 0);
        l.note(A, Use::Write, 0x4);
        l.note(A, Use::Read, 0x80);
        assert!(run(&mut c, &l).is_empty());
    }

    #[test]
    fn give_up_voids_the_content() {
        let mut c = two();
        let mut l = ListEvents::default();
        l.note(A, Use::Write, 0x4);
        l.note(A, Use::GiveUp, 0);
        l.note(A, Use::Read, 0x80);
        let found = run(&mut c, &l);
        assert!(matches!(found.as_slice(), [Finding::Unwritten { since: Since::GivenUp, .. }]));
    }

    #[test]
    fn read_after_peer_write_is_found_once() {
        let mut c = two();
        let mut l = ListEvents::default();
        l.note(A, Use::Write, 0x4);
        l.note(B, Use::Take, 0);
        l.note(B, Use::Write, 0x8);
        l.note(A, Use::Read, 0x80);
        let found = run(&mut c, &l);
        match found.as_slice() {
            [Finding::PeerWrote { object, peer, .. }] => assert_eq!((*object, *peer), (A, B)),
            f => panic!("{f:?}"),
        }
        // The next read of A, with no new peer write, is not found again.
        let mut again = ListEvents::default();
        again.note(A, Use::Read, 0x80);
        assert!(run(&mut c, &again).is_empty());
        assert_eq!(c.peer_wrote, 1);
    }

    #[test]
    fn own_write_after_peer_write_is_clean() {
        let mut c = two();
        let mut l = ListEvents::default();
        l.note(B, Use::Write, 0x4);
        l.note(A, Use::Write, 0x4);
        l.note(A, Use::Read, 0x80);
        assert!(run(&mut c, &l).is_empty());
    }

    #[test]
    fn lists_replay_in_submission_order() {
        // Recorded B first, submitted A first: the order that counts is
        // the submission's.
        let mut c = two();
        let mut first = ListEvents::default();
        first.note(A, Use::Take, 0);
        first.note(A, Use::Write, 0x4);
        let mut second = ListEvents::default();
        second.note(A, Use::Read, 0x80);
        assert!(run(&mut c, &first).is_empty());
        assert!(run(&mut c, &second).is_empty());
        // Resubmitting the reader after a new take finds it.
        let mut take = ListEvents::default();
        take.note(A, Use::Take, 0);
        assert!(run(&mut c, &take).is_empty());
        assert_eq!(run(&mut c, &second).len(), 1);
    }

    #[test]
    fn repeated_uses_are_noted_once_and_others_ignored() {
        let mut l = ListEvents::default();
        assert!(l.note(A, Use::Read, 0x80));
        assert!(!l.note(A, Use::Read, 0x80));
        assert!(l.note(A, Use::Write, 0x4));
        assert!(l.note(A, Use::Read, 0x80));
        assert_eq!(l.events.len(), 3);
        let mut c = Checker::default();
        // Not a member: nothing.
        assert!(run(&mut c, &l).is_empty());
        l.clear();
        assert!(l.events.is_empty() && l.pipeline.is_none());
    }

    #[test]
    fn findings_are_told_in_full_a_few_times_per_member() {
        let mut c = two();
        let e = Event { object: A, what: Use::Read, state: 0x80, pipeline: None };
        let told: Vec<bool> = (0..6).map(|_| c.apply(&e, &mut pages).unwrap().1).collect();
        assert_eq!(told, [true, true, true, true, false, false]);
        assert_eq!(c.members_found(), (1, 6));
    }

    #[test]
    fn unknown_pages_skip_the_peer_rule_only() {
        let mut c = two();
        let mut none = |_: usize, _: usize| None;
        let w = Event { object: A, what: Use::Write, state: 0x4, pipeline: None };
        let r = Event { object: A, what: Use::Read, state: 0x80, pipeline: None };
        assert!(c.apply(&w, &mut none).is_none());
        assert!(c.apply(&r, &mut none).is_none());
        assert_eq!(c.pages_unknown, 2);
        let take = Event { object: A, what: Use::Take, state: 0, pipeline: None };
        c.apply(&take, &mut none);
        assert!(c.apply(&r, &mut none).is_some());
    }

    #[test]
    fn gone_members_are_ignored() {
        let mut c = two();
        c.gone(A);
        assert!(!c.is_member(A));
        let r = Event { object: A, what: Use::Read, state: 0x80, pipeline: None };
        assert!(c.apply(&r, &mut pages).is_none());
    }

    #[test]
    fn barrier_entries_map_to_uses() {
        const U: u32 = LAYOUT_UNDEFINED;
        assert_eq!(barrier_use(U, 2, 0), Some(Use::Take));
        assert_eq!(barrier_use(6, 2, 1), Some(Use::Take));
        assert_eq!(barrier_use(2, U, 0), Some(Use::GiveUp));
        assert_eq!(barrier_use(U, U, 0), Some(Use::GiveUp));
        assert_eq!(barrier_use(2, 6, 0), None);
    }

    #[test]
    fn the_switch_is_off_unless_one() {
        assert!(!switch_on(None));
        assert!(!switch_on(Some("")));
        assert!(!switch_on(Some("0")));
        assert!(switch_on(Some("1")));
        assert!(switch_on(Some(" 1\n")));
    }
}
