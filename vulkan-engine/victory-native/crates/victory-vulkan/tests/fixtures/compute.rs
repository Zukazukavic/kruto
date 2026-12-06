//! The GFX10 instruction sequences are adapted from VIctory's GPL-3.0-or-later
//! root_descriptors_are_built_in_code and scalar_buffer_loads_read_the_same_dwords_one_call_or_four.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, io::Write, process::Command};
use victory_shader::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, emit,
    native::{ComputeIo, StageIo},
};
use victory_vulkan::{Heaps, Host, Root};

fn fixture() -> Result<emit::HostShader> {
    let mut words = vec![
        0x8811_FF0B,
        0x0010_0000, // s17 = high address with stride bits
        0xBE90_030A,
        0xBE92_03C1,
        0xBE93_03FF,
        0x1101_4FAC, // complete s[16:19] around s[10:11]
        0xBE85_0380, // high dword of the heap offset
        0xF408_0202,
        0xFA00_0000, // SRV at table + 0
        0xF408_0302,
        0xFA00_0020, // UAV at table + 32
        0xF428_0608,
        0x0000_0000, // s[24:27] = root buffer at byte s0
        0xF428_0704,
        0x0200_0000, // s[28:31] = table buffer at byte s1
    ];
    for i in 0..8 {
        words.push(0x7E02_0200 | (24 + i)); // v1 = s[24+i]
        words.extend([0xE070_0000 | (4 * i), 0x8003_0100]); // store v1 to the table UAV
    }
    words.push(0xBF81_0000u32);
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        sgprs,
        user_data,
        slot,
        table_offset_dwords: 0,
        base_register: 0,
    };
    let used = |kind, root, at, user_data, slot| UsedResource {
        kind,
        root,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
        user_data,
        slot,
    };
    let n = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
        layout: vec![
            param(RootType::Constants, 4, 0, 0),
            param(RootType::Table, 1, 4, 1),
            param(RootType::Descriptor, 2, 10, 2),
        ],
        used: vec![
            used(ResourceType::Srv, RootType::Table, 0, 4, 1),
            used(ResourceType::Uav, RootType::Table, 8, 4, 1),
            used(ResourceType::Srv, RootType::Descriptor, 0, 10, 2),
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 12 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let shader = emit_fixture(&n)?;
    ensure!(
        shader.root_srvs == [2],
        "fixture must actually use a root SRV: {:?}",
        shader.root_srvs
    );
    Ok(shader)
}

pub(super) fn emit_fixture(n: &NativeProgram) -> Result<emit::HostShader> {
    Ok(emit::translate(&super::container::compute(n)?)?)
}

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

