//! Prove which guest pages simple GLOBAL instructions need before a queue can
//! be held across a remap. An address depending on a GPU load needs a different
//! residency contract. Refuse it before issuing the dispatch.
use super::*;
use victory_shader::{
    NativeProgram, RootType,
    gfx10::{Encoding, Fields, NULL, Operand},
    ir::{EXEC, Inst, Program, Reg},
    resource::{MEMORY, Resources},
};

#[derive(Clone, Copy)]
pub struct Word {
    slot: u8,
    index: usize,
}
#[derive(Clone, Copy)]
pub struct Access {
    low: Word,
    high: Word,
    offset: i16,
    bytes: usize,
    pub write: bool,
    /// Not in the program's first block: it may not run (a branch not taken, a loop of no
    /// turns). See [`Access::needed`].
    pub conditional: bool,
}
impl Access {
    pub(crate) fn page(
        &self,
        args: &std::collections::BTreeMap<u8, crate::vulkan::commands::Arg>,
    ) -> Result<usize> {
        let word = |w: Word| -> Result<u32> {
            let Some(crate::vulkan::commands::Arg::Constants(v)) = args.get(&w.slot) else {
                bail!("raw-address-constant")
            };
            v.get(w.index).copied().context("raw-address-constant")
        };
        let at = u64::from(word(self.low)?) | u64::from(word(self.high)?) << 32;
        let addr = at
            .checked_add_signed(i64::from(self.offset))
            .context("raw-address-overflow")?;
        let page = addr >> 16;
        ensure!(
            page > 0 && page < u64::from(victory_shader::emit::MEMORY_PAGES - 1),
            "raw-address-outside-directory"
        );
        ensure!(
            addr.is_multiple_of(4) && ((addr & 65535) as usize) + self.bytes <= 65536,
            "unaligned-or-cross-page-global-access"
        );
        Ok((page << 16) as usize)
    }
    /// The page a submission binds for this access ([`Access::page`]). A conditional access
    /// whose address names no page this host can bind (no address yet, a null pointer the
    /// branch around it tests, a page crossing) binds none: its directory entry stays empty, and
    /// should a lane reach it after all the program notes the page in its fault buffer, which
    /// the host reads after the dispatch and refuses as `unresolved-shader-address` (the
    /// queue stops; nothing wrong is presented as right).
    pub(crate) fn needed(
        &self,
        args: &std::collections::BTreeMap<u8, crate::vulkan::commands::Arg>,
    ) -> Result<Option<usize>> {
        match self.page(args) {
            Ok(page) => Ok(Some(page)),
            Err(_) if self.conditional => Ok(None),
            Err(e) => Err(e),
        }
    }
}
/// The raw-address accesses (GLOBAL instructions) of a program, each with the root-constant
/// dwords its address comes from.
///
/// An address is proved when both dwords of the access's address registers were set by
/// `v_mov_b32` from user SGPRs on entry that hold root constants. The program may branch and
/// loop: values are SSA, so the move that wrote an address register is the one instruction
/// that defines its value wherever it is, and it dominates the access. The move must have run
/// with the access's EXEC, or with the EXEC the program started with (every lane of the wave);
/// otherwise lanes it skipped keep an older value. An address joined from two paths (a phi),
/// computed, or loaded from memory is refused (`unproved-raw-address`, `raw-vaddr-source`).
///
/// An access outside the first block may not run ([`Access::conditional`]); its page is bound
/// when the root constants name one (a superset of what the dispatch touches).
pub(super) fn prove(p: &Program, n: &NativeProgram, res: &Resources) -> Result<Vec<Access>> {
    let mut accesses = Vec::new();
    let mut defs: Option<std::collections::HashMap<victory_shader::ir::Value, (usize, usize)>> = None;
    let exec = |i: &Inst| [i.read(Reg::S(EXEC)), i.read(Reg::S(EXEC + 1))];
    let entry_exec = [Reg::S(EXEC), Reg::S(EXEC + 1)]
        .map(|r| p.inputs.iter().find(|i| i.0 == r).map(|i| i.1));
    for &((block, i), ref a) in &res.scalar {
        if a.param != MEMORY {
            continue;
        }
        // The structure builder's programs (`plan_for` leaves them out): their root parameters
        // are in memory, not root constants.
        ensure!(
            !victory_shader::spill::is_spilled(n),
            "raw-address-spilled-user-data"
        );
        let defs = defs.get_or_insert_with(|| {
            let mut defs = std::collections::HashMap::new();
            for (b, blk) in p.blocks.iter().enumerate() {
                for (k, inst) in blk.insts.iter().enumerate() {
                    for w in &inst.writes {
                        defs.insert(w.1, (b, k));
                    }
                }
            }
            defs
        });
        let inst = &p.blocks[block].insts[i];
        let Fields::Flat {
            addr: Some(Operand::Vector { reg, .. }),
            saddr,
            offset,
            lds: false,
            ..
        } = &inst.fields
        else {
            bail!("unproved-raw-address");
        };
        ensure!(
            matches!(saddr, None | Some(Operand::Scalar { code: NULL, .. })),
            "raw-address-scalar-base"
        );
        let (bytes, write) = match inst.name() {
            "global_load_dword" => (4, false),
            "global_store_dword" => (4, true),
            "global_load_dwordx2" => (8, false),
            "global_store_dwordx2" => (8, true),
            "global_load_dwordx3" => (12, false),
            "global_store_dwordx3" => (12, true),
            "global_load_dwordx4" => (16, false),
            "global_store_dwordx4" => (16, true),
            _ => bail!("raw-memory-instruction"),
        };
        let word = |reg: u16| -> Result<Word> {
            let value = inst.read(Reg::V(reg)).context("raw-vaddr-register")?;
            let &(b, k) = defs.get(&value).context("raw-vaddr-source")?;
            let mov: &Inst = &p.blocks[b].insts[k];
            ensure!(
                mov.machine.encoding == Encoding::Vop1
                    && mov.name() == "v_mov_b32"
                    && mov.machine.words.len() == 1,
                "unproved-raw-address"
            );
            ensure!(
                exec(mov) == exec(inst) || exec(mov) == entry_exec,
                "unproved-raw-address"
            );
            let src = (mov.machine.words[0] & 0x1ff) as u16;
            ensure!(src < 106, "unproved-raw-address");
            let scalar = Reg::S(src as u8);
            ensure!(
                mov.read(scalar)
                    .is_some_and(|v| p.inputs.contains(&(scalar, v))),
                "unproved-raw-address"
            );
            let param = n
                .layout
                .iter()
                .find(|r| {
                    r.root == RootType::Constants
                        && u32::from(src) >= u32::from(r.user_data)
                        && u32::from(src) - u32::from(r.user_data) < r.sgprs
                })
                .context("raw-address-needs-root-constants")?;
            Ok(Word {
                slot: param.slot,
                index: usize::from(src) - usize::from(param.user_data),
            })
        };
        accesses.push(Access {
            low: word(*reg)?,
            high: word(reg.checked_add(1).context("raw-vaddr-pair")?)?,
            offset: *offset,
            bytes,
            write,
            conditional: block != 0,
        });
    }
    Ok(accesses)
}

