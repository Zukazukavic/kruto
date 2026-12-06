//! SM 6.6 inline ray queries (`RayQuery`, DXR 1.1) against a host
//! acceleration structure: the `dx.op` calls 178 to 215. State access is
//! valid only after Proceed has exposed a candidate or CommittedStatus has
//! identified a triangle.
//!
//! Part of hardware ray tracing (`VICTORY_NATIVE_RT=1`, [`super::native_rt`],
//! off by default). The lift of the title's traversal loops
//! (`rayquery_lift`, `rayquery_lower`) makes queries with it, and so do the
//! replay kernels (`rt_replay`) and the tests. A shader that allocates one
//! gets the `RAYTRACING_1_1` flag and feature bit; no other shader changes.
//!
//! From foxhound PR #40 (47deda8, commit 50c773a by Dastano), there from
//! aleksesipenko/VIctory-RTX d9e411e, adapted from maren-halv/VIctory-DXR @
//! cd87189 (both GPL-3.0). [`TopLevelView`] is this fork's.

/// A top-level structure a lifted traversal traces, for the host: the root
/// SRV slot the translation reads it from, and where the title keeps the
/// descriptor of its own structure that stands behind it. The host works
/// out the descriptor's heap index when it binds the draw or dispatch
/// (`heap index = (table start + byte_offset + (constant << shift)) / 32`,
/// the table start in bytes as in the user data, 32 bytes a descriptor),
/// finds the host structure built for the title's one and binds its address
/// as the root SRV `t<slot>` of `ROOT_CBV_SPACE`.
///
/// Upstream (foxhound PR #40) has the translation read the structure from
/// the view heap at the title's index and the host write a view of its own
/// structure there. Here it is a root SRV: a structure view in the view
/// heap hung the RTX 5090 under vkd3d-proton 71cae09 (Xid 109, 2026-11-29).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TopLevelView {
    /// [`super::SLOT_TLAS_0`], [`super::SLOT_TLAS_1`] or [`super::SLOT_TLAS_2`].
    pub slot: u8,
    /// The title's root parameter whose descriptor table holds the
    /// descriptor; `None`: the view heap itself (`ResourceDescriptorHeap`),
    /// which starts at byte 0.
    pub table_slot: Option<u8>,
    /// Bytes from the table's first descriptor to this one.
    pub byte_offset: u32,
    /// A root constant added to the byte offset: the title's root parameter
    /// of the constants, the dword in it and the count it is shifted left by.
    pub index: Option<(u8, u32, u8)>,
}

impl TopLevelView {
    /// The index in the view heap of the title's descriptor, as the
    /// translated program would have computed it from its user data:
    /// `table_start` gives the byte offset in the heap of the first
    /// descriptor of the table bound at a root parameter (the descriptor
    /// index times 32, what the user data holds for a table) and `constant`
    /// a dword of the root constants at a root parameter. `None` where
    /// either is not bound.
    pub fn heap_index(
        &self,
        table_start: impl FnOnce(u8) -> Option<u32>,
        constant: impl FnOnce(u8, u32) -> Option<u32>,
    ) -> Option<u32> {
        let start = match self.table_slot {
            Some(slot) => table_start(slot)?,
            None => 0,
        };
        let index = match self.index {
            Some((slot, dword, shift)) => constant(slot, dword)? << (shift & 31),
            None => 0,
        };
        Some(start.wrapping_add(self.byte_offset).wrapping_add(index) >> 5)
    }
}

#[cfg(test)]
mod tests {
    use super::TopLevelView;