pub(super) fn validate(words: &[u32]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(&bytes(words))?;
    let result = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3"])
        .arg(file.path())
        .output()?;
    ensure!(
        result.status.success(),
        "spirv-val: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

struct Case {
    root: Vec<u32>,
    a: Vec<u32>,
    b: Vec<u32>,
    first: usize,
    constants: [u32; 4],
}

impl Case {
    fn new(root_seed: u32, first: usize, offset: u32) -> Self {
        let data = |seed: u32| {
            (0..16u32)
                .map(|i| seed ^ i.wrapping_mul(0x7913_b575))
                .collect()
        };
        Self {
            root: data(root_seed),
            a: data(0x42e12f5a),
            b: data(0x89a1385b),
            first,
            constants: [offset, 8, 0, 0],
        }
    }
    fn expected(&self) -> Vec<u32> {
        let r = (self.constants[0] / 4) as usize;
        let src = if self.first == 0 { &self.a } else { &self.b };
        [&self.root[r..r + 4], &src[2..6]].concat()
    }
}

fn run(
    host: &mut Host,
    reference: impl Fn(&emit::HostShader, &Case, &[u8]) -> Result<()>,
) -> Result<Option<String>> {
    if !host.capabilities().storage_array || !host.capabilities().vulkan_memory_model {
        return Ok(Some(
            "storage buffer array indexing or Vulkan memory model unavailable".into(),
        ));
    }
    let shader = fixture()?;
    let translated = host.translate_compute(&shader)?;
    validate(translated.spirv())?;
    let pipeline = unsafe { host.compute_pipeline(translated, 4, 0)? };
    for (seed, table, offset) in [
        (0x1862953f, 0, 4),
        (0x1862953f, 2, 4),
        (0x1862953f, 0, 12),
        (0xa38b7951, 0, 4),
    ] {
        let case = Case::new(seed, table, offset);
        let mut upload = |words: &[u32]| -> Result<_> {
            let b = host.staging(words.len() * 4)?;
            host.write(&b, &bytes(words))?;
            Ok(b)
        };
        let root = upload(&case.root)?;
        let poison = [0xcdcd_cdcd; 8];
        let heap = [
            upload(&case.a)?,
            upload(&poison)?,
            upload(&case.b)?,
            upload(&poison)?,
        ];
        let roots = BTreeMap::from([
            (0, Root::Constants(&case.constants)),
            (1, Root::Table((table * 32) as u32)),
            (2, Root::Buffer(&root)),
        ]);
        unsafe {
            host.dispatch(
                &pipeline,
                &roots,
                &Heaps {
                    buffers: &heap,
                    ..Default::default()
                },
                [1, 1, 1],
            )?;
        }
        let mut out = [0; 32];
        host.read(&heap[table + 1], &mut out)?;
        ensure!(
            out[..] == bytes(&case.expected()),
            "root {seed:#x}, table {table}, offset {offset}: {out:02x?}, expected {:08x?}",
            case.expected()
        );
        let mut other = [0; 32];
        host.read(&heap[3 - table], &mut other)?;
        ensure!(other[..] == bytes(&poison), "wrote the unselected UAV");
        reference(&shader, &case, &out)?;
    }
    Ok(None)
}

pub fn root_table_and_constants(host: &mut Host) -> Result<Option<String>> {
    // A refused command is visible and each attempt increments the same counter.
    let mut wrong = fixture()?;
    wrong.stage = HwStage::Ps;
    let before = host
        .unsupported_counts()
        .get("non-compute-stage")
        .copied()
        .unwrap_or(0);
    for _ in 0..2 {
        ensure!(host.translate_compute(&wrong).is_err());
    }
    ensure!(host.unsupported_counts().get("non-compute-stage") == Some(&(before + 2)));
    run(host, |_, _, _| Ok(()))
}

#[cfg(feature = "compare")]
pub fn compare(host: &mut Host) -> Result<Option<String>> {
    use crate::reference::{Dispatch, Reference, Root as Arg, Stride, View};
    let reference = match Reference::new(false) {
        Ok(reference) => reference,
        Err(e) => return Ok(Some(format!("reference D3D12 device unavailable: {e}"))),
    };
    run(host, |shader, case, direct| {
        let (root, pipeline) = reference
            .compute_pipeline(shader)
            .map_err(anyhow::Error::msg)?;
        let mut words = vec![0; shader.user_data_dwords() as usize];
        for u in &shader.user_data {
            words[u.index as usize] = match u.root {
                RootType::Constants => case.constants[u.dword as usize],
                RootType::Table => (case.first * 32) as u32,
                _ => anyhow::bail!("unexpected user data"),
            };
        }
        let views = [
            View::Buffer {
                data: &case.a,
                stride: Stride::Raw,
            },
            View::RawUav(8),
            View::Buffer {
                data: &case.b,
                stride: Stride::Raw,
            },
            View::RawUav(8),
        ];
        let out = reference
            .dispatch(
                &root,
                &pipeline,
                &Dispatch {
                    roots: vec![
                        (0, Arg::Constants(words)),
                        (
                            1,
                            Arg::View {
                                srv: true,
                                data: case.root.clone(),
                            },
                        ),
                    ],
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(
            bytes(&out[case.first / 2]) == direct,
            "host readbacks differ"
        );
        Ok(())
    })
}

// The spilled-table base setup and SMEM encoding follow victory-shader's
// GPL-3.0-or-later spill::tests::loads_of_the_spilled_table_become_entry_registers.
pub fn spilled_root_uses_uniform_buffer(host: &mut Host) -> Result<Option<String>> {
    if !host.capabilities().storage_array || !host.capabilities().vulkan_memory_model {
        return Ok(Some("shader capabilities unavailable".into()));
    }
    let words = [
        0x8703_FF01u32,
        0xff,
        0xBE82_0300, // s[2:3] = spill table address
        0xF400_0101,
        0xFA00_0000, // s4 = table at user-data index 16
        0xF400_0181,
        0xFA00_0140, // s6 = constant at index 96 (word 80 of the host bank)
        0xBE85_0380,
        0xF408_0202,
        0xFA00_0000, // raw UAV at s[4:5]
        0x7E02_0206,
        0xE070_0000,
        0x8002_0100,
        0xBF81_0000,
    ];
    let param = |root, user_data, slot| RootParam {
        root,
        user_data,
        slot,
        base_register: 0,
        sgprs: 1,
        table_offset_dwords: 0,
    };
    let shader = emit_fixture(&NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
        layout: vec![
            param(RootType::Table, 16, 0),
            param(RootType::Constants, 96, 1),
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 16,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 4 << 1,
            threads: [1; 3],
        }),
    })?;
    ensure!(
        shader
            .user_data
            .iter()
            .any(|u| u.index == 80 && u.slot == 1),
        "fixture lost its distant constant"
    );
    let module = host.translate_compute(&shader)?;
    if !module.uses_uniform_data() {
        return Ok(Some("fixture fits device push constants".into()));
    }
    validate(module.spirv())?;
    let job = unsafe { host.compute_job(module, 1, 0)? };
    let out = host.staging(4)?;
    let pipeline = job.wait()?;
    let before = host.descriptor_snapshots();
    for (step, word) in [(1, 0xd3468a71), (1, 0xd3468a71), (2, 0x40993e32)] {
        host.write(&out, &0xb7b7b7b7u32.to_le_bytes())?;
        let c = [word];
        let roots = BTreeMap::from([(0, Root::Table(0)), (1, Root::Constants(&c))]);
        unsafe {
            host.dispatch(
                &pipeline,
                &roots,
                &Heaps {
                    buffers: std::slice::from_ref(&out),
                    ..Default::default()
                },
                [1; 3],
            )?;
        }
        let mut actual = [0; 4];
        host.read(&out, &mut actual)?;
        ensure!(
            u32::from_le_bytes(actual) == word,
            "uniform binding returned {actual:02x?}"
        );
        ensure!(
            host.descriptor_snapshots() == before + step,
            "unchanged uniform bank should reuse the immutable descriptor set"
        );
    }
    Ok(None)
}

pub fn concurrent_cache_writers_retain_both_pipelines(host: &mut Host) -> Result<Option<String>> {
    if !host.capabilities().storage_array
        || !host.capabilities().sampled_array
        || !host.capabilities().vulkan_memory_model
    {
        return Ok(Some("shader capabilities unavailable".into()));
    }
    use std::{
        sync::{Arc, Barrier},
        thread,
    };
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("overlapping-cache");
    let programs = [
        (fixture()?, 4, 0),
        (emit_fixture(&super::sample::sample_shader())?, 2, 1),
    ];
    let mut writers = vec![];
    let barrier = Arc::new(Barrier::new(2));
    for (i, (shader, n, samplers)) in programs.iter().cloned().enumerate() {
        let barrier = barrier.clone();
        let private = dir.path().join(format!("private-{i}"));
        let file = file.clone();
        writers.push(thread::spawn(move || -> Result<()> {
            // Synchronize even when a driver call failed, so the peer cannot hang.
            let ready = (|| -> Result<Host> {
                let mut h = Host::open()?.context("device disappeared")?;
                let cs = h.translate_compute(&shader)?;
                unsafe { h.compute_job(cs, n, samplers)? }.wait()?;
                h.save_cache(&private)?;
                Ok(h)
            })();
            barrier.wait();
            ready?.save_cache(&file)
        }));
    }
    for w in writers {
        w.join()
            .map_err(|_| anyhow::anyhow!("cache writer panicked"))??;
    }
    let hit = |path: &std::path::Path, i: usize| -> Result<Option<bool>> {
        let mut h = Host::open()?.context("device disappeared")?;
        ensure!(h.load_cache(path)?, "cache rejected after write");
        let (s, n, samplers) = &programs[i];
        let cs = h.translate_compute(s)?;
        Ok(unsafe { h.compute_job(cs, *n, *samplers)? }
            .wait()?
            .application_cache_hit())
    };
    for i in 0..2 {
        let control = dir.path().join(format!("private-{i}"));
        if std::fs::metadata(&control)?.len() == 64 {
            return Ok(Some("driver exports only the 32-byte cache header; two distinct entries cannot be observed".into()));
        }
        if hit(&control, i)? != Some(true) {
            return Ok(Some(
                "driver does not report an application-cache hit on the private positive control"
                    .into(),
            ));
        }
        if hit(&control, 1 - i)? == Some(true) {
            return Ok(Some("unrelated private cache also reports a hit".into()));
        }
    }
    for i in 0..2 {
        ensure!(
            hit(&file, i)? == Some(true),
            "overlapping writer lost pipeline {i}"
        );
    }
    Ok(None)
}

pub fn root_cbv_and_uav_change_the_result(host: &mut Host) -> Result<Option<String>> {
    if !host.capabilities().storage_array || !host.capabilities().vulkan_memory_model {
        return Ok(Some("shader capabilities unavailable".into()));
    }
    let words = [
        0x8811_ff01u32,
        0x00100000,
        0xbe900300,
        0xbe9203c1,
        0xbe9303ff,
        0x11014fac, // CBV built around s[0:1]
        0x8809_ff03,
        0x00100000,
        0xbe880302,
        0xbe8a03c1,
        0xbe8b03ff,
        0x11014fac, // UAV around s[2:3]
        0xf4280608,
        0x08000000, // four dwords at offset s4 from CBV
        0x7e020218,
        0xe0700000,
        0x80020100,
        0xbf810000,
    ];
    let param = |root, user_data, slot, sgprs| RootParam {
        root,
        user_data,
        slot,
        sgprs,
        table_offset_dwords: 0,
        base_register: 0,
    };
    let used = |kind, user_data, slot| UsedResource {
        kind,
        root: RootType::Descriptor,
        user_data,
        slot,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
    };
    let shader = emit_fixture(&NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            param(RootType::Descriptor, 0, 0, 2),
            param(RootType::Descriptor, 2, 1, 2),
            param(RootType::Constants, 4, 2, 1),
        ],
        used: vec![used(ResourceType::Cbv, 0, 0), used(ResourceType::Uav, 2, 1)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [1; 3],
        }),
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    })?;
    ensure!(
        shader.root_cbvs == [0] && shader.root_uavs == [1],
        "wrong fixture root types {:?}",
        (&shader.root_cbvs, &shader.root_uavs)
    );
    let module = host.translate_compute(&shader)?;
    validate(module.spirv())?;
    let job = unsafe { host.compute_job(module, 1, 0)? };
    let input = host.staging(256)?;
    let out = host.staging(16)?;
    let dummy = host.staging(4)?;
    let values = (0..64u32)
        .map(|i| i.wrapping_mul(0x5828ead1) ^ 0xa53408fa)
        .collect::<Vec<_>>();
    host.write(&input, &bytes(&values))?;
    let pipeline = job.wait()?;
    ensure!(
        pipeline.compiler_thread() != std::thread::current().id(),
        "driver compiled on submission thread"
    );
    for off in [0u32, 16, 52] {
        let words = [off];
        let args = BTreeMap::from([
            (0, Root::Buffer(&input)),
            (1, Root::Buffer(&out)),
            (2, Root::Constants(&words)),
        ]);
        unsafe {
            host.dispatch(
                &pipeline,
                &args,
                &Heaps {
                    buffers: std::slice::from_ref(&dummy),
                    ..Default::default()
                },
                [1; 3],
            )?;
        }
        let mut actual = [0; 4];
        host.read(&out, &mut actual)?;
        ensure!(
            u32::from_le_bytes(actual) == values[(off / 4) as usize],
            "root buffer offset {off} returned {actual:?}"
        );
    }
    Ok(None)
}