/// Synthetic console containers (victory-vulkan's test fixture).
#[cfg(test)]
#[path = "../../../../victory-vulkan/tests/fixtures/container.rs"]
#[allow(dead_code)]
mod container;
#[cfg(test)]
mod tests {
    use super::container;
    use crate::vulkan::commands::Arg;
    use std::collections::BTreeMap;
    use victory_shader::{
        HwStage, NativeProgram, RootParam, RootType,
        native::{ComputeIo, StageIo},
    };

    const MOV_V2_S0: u32 = 0x7e04_0200; // v_mov_b32 v2, s0
    const MOV_V3_S1: u32 = 0x7e06_0201; // v_mov_b32 v3, s1
    const MOV_V2_S3: u32 = 0x7e04_0203; // v_mov_b32 v2, s3
    const MOV_V3_S4: u32 = 0x7e06_0204; // v_mov_b32 v3, s4
    const CMP_S2_ZERO: u32 = 0xbf06_8002; // s_cmp_eq_u32 s2, 0
    const SKIP_TWO_IF_SCC: u32 = 0xbf85_0002; // s_cbranch_scc1 (over two dwords)
    const CMPX_V0_ZERO: u32 = 0x7da4_0080; // v_cmpx_eq_u32 0, v0
    const EXEC_ALL: u32 = 0xbefe_03c1; // s_mov_b32 exec_lo, -1
    const STORE: [u32; 2] = [0xdc70_8000, 0x007d_0002]; // global_store_dword v[2:3], v0, off
    const END: u32 = 0xbf81_0000; // s_endpgm