    /// The heap index of a top level's descriptor from what is bound, in the
    /// program's own arithmetic (32 bits, 32 bytes a descriptor).
    #[test]
    fn a_top_levels_heap_index_from_the_bound_table_and_constants() {
        let view = |table_slot, byte_offset, index| TopLevelView { slot: 251, table_slot, byte_offset, index };
        let table = |slot: u8| (slot == 3).then_some(100 * 32);
        let constants = |slot: u8, dword: u32| (slot == 0).then_some([7, 96][dword as usize]);
        // The second descriptor of the table at root parameter 3, which starts at index 100.
        assert_eq!(view(Some(3), 32, None).heap_index(table, constants), Some(101));
        // A fixed place in the view heap.
        assert_eq!(view(None, 96, None).heap_index(table, constants), Some(3));
        // The table's entry a root constant counts: in descriptors, and in bytes.
        assert_eq!(view(Some(3), 0, Some((0, 0, 5))).heap_index(table, constants), Some(107));
        assert_eq!(view(Some(3), 64, Some((0, 1, 0))).heap_index(table, constants), Some(105));
        assert_eq!(view(None, 0, Some((0, 0, 5))).heap_index(table, constants), Some(7));
        // Nothing bound at the table's or the constants' root parameter: not known.
        assert_eq!(view(Some(4), 32, None).heap_index(table, constants), None);
        assert_eq!(view(Some(3), 0, Some((1, 0, 5))).heap_index(table, constants), None);
    }
}

/// DXIL SM 6.6 `RayQuery` state query opcodes (`dx.op.rayQuery_State*`).
pub(super) mod rq_op {
    pub const COMMITTED_STATUS: u32 = 184;
    pub const CANDIDATE_TYPE: u32 = 185;
    pub const CANDIDATE_OBJECT_TO_WORLD_3X4: u32 = 186;
    pub const COMMITTED_OBJECT_TO_WORLD_3X4: u32 = 188;
    pub const COMMITTED_WORLD_TO_OBJECT_3X4: u32 = 189;
    pub const CANDIDATE_TRIANGLE_FRONT_FACE: u32 = 191;
    pub const COMMITTED_TRIANGLE_FRONT_FACE: u32 = 192;
    pub const CANDIDATE_TRIANGLE_BARYCENTRICS: u32 = 193;
    pub const COMMITTED_TRIANGLE_BARYCENTRICS: u32 = 194;
    pub const CANDIDATE_TRIANGLE_RAY_T: u32 = 199;
    pub const COMMITTED_RAY_T: u32 = 200;
    pub const CANDIDATE_INSTANCE_INDEX: u32 = 201;
    pub const CANDIDATE_INSTANCE_ID: u32 = 202;
    pub const CANDIDATE_GEOMETRY_INDEX: u32 = 203;
    pub const CANDIDATE_PRIMITIVE_INDEX: u32 = 204;
    pub const COMMITTED_INSTANCE_INDEX: u32 = 207;
    pub const COMMITTED_INSTANCE_ID: u32 = 208;
    pub const COMMITTED_GEOMETRY_INDEX: u32 = 209;
    pub const COMMITTED_PRIMITIVE_INDEX: u32 = 210;
    pub const CANDIDATE_INSTANCE_CONTRIBUTION: u32 = 214;
    pub const COMMITTED_INSTANCE_CONTRIBUTION: u32 = 215;
}

use super::bitcode::{Attr, V};
use super::shader::{Shader, flags};

#[derive(Clone, Copy)]
pub(super) struct Ray {
    pub origin: [V; 3],
    pub t_min: V,
    pub direction: [V; 3],
    pub t_max: V,
    pub mask: V,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RayQuery(V);

pub(super) enum Intersection {
    Candidate,
    Committed,
}

pub(super) struct TriangleHit {
    pub t: V,
    pub uv: [V; 2],
    pub instance: V,
    pub index: V,
    pub contribution: V,
    pub geometry: V,
    pub primitive: V,
    pub front: V,
}

impl RayQuery {
    pub fn allocate(s: &mut Shader, flags: u32) -> Self {
        s.flags |= flags::RAYTRACING_1_1;
        let flags = s.m.i32(flags);
        Self(s.op(
            s.entry,
            "allocateRayQuery",
            Attr::NoUnwind,
            s.t.i32,
            178,
            &[flags],
        ))
    }

    pub fn trace(self, s: &mut Shader, b: usize, tlas: V, flags: V, ray: Ray) {
        let [ox, oy, oz] = ray.origin;
        let [dx, dy, dz] = ray.direction;
        s.op(
            b,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            s.t.void,
            179,
            &[
                self.0, tlas, flags, ray.mask, ox, oy, oz, ray.t_min, dx, dy, dz, ray.t_max,
            ],
        );
    }