pub fn broadcast_reads_the_first_active_lane(h: &mut Host) -> Result<Option<String>> {
    use ash::vk;
    let caps = h.capabilities();
    if !caps.storage_array
        || !caps.vulkan_memory_model
        || !caps
            .subgroups
            .stages
            .contains(vk::ShaderStageFlags::COMPUTE)
        || !caps
            .subgroups
            .operations
            .contains(vk::SubgroupFeatureFlags::BALLOT)
    {
        return Ok(Some("compute subgroup broadcast unavailable".into()));
    }
    let code = [
        0xbe850380u32,
        0xf4080202,
        0xfa000000,
        0xf4080302,
        0xfa000020,
        0x340e0082, // v7 = local X * 4
        0xe0301000,
        0x80020107, // raw load v1 at v7
        0x7e200501,
        0x7e040210, // read first lane into s16 and broadcast to v2
        0xe0701000,
        0x80030207,
        0xbf810000,
    ];
    let used = |kind, off| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: off,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
        user_data: 4,
        slot: 0,
    };
    let cs = emit_fixture(&NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![RootParam {
            root: RootType::Table,
            user_data: 4,
            slot: 0,
            sgprs: 1,
            base_register: 0,
            table_offset_dwords: 0,
        }],
        used: vec![used(ResourceType::Srv, 0), used(ResourceType::Uav, 8)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [4, 1, 1],
        }),
        code: code.into_iter().flat_map(u32::to_le_bytes).collect(),
    })?;
    let m = h.translate_compute(&cs)?;
    validate(m.spirv())?;
    let job = unsafe { h.compute_job(m, 2, 0)? };
    let input = h.staging(16)?;
    let output = h.staging(16)?;
    let p = job.wait()?;
    let roots = BTreeMap::from([(0, Root::Table(0))]);
    let heap = [input.clone(), output.clone()];
    for values in [
        [0x132bf084, 4, 8, 12],
        [0x132bf084, 19, 20, 21],
        [0xa51bdd88, 19, 20, 21],
    ] {
        h.write(&input, &bytes(&values))?;
        unsafe {
            h.dispatch(
                &p,
                &roots,
                &Heaps {
                    buffers: &heap,
                    ..Default::default()
                },
                [1; 3],
            )?;
        }
        let mut out = [0; 16];
        h.read(&output, &mut out)?;
        ensure!(
            out[..] == bytes(&[values[0]; 4]),
            "broadcast produced {out:02x?} instead of {:x}",
            values[0]
        );
    }
    Ok(None)
}