    /// A compute container of `code` whose first `constants` user SGPRs are root constants
    /// (slot 0).
    fn program(code: &[u32], constants: u32) -> Vec<u8> {
        let n = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: constants,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![],
            io: StageIo::Cs(ComputeIo { rsrc2: constants << 1, threads: [1; 3] }),
            code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        container::compute(&n).unwrap()
    }
    fn raw(code: &[u32], constants: u32) -> anyhow::Result<Vec<super::Access>> {
        super::super::reads(&program(code, constants), HwStage::Cs).map(|r| r.1)
    }
    fn args(words: &[u32]) -> BTreeMap<u8, Arg> {
        BTreeMap::from([(0, Arg::Constants(words.to_vec()))])
    }

    #[test]
    fn a_store_in_a_branch_is_proved_and_conditional() {
        let code = [MOV_V2_S0, MOV_V3_S1, CMP_S2_ZERO, SKIP_TWO_IF_SCC, STORE[0], STORE[1], END];
        let raw = raw(&code, 3).expect("proved");
        assert_eq!(raw.len(), 1);
        let a = raw[0];
        assert!(a.write && a.conditional);
        // The address comes from root constants 0 and 1.
        assert_eq!(a.page(&args(&[0x0003_0010, 0x1, 0])).unwrap(), 0x1_0003_0000);
        assert_eq!(a.needed(&args(&[0x0003_0010, 0x1, 0])).unwrap(), Some(0x1_0003_0000));
        // A null pointer the branch tests: no page, and none needed.
        assert!(a.page(&args(&[0, 0, 0])).is_err());
        assert_eq!(a.needed(&args(&[0, 0, 0])).unwrap(), None);
    }

    #[test]
    fn a_straight_store_must_name_a_page() {
        let code = [MOV_V2_S0, MOV_V3_S1, STORE[0], STORE[1], END];
        let raw = raw(&code, 2).expect("proved");
        assert_eq!(raw.len(), 1);
        assert!(!raw[0].conditional);
        assert!(raw[0].needed(&args(&[0, 0])).is_err(), "an unconditional null access is refused");
    }

    #[test]
    fn an_address_joined_from_two_paths_is_refused() {
        // v[2:3] is s[0:1], or s[3:4] when s2 is not 0: a phi at the store.
        let code = [MOV_V2_S0, MOV_V3_S1, CMP_S2_ZERO, SKIP_TWO_IF_SCC, MOV_V2_S3, MOV_V3_S4, STORE[0], STORE[1], END];
        let e = raw(&code, 5).err().expect("refused").to_string();
        assert_eq!(e, "raw-vaddr-source");
    }

    #[test]
    fn an_address_set_under_fewer_lanes_than_the_store_is_refused() {
        // The moves run for the lanes v_cmpx keeps; the store for every lane, some of which
        // never had the address.
        let code = [CMPX_V0_ZERO, MOV_V2_S0, MOV_V3_S1, EXEC_ALL, STORE[0], STORE[1], END];
        let e = raw(&code, 2).err().expect("refused").to_string();
        assert_eq!(e, "unproved-raw-address");
        // The same lanes for both: proved.
        let code = [CMPX_V0_ZERO, MOV_V2_S0, MOV_V3_S1, STORE[0], STORE[1], END];
        assert_eq!(raw(&code, 2).expect("proved").len(), 1);
    }
}
