//! Indexed dword reads from the immutable data at the end of a shader.
//! Only replace a PC with a relative byte offset when every use of the resulting
//! address pair is accounted for. In particular it must never reach a raw BDA load.
use super::*;
use crate::shader::ir::{Inst, ValDef};
use std::collections::HashSet;

type Site = (usize, usize);

#[derive(Default)]
pub(super) struct Table {
    pub producers: HashSet<Site>,
    pub loads: HashSet<Site>,
    pub base: u32,
    pub len: u32,
    pub var: u32,
}

fn def(f: &Func, value: Src) -> Option<(Site, &Inst)> {
    let Src::Val(v) = value else { return None };
    let ValDef::Inst { block, index } = f.vals[v.0 as usize].def else {
        return None;
    };
    let inst = &f.blocks[block].insts[index];
    (inst.dsts.first()?.1 == v).then_some(((block, index), inst))
}

fn same_exec(a: &Inst, b: &Inst) -> bool {
    let mask = |i: &Inst| {
        [Reg::ExecLo, Reg::ExecHi].map(|r| i.imps.iter().find(|x| x.0 == r).map(|x| x.1))
    };
    mask(a)[0].is_some() && mask(a) == mask(b)
}

fn pair(f: &Func, load: &Inst) -> Option<(Site, Site, u32)> {
    let [addr] = load.srcs.as_slice() else {
        return None;
    };
    let [lo, hi] = addr[..] else { return None };
    let ((ls, l), (hs, h)) = (def(f, lo)?, def(f, hi)?);
    let vector = match load.instr.name() {
        "s_load_dword" => false,
        "global_load_dword" if !load.instr.mem.lds && !load.instr.mem.tfe => true,
        _ => return None,
    };
    if load.dsts.len() != 1 || load.instr.mem.offset != 0 || ls.0 != hs.0 {
        return None;
    }
    let (lop, hop) = if vector {
        ("v_add_co_u32", "v_add_co_ci_u32")
    } else {
        ("s_add_u32", "s_addc_u32")
    };
    if l.instr.name() != lop || h.instr.name() != hop {
        return None;
    }
    let base = l.srcs.iter().find_map(|s| match s[..] {
        [Src::CodeLo(b)] => Some(b),
        _ => None,
    })?;
    if !h.srcs.iter().any(|s| s.as_slice() == [Src::CodeHi]) {
        return None;
    }
    let carry: Vec<_> = l.dsts.iter().skip(1).map(|d| Src::Val(d.1)).collect();
    let linked = if vector {
        h.srcs.get(2) == Some(&carry) && !carry.is_empty()
    } else {
        carry.len() == 1 && h.imps.contains(&(Reg::Scc, carry[0]))
    };
    linked.then_some((ls, hs, base))
}

impl Table {
    pub fn make(f: &Func, s: &Structured, code: &[u8], g: &mut Gen) -> R<Self> {
        let mut t = Self::default();
        if code.is_empty() {
            return Ok(t);
        }
        let mut allowed = HashSet::new(); // (consumer site, address or carry value)
        let mut tagged = HashSet::new();
        let mut first = u32::MAX;
        for (b, blk) in f.blocks.iter().enumerate() {
            for (k, i) in blk.insts.iter().enumerate() {
                let Some((ls, hs, base)) = pair(f, i) else {
                    continue;
                };
                // With different EXEC masks the high and low halves may describe different addresses.
                if ls.0 != b {
                    continue;
                }
                let (l, h) = (&blk.insts[ls.1], &blk.insts[hs.1]);
                if i.instr.name() == "global_load_dword" && !(same_exec(l, h) && same_exec(h, i)) {
                    continue;
                }
                t.producers.extend([ls, hs]);
                t.loads.insert((b, k));
                first = first.min(base & !3);
                for &(_, v) in l.dsts.iter().chain(&h.dsts) {
                    tagged.insert(v);
                }
                for &(_, v) in &l.dsts[1..] {
                    allowed.insert((hs, v));
                }
                allowed.insert(((b, k), l.dsts[0].1));
                allowed.insert(((b, k), h.dsts[0].1));
            }
        }
        if t.loads.is_empty() {
            return Ok(t);
        }
        let escaped = |msg: &str| {
            SpirvError::Unsupported(Unsupported {
                chunk: 9,
                op: format!("shader code address {msg}"),
            })
        };
        let tainted = |src: Src| matches!(src,Src::Val(v) if tagged.contains(&v));
        for (b, blk) in f.blocks.iter().enumerate() {
            if blk
                .phis
                .iter()
                .flat_map(|p| &p.args)
                .any(|(_, s)| tainted(*s))
                || matches!(&blk.term, Term::Branch{cond,..} if cond.iter().any(|(_,s)|tainted(*s)))
            {
                return Err(escaped("used by control flow"));
            }
            for (k, i) in blk.insts.iter().enumerate() {
                let unhandled = |src: Src| matches!(src,Src::Val(v) if tagged.contains(&v) && !allowed.contains(&((b,k),v)));
                if i.srcs.iter().flatten().any(|&v| unhandled(v))
                    || i.imps.iter().any(|&(r, v)| {
                        unhandled(v)
                            && !(matches!(r, Reg::V(_))
                                && (s.guards[b][k] == Guard::Proved
                                    || def(f, v)
                                        .is_some_and(|((db, _), d)| db == b && same_exec(i, d)))
                                && i.dsts.iter().any(|d| d.0 == r))
                    })
                {
                    return Err(escaped(&format!(
                        "used by {} at +{:#x}",
                        i.instr.name(),
                        i.instr.at
                    )));
                }
            }
        }
        let bytes = code
            .get(first as usize..)
            .ok_or_else(|| escaped("past the code"))?;
        // A single SPIR-V instruction (OpConstantComposite) has a 16-bit word count.
        if bytes.is_empty() || bytes.len().div_ceil(4) > 65532 {
            return Err(escaped("has an unsupported table size"));
        }
        let data: Vec<_> = bytes
            .chunks(4)
            .map(|chunk| {
                let mut w = [0; 4];
                w[..chunk.len()].copy_from_slice(chunk);
                g.k(u32::from_le_bytes(w))
            })
            .collect();
        t.len = data.len() as u32;
        t.base = first;
        let (tu, n) = (g.t_u32(), g.k(t.len));
        let ty = g.m.global(Op::TypeArray, None, &[tu, n]);
        let init = g.m.global(Op::ConstantComposite, Some(ty), &data);
        let ptr = g.t_ptr(StorageClass::Private, ty);
        t.var = g.m.global_var(ptr, StorageClass::Private, Some(init));
        g.m.name(t.var, "code_table");
        Ok(t)
    }
    pub fn load(&self, g: &mut Gen, lo: u32, hi: u32) -> u32 {
        let (tu, tb) = (g.t_u32(), g.t_bool());
        let (base, shift, last, zero) = (g.k(self.base), g.k(2), g.k(self.len - 1), g.k(0));
        let rel = g.op(Op::ISub, tu, &[lo, base]);
        let idx = g.op(Op::ShiftRightLogical, tu, &[rel, shift]);
        let fits = g.op(Op::ULessThanEqual, tb, &[idx, last]);
        let low = g.op(Op::IEqual, tb, &[hi, zero]);
        let valid = g.op(Op::LogicalAnd, tb, &[fits, low]);
        let idx = g.select(valid, idx, last);
        let ptr = g.t_ptr(StorageClass::Private, tu);
        let p = g.op(Op::AccessChain, ptr, &[self.var, idx]);
        g.load(tu, p)
    }
}