    pub fn proceed(self, s: &mut Shader, b: usize) -> V {
        s.op(
            b,
            "rayQuery_Proceed.i1",
            Attr::NoUnwind,
            s.t.i1,
            180,
            &[self.0],
        )
    }

    pub fn abort(self, s: &mut Shader, b: usize) {
        s.op(
            b,
            "rayQuery_Abort",
            Attr::NoUnwind,
            s.t.void,
            181,
            &[self.0],
        );
    }

    pub fn commit_triangle(self, s: &mut Shader, b: usize) {
        s.op(
            b,
            "rayQuery_CommitNonOpaqueTriangleHit",
            Attr::NoUnwind,
            s.t.void,
            182,
            &[self.0],
        );
    }

    pub fn candidate_type(self, s: &mut Shader, b: usize) -> V {
        self.integer(s, b, rq_op::CANDIDATE_TYPE)
    }

    pub fn status(self, s: &mut Shader, b: usize) -> V {
        self.integer(s, b, rq_op::COMMITTED_STATUS)
    }

    pub(super) fn integer(self, s: &mut Shader, b: usize, opcode: u32) -> V {
        s.op(
            b,
            "rayQuery_StateScalar.i32",
            Attr::ReadOnly,
            s.t.i32,
            opcode,
            &[self.0],
        )
    }

    pub(super) fn scalar_bit(self, s: &mut Shader, b: usize, op: u32) -> V {
        s.op(
            b,
            "rayQuery_StateScalar.i1",
            Attr::ReadOnly,
            s.t.i1,
            op,
            &[self.0],
        )
    }

    pub(super) fn scalar_float(self, s: &mut Shader, b: usize, op: u32) -> V {
        s.op(
            b,
            "rayQuery_StateScalar.f32",
            Attr::ReadOnly,
            s.t.f32,
            op,
            &[self.0],
        )
    }

    pub(super) fn vector(self, s: &mut Shader, b: usize, op: u32, component: u8) -> V {
        let c = s.m.i8(component);
        s.op(
            b,
            "rayQuery_StateVector.f32",
            Attr::ReadOnly,
            s.t.f32,
            op,
            &[self.0, c],
        )
    }

    pub(super) fn matrix(self, s: &mut Shader, b: usize, op: u32, row: u32, col: u8) -> V {
        let r = s.m.i32(row);
        let c = s.m.i8(col);
        s.op(
            b,
            "rayQuery_StateMatrix.f32",
            Attr::ReadOnly,
            s.t.f32,
            op,
            &[self.0, r, c],
        )
    }

    pub fn triangle(self, s: &mut Shader, b: usize, state: Intersection) -> TriangleHit {
        use rq_op::*;
        let (t, uv, id, index, contribution, geometry, primitive, front) = match state {
            Intersection::Candidate => (
                CANDIDATE_TRIANGLE_RAY_T,
                CANDIDATE_TRIANGLE_BARYCENTRICS,
                CANDIDATE_INSTANCE_ID,
                CANDIDATE_INSTANCE_INDEX,
                CANDIDATE_INSTANCE_CONTRIBUTION,
                CANDIDATE_GEOMETRY_INDEX,
                CANDIDATE_PRIMITIVE_INDEX,
                CANDIDATE_TRIANGLE_FRONT_FACE,
            ),
            Intersection::Committed => (
                COMMITTED_RAY_T,
                COMMITTED_TRIANGLE_BARYCENTRICS,
                COMMITTED_INSTANCE_ID,
                COMMITTED_INSTANCE_INDEX,
                COMMITTED_INSTANCE_CONTRIBUTION,
                COMMITTED_GEOMETRY_INDEX,
                COMMITTED_PRIMITIVE_INDEX,
                COMMITTED_TRIANGLE_FRONT_FACE,
            ),
        };
        TriangleHit {
            t: self.scalar_float(s, b, t),
            uv: std::array::from_fn(|n| self.vector(s, b, uv, n as u8)),
            instance: self.integer(s, b, id),
            index: self.integer(s, b, index),
            contribution: self.integer(s, b, contribution),
            geometry: self.integer(s, b, geometry),
            primitive: self.integer(s, b, primitive),
            front: self.scalar_bit(s, b, front),
        }
    }
}
